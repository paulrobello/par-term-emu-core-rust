//! Chord, prompt, menu, picker, and pointer-router suites.

use super::*;

/// The settings dialog's `prefix` row is a bare byte: `M-1` is rejected
/// at the prompt (flash, nothing written) while a management chord row
/// still accepts the Alt spelling.
#[test]
fn settings_prefix_row_rejects_alt_but_chord_rows_accept_it() {
    let (_rx, mut conn, mut session) = command_menu_session("prefixalt");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[client]\n").unwrap();
    session.settings_path = Some(path.clone());
    session.enter_settings();
    session.route_stdin_bytes(&mut conn, b"\t\t\t\t\t");
    session.route_stdin_bytes(&mut conn, b"\r");
    assert!(session.is_prompt(), "the prefix row opens the prompt");
    type_and_commit(&mut session, &mut conn, "M-1");
    assert!(session.is_prompt(), "an Alt prefix keeps the prompt up");
    assert!(session.chrome.flash_text().is_some(), "and flashes");
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(!written.contains("prefix"), "nothing written: {written}");
    session.leave_prompt();

    session.route_stdin_bytes(&mut conn, b"jj\r");
    assert!(session.is_prompt(), "the split-right row opens the prompt");
    type_and_commit(&mut session, &mut conn, "M-1");
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(written.contains("split-right = \"M-1\""), "{written}");
}

/// A session whose status saw `$0` but whose session roster comes
/// back EMPTY (another client killed the last session before the
/// throttled refresh noticed): prefix `)` must be a no-op — no
/// select, the view unchanged — never a panic that skips the
/// terminal restore.
#[test]
fn switch_session_with_an_empty_roster_is_a_no_op() {
    let (rx, mut conn) = recording_conn("sw-empty");
    let mut session = WindowSession::new(80, 25);
    session.window = "@0".to_string();
    session.status.session_id = Some("$0".to_string());
    drained(&rx);
    assert!(!session.route_plain(&[crate::mux::attach::C_B, b')'], &mut conn,));
    assert_eq!(session.window, "@0", "the view stays put");
    let lines = drained(&rx);
    assert!(
        !lines
            .iter()
            .any(|l| l.starts_with("select-window") || l.starts_with("switch-client -t")),
        "nothing to select: {lines:?}"
    );
}

/// Split right: `split-window -t <focused> -h`, the view re-seeds
/// the window, and focus lands on the NEW pane the reply names —
/// the select-pane rides the wire AFTER the reseed (the reseed
/// resets focus to the first leaf). The `%layout-change` the size
/// report carries makes the fresh pane part of the layout.
#[test]
fn split_chord_reseeds_and_focuses_the_new_pane() {
    let mut replies = std::collections::HashMap::new();
    replies.insert("split-window -t %1 -h".to_string(), "%3".to_string());
    reseed_replies(&mut replies, "@0 * main", "@0", "%1\n%3");
    let mut notify = std::collections::HashMap::new();
    notify.insert(
        "refresh-client -t %1 -C 80x23".to_string(),
        "%layout-change @0 0000,80x23,0,0{40x23,0,0,1,39x23,41,0,3} 0000,80x23,0,0{40x23,0,0,1,39x23,41,0,3} *"
            .to_string(),
    );
    let (rx, mut conn, mut session) = two_pane_session(
        "split-r",
        FakeScript {
            replies,
            notify,
            ..FakeScript::default()
        },
    );
    chord(&mut session, &mut conn, b'%');
    let lines = drained(&rx);
    assert_eq!(lines[0], "split-window -t %1 -h");
    assert!(
        lines.contains(&"refresh-client -t %1 -C 80x23".to_string()),
        "the reseed reports the size: {lines:?}"
    );
    assert_eq!(
        lines.last().map(String::as_str),
        Some("select-pane -t %3"),
        "focus lands on the new pane last: {lines:?}"
    );
    assert_eq!(session.renderer.focused(), Some(3));
    let panes: Vec<u32> = session.renderer.layout().iter().map(|r| r.pane).collect();
    assert_eq!(panes, vec![1, 3], "the reseed applied the fresh layout");
}

/// Split down omits `-h`; a daemon error reply leaves the view alone
/// (no reseed, no focus move).
#[test]
fn split_down_chord_refused_does_nothing_more() {
    let mut failing = std::collections::HashSet::new();
    failing.insert("split-window -t %1".to_string());
    let (rx, mut conn, mut session) = two_pane_session(
        "split-d",
        FakeScript {
            failing,
            ..FakeScript::default()
        },
    );
    chord(&mut session, &mut conn, b'"');
    assert_eq!(drained(&rx), vec!["split-window -t %1".to_string()]);
    assert_eq!(session.renderer.focused(), Some(1));
}

/// Kill with a survivor: the `*`-marked pane of `list-panes` takes
/// focus after the reseed. Kill with NO survivor (the last pane
/// died): nothing is reseeded and the status is marked stale so the
/// pump's refresh ends the view.
#[test]
fn kill_chord_lands_on_the_survivor_or_marks_the_view_stale() {
    let mut replies = std::collections::HashMap::new();
    reseed_replies(&mut replies, "@0 * main", "@0", "%1 @0 - x\n%2 @0 * y");
    let mut notify = std::collections::HashMap::new();
    notify.insert(
        "refresh-client -t %1 -C 80x23".to_string(),
        "%layout-change @0 0000,80x23,0,0,2 0000,80x23,0,0,2 *".to_string(),
    );
    let (rx, mut conn, mut session) = two_pane_session(
        "kill-surv",
        FakeScript {
            replies,
            notify,
            ..FakeScript::default()
        },
    );
    chord(&mut session, &mut conn, b'x');
    let lines = drained(&rx);
    assert_eq!(lines[0], "kill-pane -t %1");
    assert_eq!(lines[1], "list-panes -t @0");
    assert_eq!(
        lines.last().map(String::as_str),
        Some("select-pane -t %2"),
        "the marked survivor takes focus: {lines:?}"
    );
    assert_eq!(session.renderer.focused(), Some(2));

    // No survivor: list-panes comes back empty.
    let (rx, mut conn, mut session) = two_pane_session("kill-last", FakeScript::default());
    session.status_inflight.dirty = false;
    chord(&mut session, &mut conn, b'x');
    assert_eq!(
        drained(&rx),
        vec![
            "kill-pane -t %1".to_string(),
            "list-panes -t @0".to_string()
        ],
        "no reseed, no select"
    );
    assert!(session.status_inflight.dirty, "the refresh ends the view");
}

/// Swap prev/next pick the layout-order neighbor and wrap; a single
/// pane has no neighbor and sends nothing.
#[test]
fn swap_chords_pick_the_layout_neighbor_and_wrap() {
    let (rx, mut conn, mut session) = two_pane_session("swap", FakeScript::default());
    chord(&mut session, &mut conn, b'}');
    assert_eq!(drained(&rx), vec!["swap-pane -s %1 -t %2".to_string()]);
    chord(&mut session, &mut conn, b'{');
    assert_eq!(
        drained(&rx),
        vec!["swap-pane -s %1 -t %2".to_string()],
        "prev from the first pane wraps to the last"
    );
    session.renderer.focus(2);
    chord(&mut session, &mut conn, b'}');
    assert_eq!(
        drained(&rx),
        vec!["swap-pane -s %2 -t %1".to_string()],
        "next from the last pane wraps to the first"
    );

    let (rx, mut conn) = recording_conn("swap-one");
    let mut single = WindowSession::new(80, 25);
    single
        .renderer
        .apply_layout(parse_layout("0000,80x23,0,0,1").expect("parses"));
    drained(&rx);
    chord(&mut single, &mut conn, b'}');
    assert!(drained(&rx).is_empty(), "one pane: nothing to swap");
}

/// New window: the chord opens the same seeded new-tab prompt the
/// tab strip's ` + ` and the tab menu's add-tab action open — the
/// name is typed before anything is created. Nothing sends until the
/// prompt commits (that contract is
/// `new_window_prompt_creates_and_lands_on_the_window`); with no
/// known session the prompt still opens and its commit cancels
/// silently.
#[test]
fn new_window_chord_opens_the_seeded_new_tab_prompt() {
    let mut replies = std::collections::HashMap::new();
    replies.insert("list-sessions".to_string(), "$0: work".to_string());
    replies.insert("list-windows -t $0".to_string(), "@0 * main".to_string());
    let (rx, mut conn, mut session) = two_pane_session(
        "neww",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    session.status.refresh(&mut conn, "@0", 1).expect("refresh");
    drained(&rx);
    chord(&mut session, &mut conn, b'c');
    assert!(session.is_prompt());
    assert_eq!(session.prompt().target, PromptTarget::NewWindow);
    assert_eq!(
        session.prompt().text,
        "1",
        "one past the highest window ordinal (@0)"
    );
    assert_eq!(
        session.renderer.overlay.as_ref().map(|o| o.0),
        Some(crate::mux::attach::PROMPT_NEW_WINDOW_OVERLAY_TITLE)
    );
    assert!(drained(&rx).is_empty(), "the chord itself sends nothing");

    let (rx, mut conn) = recording_conn("neww-none");
    let mut orphan = WindowSession::new(80, 25);
    drained(&rx);
    chord(&mut orphan, &mut conn, b'c');
    assert!(orphan.is_prompt(), "no session: the prompt still opens");
    type_and_commit(&mut orphan, &mut conn, "x");
    assert!(!orphan.is_prompt());
    assert!(drained(&rx).is_empty(), "no session: the commit cancels");
}

/// The user-title query the promote chord sends for the focused pane.
const PROMOTE_QUERY: &str = "list-panes -t %1 -F '#{pane_id} #{pane_user_title}'";

/// "Promote" is the word every surface uses for the break-pane chord:
/// the palette row (so typing `promote` finds it), the keybinds panel,
/// and the settings dialog's keys tab — none says "break" any more.
#[test]
fn promote_is_the_word_for_the_break_pane_chord() {
    use crate::mux::attach::panels::{help_rows, palette_action_chord, PALETTE_ACTIONS};
    let management = crate::mux::config::Management::default();
    let (index, (_, label)) = PALETTE_ACTIONS
        .iter()
        .enumerate()
        .find(|(_, (key, _))| *key == Some(ManagementKey::BreakPane))
        .expect("the palette carries the break-pane action");
    assert_eq!(*label, "promote pane to tab");
    assert_eq!(
        palette_action_chord(index, crate::mux::attach::C_B, b'r', &management).as_deref(),
        Some("C-b !"),
        "the row spells its chord"
    );

    let rows = help_rows(crate::mux::attach::C_B, b'r', management, 1);
    let row = rows
        .iter()
        .find(|row| row.text.contains("promote"))
        .expect("the keybinds panel names the promote chord");
    assert!(row.text.contains("C-b !"), "{}", row.text);
    assert!(
        rows.iter().all(|row| !row.text.contains("break")),
        "no break wording: {:?}",
        rows.iter().map(|row| &row.text).collect::<Vec<_>>()
    );

    let (_rx, mut conn, mut session) = command_menu_session("promote-label");
    session.enter_settings();
    session.route_stdin_bytes(&mut conn, b"\t\t\t\t\t");
    let text = overlay_text(&session).join("\n");
    assert!(text.contains("promote pane to tab"), "{text}");
    assert!(!text.contains("break"), "{text}");
}

/// Promote (prefix !) on a NAMED pane: the chord asks the daemon for the
/// focused pane's user title, then `break-pane -s <focused> -n <title>`
/// with no prompt, and the view lands on the fresh window (the R3 audit
/// rec; the tab takes the pane's name).
#[test]
fn break_pane_chord_breaks_out_and_lands() {
    let mut replies = std::collections::HashMap::new();
    replies.insert(PROMOTE_QUERY.to_string(), "%1 build tool\n%2 ".to_string());
    replies.insert(
        "break-pane -s %1 -n 'build tool'".to_string(),
        "@7".to_string(),
    );
    reseed_replies(&mut replies, "@0 - main\n@7 * build tool", "@7", "%9");
    let (rx, mut conn, mut session) = two_pane_session(
        "brk",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    chord(&mut session, &mut conn, b'!');
    let lines = drained(&rx);
    assert_eq!(lines[0], PROMOTE_QUERY, "{lines:?}");
    assert_eq!(lines[1], "break-pane -s %1 -n 'build tool'", "{lines:?}");
    assert_eq!(lines[2], "switch-client -t @7", "{lines:?}");
    assert_eq!(session.window, "@7");
    assert!(
        !session.is_prompt(),
        "a named pane promotes without a prompt"
    );
}

/// Promote on an UNNAMED pane: the chord opens the prompt with the
/// new-tab prompt's seed (the next free number), titled for promote, and
/// sends nothing more until the commit — `break-pane -s <focused> -n
/// <typed>`, then the view lands on the fresh window.
#[test]
fn break_pane_chord_prompts_for_an_unnamed_pane() {
    let script = || {
        let mut replies = std::collections::HashMap::new();
        replies.insert(PROMOTE_QUERY.to_string(), "%1 \n%2 ".to_string());
        replies.insert("break-pane -s %1 -n 'solo'".to_string(), "@7".to_string());
        reseed_replies(&mut replies, "@0 - main\n@7 * solo", "@7", "%9");
        FakeScript {
            replies,
            ..FakeScript::default()
        }
    };
    let (rx, mut conn, mut session) = two_pane_session("brk-unnamed", script());
    session.status.refresh(&mut conn, "@0", 1).expect("refresh");
    drained(&rx);
    chord(&mut session, &mut conn, b'!');
    assert!(
        session.is_prompt(),
        "an unnamed pane prompts for the tab name"
    );
    assert_eq!(session.prompt().target, PromptTarget::PromotePane(1));
    assert_eq!(
        session.renderer.overlay.as_ref().map(|o| o.0),
        Some(crate::mux::attach::PROMPT_PROMOTE_PANE_OVERLAY_TITLE)
    );
    let seed = session.prompt().text.clone();
    assert_eq!(seed, "8", "one past the highest window ordinal (@7)");
    // The seed IS the new-tab prompt's: the `+` button's prompt on the
    // same roster opens with the same default.
    session.prompt_byte(&mut conn, 0x1b);
    chord(&mut session, &mut conn, b'c');
    assert_eq!(session.prompt().target, PromptTarget::NewWindow);
    assert_eq!(session.prompt().text, seed, "the new-tab prompt's seed");
    session.prompt_byte(&mut conn, 0x1b);
    assert_eq!(
        drained(&rx),
        vec![PROMOTE_QUERY.to_string()],
        "nothing breaks before the commit"
    );

    // The commit runs on a view whose roster does not already show the
    // tab it creates (one canned listing serves every `list-windows`; a
    // shown name is refused).
    let (rx, mut conn, mut session) = two_pane_session("brk-unnamed-commit", script());
    drained(&rx);
    chord(&mut session, &mut conn, b'!');
    assert!(session.is_prompt());
    type_and_commit(&mut session, &mut conn, "solo");
    assert!(!session.is_prompt(), "the commit closes the prompt");
    let lines = drained(&rx);
    assert_eq!(lines[0], PROMOTE_QUERY, "{lines:?}");
    assert_eq!(lines[1], "break-pane -s %1 -n 'solo'", "{lines:?}");
    assert_eq!(lines[2], "switch-client -t @7", "{lines:?}");
    assert_eq!(session.window, "@7");
}

/// The promote prompt cancels cleanly: Escape, or an empty commit, sends
/// no `break-pane` and leaves the view put.
#[test]
fn break_pane_prompt_cancels_without_breaking() {
    let mut replies = std::collections::HashMap::new();
    replies.insert(PROMOTE_QUERY.to_string(), "%1 \n%2 ".to_string());
    let (rx, mut conn, mut session) = two_pane_session(
        "brk-esc",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    chord(&mut session, &mut conn, b'!');
    assert!(session.is_prompt());
    assert!(
        !session.prompt_byte(&mut conn, 0x1b),
        "Escape closes the prompt"
    );
    assert_eq!(session.window, "@0");
    assert_eq!(
        drained(&rx),
        vec![PROMOTE_QUERY.to_string()],
        "Escape breaks nothing"
    );

    chord(&mut session, &mut conn, b'!');
    assert!(session.is_prompt());
    session.prompt_mut().text.clear();
    session.commit_prompt(&mut conn);
    settle(&mut session, &mut conn);
    assert!(!session.is_prompt(), "an empty commit closes the prompt");
    assert_eq!(session.window, "@0");
    assert_eq!(
        drained(&rx),
        vec![PROMOTE_QUERY.to_string()],
        "an empty commit breaks nothing"
    );
}

/// A naming query that cannot be answered — the daemon refuses it, or the
/// reply carries no row for the pane — still promotes: the prompt opens
/// instead of a silent no-op or a misnamed tab.
#[test]
fn break_pane_chord_prompts_when_the_daemon_cannot_name_the_pane() {
    let mut failing = std::collections::HashSet::new();
    failing.insert(PROMOTE_QUERY.to_string());
    let (rx, mut conn, mut session) = two_pane_session(
        "brk-refused",
        FakeScript {
            failing,
            ..FakeScript::default()
        },
    );
    chord(&mut session, &mut conn, b'!');
    assert!(
        session.is_prompt(),
        "a refused title query falls back to the prompt"
    );
    assert_eq!(session.prompt().target, PromptTarget::PromotePane(1));
    assert_eq!(drained(&rx), vec![PROMOTE_QUERY.to_string()]);
    session.leave_prompt();

    // An ok reply without the pane's row reads the same way.
    let (rx, mut conn, mut session) = two_pane_session("brk-no-row", FakeScript::default());
    chord(&mut session, &mut conn, b'!');
    assert!(
        session.is_prompt(),
        "a rowless reply falls back to the prompt"
    );
    assert_eq!(drained(&rx), vec![PROMOTE_QUERY.to_string()]);
}

/// A tab of the shown session already shows the focused pane's name: the
/// chord makes no second tab with one label. It opens the promote prompt
/// with the pane's name prefilled, and nothing breaks until a DIFFERENT
/// name is committed — Enter on the prefilled name is refused like any
/// other taken one (the prompt stays, the flash names the collision).
#[test]
fn break_pane_chord_asks_when_a_tab_already_shows_the_panes_name() {
    let mut replies = std::collections::HashMap::new();
    replies.insert(PROMOTE_QUERY.to_string(), "%1 build tool\n%2 ".to_string());
    replies.insert(
        "break-pane -s %1 -n 'build tool 2'".to_string(),
        "@7".to_string(),
    );
    reseed_replies(&mut replies, "@0 * build tool\n@7 - spare", "@7", "%9");
    let (rx, mut conn, mut session) = two_pane_session(
        "brk-taken",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    session.status.refresh(&mut conn, "@0", 1).expect("refresh");
    drained(&rx);
    chord(&mut session, &mut conn, b'!');
    assert!(
        session.is_prompt(),
        "a pane name a tab already shows opens the prompt"
    );
    assert_eq!(session.prompt().target, PromptTarget::PromotePane(1));
    assert_eq!(
        session.prompt().text,
        "build tool",
        "prefilled with the pane's own name"
    );
    assert_eq!(
        session.renderer.overlay.as_ref().map(|o| o.0),
        Some(crate::mux::attach::PROMPT_PROMOTE_PANE_OVERLAY_TITLE)
    );
    assert_eq!(
        drained(&rx),
        vec![PROMOTE_QUERY.to_string()],
        "nothing breaks before a name is committed"
    );

    session.commit_prompt(&mut conn);
    settle(&mut session, &mut conn);
    assert!(session.is_prompt(), "the taken name is refused");
    assert_eq!(
        session.prompt().text,
        "build tool",
        "the refused text stays to be edited"
    );
    assert_eq!(
        session.chrome.flash_text(),
        Some("tab name already in use: build tool")
    );
    assert_eq!(session.window, "@0");
    assert!(drained(&rx).is_empty(), "a refused commit breaks nothing");

    type_and_commit(&mut session, &mut conn, "build tool 2");
    assert!(!session.is_prompt(), "a free name commits");
    let lines = drained(&rx);
    assert_eq!(
        lines[..2].to_vec(),
        vec![
            "break-pane -s %1 -n 'build tool 2'".to_string(),
            "switch-client -t @7".to_string(),
        ],
        "{lines:?}"
    );
    assert_eq!(session.window, "@7");
}

/// The one tab name a promote frees: when the pane is its tab's only
/// pane, the break closes that tab, so the pane's name does not collide
/// with it — the chord breaks out with no prompt, exactly as for a free
/// name. (A zoom hides siblings but the cached tree still lists them.)
#[test]
fn break_pane_chord_breaks_out_when_the_pane_is_its_tabs_only_one() {
    let mut replies = std::collections::HashMap::new();
    replies.insert(PROMOTE_QUERY.to_string(), "%1 build tool\n".to_string());
    replies.insert(
        "break-pane -s %1 -n 'build tool'".to_string(),
        "@7".to_string(),
    );
    reseed_replies(&mut replies, "@0 * build tool\n@7 - spare", "@7", "%9");
    let (rx, mut conn, mut session) = two_pane_session(
        "brk-only-pane",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    session
        .renderer
        .apply_layout(parse_layout("0000,80x23,0,0,1").expect("parses"));
    assert_eq!(
        session.renderer.focused(),
        Some(1),
        "the lone pane is focused"
    );
    session.status.refresh(&mut conn, "@0", 1).expect("refresh");
    drained(&rx);
    chord(&mut session, &mut conn, b'!');
    assert!(
        !session.is_prompt(),
        "the pane's own tab closes on the break: its name is free"
    );
    let lines = drained(&rx);
    assert_eq!(
        lines[..3].to_vec(),
        vec![
            PROMOTE_QUERY.to_string(),
            "break-pane -s %1 -n 'build tool'".to_string(),
            "switch-client -t @7".to_string(),
        ],
        "the break rides at once: {lines:?}"
    );
    assert_eq!(session.window, "@7");

    // Two panes again: the tab outlives the break, so its name collides.
    let (rx, mut conn, mut session) = two_pane_session(
        "brk-shared-tab",
        FakeScript {
            replies: std::collections::HashMap::from([
                (PROMOTE_QUERY.to_string(), "%1 build tool\n%2 ".to_string()),
                ("list-sessions".to_string(), "$0: work".to_string()),
                (
                    "list-windows -t $0".to_string(),
                    "@0 * build tool".to_string(),
                ),
            ]),
            ..FakeScript::default()
        },
    );
    session.status.refresh(&mut conn, "@0", 1).expect("refresh");
    drained(&rx);
    chord(&mut session, &mut conn, b'!');
    assert!(
        session.is_prompt(),
        "a tab that keeps a pane keeps its name"
    );
    assert_eq!(session.prompt().text, "build tool");
    assert_eq!(drained(&rx), vec![PROMOTE_QUERY.to_string()]);
}

/// The same rule at the commit: a promote prompt for a pane that is its
/// tab's only pane accepts that tab's own name — the break closes the
/// tab — where a tab that outlives the break keeps its name taken.
#[test]
fn promote_prompt_accepts_the_name_of_the_tab_it_closes() {
    let mut replies = std::collections::HashMap::new();
    replies.insert(PROMOTE_QUERY.to_string(), "%1 \n".to_string());
    replies.insert("break-pane -s %1 -n 'main'".to_string(), "@7".to_string());
    reseed_replies(&mut replies, "@0 * main\n@7 - spare", "@7", "%9");
    let (rx, mut conn, mut session) = two_pane_session(
        "brk-frees",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    session
        .renderer
        .apply_layout(parse_layout("0000,80x23,0,0,1").expect("parses"));
    session.status.refresh(&mut conn, "@0", 1).expect("refresh");
    drained(&rx);
    chord(&mut session, &mut conn, b'!');
    assert!(session.is_prompt(), "an unnamed pane still asks");
    type_and_commit(&mut session, &mut conn, "main");
    assert!(
        !session.is_prompt(),
        "the closing tab's own name is not a refusal: {:?}",
        session.chrome.flash_text()
    );
    let lines = drained(&rx);
    assert_eq!(
        lines[..3].to_vec(),
        vec![
            PROMOTE_QUERY.to_string(),
            "break-pane -s %1 -n 'main'".to_string(),
            "switch-client -t @7".to_string(),
        ],
        "the break rides under the tab's name: {lines:?}"
    );
}

/// Join pane (prefix J): the chord opens the window picker with the
/// focused pane offered; activating a window row sends list-panes then
/// `join-pane -s <focused> -t <its marked pane>` and lands the view on
/// the destination window.
#[test]
fn join_pane_chord_picks_a_window_and_joins() {
    let mut replies = std::collections::HashMap::new();
    // The picker's roster chain, then the join arm's pair.
    replies.insert("list-sessions".to_string(), "$0: work".to_string());
    replies.insert(
        "list-windows -t $0".to_string(),
        "@0 * main\n@1 - side".to_string(),
    );
    replies.insert("list-panes -t @1".to_string(), "%5 * joined".to_string());
    replies.insert("join-pane -s %1 -t %5".to_string(), String::new());
    let (rx, mut conn, mut session) = two_pane_session(
        "join",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    chord(&mut session, &mut conn, b'J');
    drained(&rx);
    settle(&mut session, &mut conn);
    // The picker is up with the join intent; walk to the @1 window row
    // (refs: @0, @1) with arrows (the filter is live, so typed letters
    // filter) and activate it.
    session.route_key(&mut conn, &TermKeyEvent::functional(TermKey::Down, 0));
    chord(&mut session, &mut conn, b'\r');
    settle(&mut session, &mut conn);
    let lines = drained(&rx);
    assert!(lines.contains(&"list-panes -t @1".to_string()), "{lines:?}");
    assert!(
        lines.contains(&"join-pane -s %1 -t %5".to_string()),
        "{lines:?}"
    );
    assert!(
        lines.contains(&"switch-client -t @1".to_string()),
        "{lines:?}"
    );
    assert_eq!(session.window, "@1");
}

/// The command palette (prefix :): the chord opens the picker with the
/// action list — each row showing its EFFECTIVE chord (the live
/// config's binding, the keybinds panel's spelling; the chordless
/// settings row showing none) — and the filter live from the open:
/// typing filters with no `/` first, and Enter on the filtered row runs
/// the action (the R2 audit rec: a keyboard path to the click-only
/// menu chips).
#[test]
fn palette_type_to_filter_and_keybind_rows() {
    let (rx, mut conn, mut session) = two_pane_session("palette", FakeScript::default());
    // A taller host: the palette's 23 rows must fit above the fold for
    // the row-level asserts below.
    session.refit_renderer(80, 60);
    chord(&mut session, &mut conn, b':');
    drained(&rx);
    settle(&mut session, &mut conn);
    let text = overlay_text(&session).join("\n");
    for chord in ["C-b c", "C-b x", "C-b ?", "C-b C-r", "C-b d"] {
        assert!(
            text.contains(chord),
            "the row spells its chord {chord}: {text}"
        );
    }
    let settings = overlay_text(&session)
        .into_iter()
        .find(|line| line.contains("settings"))
        .expect("the settings row");
    assert!(
        !settings.contains("C-b"),
        "settings has no chord: {settings}"
    );
    // The move-tab rows: left/right spell their chords, start/end spell
    // none (the chordless move rows).
    assert!(
        text.contains("C-b <"),
        "the move-left row spells its chord: {text}"
    );
    let to_start = overlay_text(&session)
        .into_iter()
        .find(|line| line.contains("move tab to start"))
        .expect("the move-to-start row");
    assert!(
        !to_start.contains("C-b"),
        "the chordless move row spells none: {to_start}"
    );
    // Typing filters straight away (no `/` press), and Enter on the
    // filtered row runs it — `detach` ends the session.
    for byte in b"deta" {
        session.route_plain(&[*byte], &mut conn);
    }
    settle(&mut session, &mut conn);
    session.route_plain(b"\r", &mut conn);
    settle(&mut session, &mut conn);
    drained(&rx);
    assert!(session.detach_requested, "the detach action ran");
}

#[test]
fn palette_encoded_keys_edit_and_activate_the_live_filter() {
    let (_rx, mut conn, mut session) = two_pane_session("palette-keys", FakeScript::default());
    session.enter_palette();
    session.route_plain(b"settX", &mut conn);
    session.route_key(&mut conn, &TermKeyEvent::functional(TermKey::Backspace, 0));
    assert_eq!(session.picker().filter, "sett");
    assert!(session.picker().filtering);
    session.route_key(&mut conn, &TermKeyEvent::functional(TermKey::Enter, 0));
    assert!(matches!(session.modals.current, Modal::Settings(_)));
}

#[test]
fn palette_empty_results_and_selection_track_the_filtered_list() {
    let (_rx, mut conn, mut session) = two_pane_session("palette-empty", FakeScript::default());
    session.enter_palette();
    let total = session.picker().refs.len();
    let visible = session.picker_visible();
    assert!(total > visible);
    assert_eq!(
        session.renderer.overlay.as_ref().unwrap().2,
        Some((0, visible, total))
    );
    session.route_plain(b"\tk/", &mut conn);
    assert_eq!(session.picker().selected, session.picker().refs.len() - 1);
    assert!(session.picker().filtering);
    session.route_plain(b"sett", &mut conn);
    assert_eq!(session.picker().selected, 0);
    session.route_plain(b"zzz", &mut conn);
    assert!(session.picker().refs.is_empty());
    let empty = overlay_text(&session).join("\n");
    assert!(empty.contains("no matches") && empty.contains("backspace edit"));
    assert!(!empty.contains("enter run"));
    assert_eq!(session.renderer.overlay.as_ref().unwrap().2, None);
    session.picker_activate(&mut conn);
    assert!(session.is_picker());
    session.route_plain(b"\x7f\x7f\x7f\r", &mut conn);
    assert!(matches!(session.modals.current, Modal::Settings(_)));
}

#[test]
fn help_search_shows_the_active_controls_and_clears_the_caret_on_commit() {
    let (_rx, mut conn, mut session) = two_pane_session("help-edit", FakeScript::default());
    session.enter_help();
    session.help_byte(b'j');
    assert_eq!(session.help().scroll, 1);
    session.help_byte(b'k');
    assert_eq!(session.help().scroll, 0);
    session.help_byte(b'/');
    for byte in b"zoomx" {
        session.help_byte(*byte);
    }
    let text = overlay_text(&session).join("\n");
    assert!(text.contains("no matches") && text.contains("enter apply"));
    session.route_key(&mut conn, &TermKeyEvent::functional(TermKey::Backspace, 0));
    assert_eq!(session.help().filter, "zoom");
    session.help_byte(b'\r');
    let text = overlay_text(&session).join("\n");
    assert!(!text.contains('▌') && text.contains("close esc/enter"));
}

/// The palette's live filter: arrows move the selection without leaving
/// the filter (a letter afterwards still edits the query), and Enter
/// runs the selected action from the filtered list.
#[test]
fn palette_arrows_move_while_filtering() {
    use par_term_emu_core::keyboard::{TermKey, TermKeyEvent};
    let (rx, mut conn, mut session) = two_pane_session("palette-arr", FakeScript::default());
    chord(&mut session, &mut conn, b':');
    drained(&rx);
    settle(&mut session, &mut conn);
    session.route_key(&mut conn, &TermKeyEvent::functional(TermKey::Down, 0));
    settle(&mut session, &mut conn);
    assert!(
        overlay_text(&session)[0].starts_with(" /"),
        "the filter stays live through the arrow: {:#?}",
        overlay_text(&session)
    );
    session.route_plain(b"sett", &mut conn);
    settle(&mut session, &mut conn);
    session.route_plain(b"\r", &mut conn);
    settle(&mut session, &mut conn);
    drained(&rx);
    assert!(matches!(session.modals.current, Modal::Settings(_)));
}

/// Zoom toggles the cue on an ok reply (flash + ` Z |` head on the
/// status row) and back; a refused zoom leaves the cue alone.
#[cfg(unix)]
#[test]
fn zoom_chord_toggles_the_cue_only_on_success() {
    let (rx, mut conn, mut session) = two_pane_session("zoom", FakeScript::default());
    chord(&mut session, &mut conn, b'z');
    assert_eq!(drained(&rx), vec!["resize-pane -t %1 -Z".to_string()]);
    assert!(session.zoomed);
    assert_eq!(session.chrome.flash_text(), Some("zoomed"));
    let row: String = session
        .chrome
        .status_row
        .diff()
        .iter()
        .map(|(_, _, c)| c.symbol().to_string())
        .collect();
    assert!(
        row.starts_with(" Z |"),
        "the zoom head leads the row: {row}"
    );
    chord(&mut session, &mut conn, b'z');
    assert!(!session.zoomed);
    assert_eq!(session.chrome.flash_text(), Some("unzoomed"));

    let mut failing = std::collections::HashSet::new();
    failing.insert("resize-pane -t %1 -Z".to_string());
    let (_rx, mut conn, mut session) = two_pane_session(
        "zoom-no",
        FakeScript {
            failing,
            ..FakeScript::default()
        },
    );
    chord(&mut session, &mut conn, b'z');
    assert!(!session.zoomed, "a refused zoom keeps the cue off");
    assert_eq!(session.chrome.flash_text(), None);
}

/// The border chord cycles the glyph set; reaching `boxes` turns on
/// per-pane boxes at the SESSION level, so a reseed (a split is one)
/// keeps them — the regression the chord's comment names.
#[test]
fn border_cycle_reaches_boxes_that_survive_a_reseed() {
    let mut replies = std::collections::HashMap::new();
    reseed_replies(&mut replies, "@0 * main", "@0", "%1");
    let (_rx, mut conn, mut session) = two_pane_session(
        "border",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    for expected in ["double", "heavy", "ascii"] {
        chord(&mut session, &mut conn, b'B');
        assert_eq!(session.render_opts.glyphs.name(), expected);
        assert!(
            !session.render_opts.pane_borders,
            "{expected}: shared dividers"
        );
    }
    chord(&mut session, &mut conn, b'B');
    assert_eq!(session.render_opts.glyphs, Glyphs::Boxes);
    assert!(session.render_opts.pane_borders && session.renderer.pane_borders);
    assert_eq!(session.chrome.flash_text(), Some("border style: boxes"));
    session.reseed_window(&mut conn, "@0", false);
    assert!(
        session.renderer.pane_borders,
        "the re-fit renderer keeps the boxes"
    );
    chord(&mut session, &mut conn, b'B');
    assert_eq!(
        session.render_opts.glyphs,
        Glyphs::Unicode,
        "the cycle wraps"
    );
    assert!(!session.renderer.pane_borders);
}

/// `herdr` is the spelling config files wrote before the style was named
/// `boxes`: it still loads as the same style and reports its new name.
#[test]
fn the_old_herdr_spelling_still_loads_as_boxes() {
    let (_rx, _conn, mut session) = two_pane_session("borderalias", FakeScript::default());
    assert!(session.set_border_lines("herdr"), "the old spelling loads");
    assert_eq!(session.render_opts.glyphs, Glyphs::Boxes);
    assert_eq!(session.render_opts.glyphs.name(), "boxes");
    assert!(
        session.render_opts.pane_borders,
        "the style owns the paint mode"
    );
    assert!(session.set_border_lines("boxes"));
    assert_eq!(session.render_opts.glyphs.name(), "boxes");
    assert!(
        !session.set_border_lines("boxed"),
        "only the two spellings load"
    );
}

/// Card 01a11c5b: the size report declares the renderer's per-pane
/// chrome (`-I`) against a daemon that advertises `refresh-client
/// chrome`, and a runtime chrome change (the border-cycle chord leaving
/// `boxes` turns the ring off) parks a grid refit whose report re-declares
/// — here dropping `-I` — so the daemon re-sizes the PTYs. Against a
/// daemon without the token nothing is declared.
#[test]
fn border_toggle_redeclares_chrome_on_the_next_size_report() {
    let mut replies = std::collections::HashMap::new();
    replies.insert(
        "list-commands".to_string(),
        "refresh-client cell-pixels chrome\nfeatures replay-held-state".to_string(),
    );
    // Each report's layout broadcast re-lays the renderer, so the
    // focus survives into the next report.
    let layout = "%layout-change @0 0000,80x23,0,0{40x23,0,0,1,39x23,41,0,2} 0000,80x23,0,0{40x23,0,0,1,39x23,41,0,2} *";
    let mut notify = std::collections::HashMap::new();
    for report in [
        "refresh-client -t %1 -C 80x23 -I border=1,gap=0,gutter=0",
        "refresh-client -t %1 -C 80x23",
    ] {
        notify.insert(report.to_string(), layout.to_string());
    }
    let (rx, mut conn, mut session) = two_pane_session(
        "chrome-redeclare",
        FakeScript {
            replies,
            notify,
            ..FakeScript::default()
        },
    );
    session.set_border_lines("boxes");
    assert!(session.render_opts.pane_borders);
    let mut sink = RecordingSink::default();
    session
        .resize_to(&mut conn, 80, 23, &mut sink)
        .expect("resize");
    let report = wait_recorded(&rx, "refresh-client");
    assert_eq!(
        report, "refresh-client -t %1 -C 80x23 -I border=1,gap=0,gutter=0",
        "the ring is declared"
    );

    // herdr -> unicode: the ring goes away and a refit is parked.
    chord(&mut session, &mut conn, b'B');
    assert!(!session.render_opts.pane_borders);
    assert!(
        session.pending.grid_refit,
        "the chrome change parks a refit"
    );
    drained(&rx);
    session
        .resize_to(&mut conn, 80, 23, &mut sink)
        .expect("resize");
    assert_eq!(
        wait_recorded(&rx, "refresh-client"),
        "refresh-client -t %1 -C 80x23",
        "no chrome painted: nothing declared"
    );

    // Against a daemon without the token, the ring is never declared.
    let (rx, mut conn, mut session) = two_pane_session("chrome-old", FakeScript::default());
    session.set_border_lines("boxes");
    session
        .resize_to(&mut conn, 80, 23, &mut sink)
        .expect("resize");
    assert_eq!(
        wait_recorded(&rx, "refresh-client"),
        "refresh-client -t %1 -C 80x23"
    );
}

/// A size report that finds the connection closed (an eviction) leaves the
/// client running: the pump's drain sees the close next and reconnects.
#[test]
fn a_size_report_on_a_closed_connection_does_not_end_the_client() {
    let (_rx, mut conn, mut session) = two_pane_session(
        "size-closed",
        FakeScript {
            close_on: Some("refresh-client -t %1 -C 80x23".to_string()),
            ..FakeScript::default()
        },
    );
    let mut sink = RecordingSink::default();
    assert_eq!(session.resize_to(&mut conn, 80, 23, &mut sink), Ok(()));
}

/// The size report declares the connection the attach TUI (`-T`) against
/// a daemon that advertises `refresh-client tui`, so `pane-info` can name
/// the pane it shows. The declaration rides every report, after the
/// chrome; against a daemon without the token nothing is declared.
#[test]
fn the_size_report_declares_the_attach_tui_when_the_daemon_knows_the_flag() {
    let mut replies = std::collections::HashMap::new();
    replies.insert(
        "list-commands".to_string(),
        "refresh-client cell-pixels chrome tui\nfeatures replay-held-state".to_string(),
    );
    let mut sink = RecordingSink::default();
    let (rx, mut conn, mut session) = two_pane_session(
        "tui-declare",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    session
        .resize_to(&mut conn, 80, 23, &mut sink)
        .expect("resize");
    assert_eq!(
        wait_recorded(&rx, "refresh-client"),
        "refresh-client -t %1 -C 80x23 -T",
        "the report declares the TUI"
    );
    session.set_border_lines("boxes");
    session
        .resize_to(&mut conn, 100, 30, &mut sink)
        .expect("resize");
    assert_eq!(
        wait_recorded(&rx, "refresh-client"),
        "refresh-client -t %1 -C 100x30 -I border=1,gap=0,gutter=0 -T",
        "the chrome declaration keeps its place ahead of it"
    );

    // Against a daemon without the token, the TUI never declares itself.
    let (rx, mut conn, mut session) = two_pane_session("tui-old", FakeScript::default());
    session
        .resize_to(&mut conn, 80, 23, &mut sink)
        .expect("resize");
    assert_eq!(
        wait_recorded(&rx, "refresh-client"),
        "refresh-client -t %1 -C 80x23"
    );
}

/// The labels chord flips the in-border titles with a flash; the
/// status-bar chord hides/shows the row and parks a grid refit; the
/// sidebar chord opens the panel (roster queried, refit parked) and
/// closes it without re-querying.
#[test]
fn toggle_chords_flip_their_state_and_park_refits() {
    let mut replies = std::collections::HashMap::new();
    replies.insert(
        "list-workspaces".to_string(),
        "+0: alpha active\n+1: beta".to_string(),
    );
    let (rx, mut conn, mut session) = two_pane_session(
        "toggles",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    chord(&mut session, &mut conn, b'l');
    assert!(session.render_opts.show_label_in_border);
    assert_eq!(session.chrome.flash_text(), Some("labels on"));
    chord(&mut session, &mut conn, b'l');
    assert!(!session.render_opts.show_label_in_border);
    assert_eq!(session.chrome.flash_text(), Some("labels off"));

    chord(&mut session, &mut conn, b'S');
    assert!(!session.chrome.status_bar_on);
    assert!(session.pending.grid_refit);
    let mut sink = RecordingSink::default();
    assert!(
        !session.flush_status_row(&mut sink),
        "a hidden bar flushes nothing"
    );
    chord(&mut session, &mut conn, b'S');
    assert!(session.chrome.status_bar_on);
    session.pending.grid_refit = false;
    assert!(drained(&rx).is_empty(), "the local toggles touch no wire");

    chord(&mut session, &mut conn, b's');
    assert!(session.sidebar.is_on() && session.pending.grid_refit);
    assert_eq!(session.renderer.sidebar_width(), 20);
    assert_eq!(drained(&rx), vec!["list-workspaces".to_string()]);
    assert_eq!(
        session.renderer.sidebar_row_at(2, 2),
        Some(SidebarRowId::Workspace("+1".into())),
        "the queried roster fills the panel from the top"
    );
    chord(&mut session, &mut conn, b's');
    assert!(!session.sidebar.is_on());
    assert_eq!(session.renderer.sidebar_width(), 0);
    assert_eq!(session.chrome.flash_text(), Some("sidebar off"));
    assert!(drained(&rx).is_empty(), "closing re-queries nothing");
}

/// The rename chords open the prompt seeded from the live name: `,`
/// the shown window's name, `$` the focused pane's title.
#[test]
fn rename_chords_open_seeded_prompts() {
    let mut replies = std::collections::HashMap::new();
    replies.insert("list-sessions".to_string(), "$0: work".to_string());
    replies.insert("list-windows -t $0".to_string(), "@0 * editor".to_string());
    replies.insert("pane-title -t %1".to_string(), "build".to_string());
    let (_rx, mut conn, mut session) = two_pane_session(
        "rename",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    session.status.refresh(&mut conn, "@0", 1).expect("refresh");
    chord(&mut session, &mut conn, b',');
    assert!(session.is_prompt());
    assert_eq!(
        session.prompt().target,
        PromptTarget::Window("@0".to_string())
    );
    assert_eq!(session.prompt().text, "editor");
    assert_eq!(
        session.renderer.overlay.as_ref().map(|o| o.0),
        Some(crate::mux::attach::PROMPT_WINDOW_OVERLAY_TITLE)
    );
    session.leave_prompt();
    chord(&mut session, &mut conn, b'$');
    assert_eq!(session.prompt().target, PromptTarget::Pane(1));
    assert_eq!(session.prompt().text, "build");
}

/// Workspace next/prev: the active roster entry's neighbor (wrapping)
/// is selected and the view lands on its first session's active
/// window; a roster without an active marker does nothing.
#[test]
fn workspace_chords_select_the_neighbor_and_land_on_it() {
    let mut replies = std::collections::HashMap::new();
    replies.insert(
        "list-workspaces".to_string(),
        "+0: alpha active\n+1: beta".to_string(),
    );
    replies.insert(
        "list-sessions -t +1".to_string(),
        "+1: beta: $1: lab".to_string(),
    );
    replies.insert(
        "list-windows -t $1".to_string(),
        "@5 - a\n@6 * b".to_string(),
    );
    replies.insert("list-sessions".to_string(), "+1: beta: $1: lab".to_string());
    replies.insert("list-panes -t @6".to_string(), "%7".to_string());
    let (rx, mut conn, mut session) = two_pane_session(
        "ws-next",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    chord(&mut session, &mut conn, b'W');
    let lines = drained(&rx);
    // The bare switch-client query answers empty here (an old daemon's
    // shape), so the landing falls back to the first listed session; the
    // landing itself rides switch-client -t (card 01a11bd1).
    assert_eq!(
        lines[..7].to_vec(),
        vec![
            "list-workspaces",
            "select-workspace -t +1",
            "select-workspace -t +1",
            "list-sessions -t +1",
            "switch-client",
            "list-windows -t $1",
            "switch-client -t @6",
        ],
        "{lines:?}"
    );
    assert_eq!(session.window, "@6", "the session's active window");
    assert_eq!(session.status.session_id.as_deref(), Some("$1"));
    // C-w from the active +0 wraps backward to the last (+1).
    chord(&mut session, &mut conn, 0x17);
    assert!(drained(&rx).contains(&"select-workspace -t +1".to_string()));

    let mut replies = std::collections::HashMap::new();
    replies.insert(
        "list-workspaces".to_string(),
        "+0: alpha\n+1: beta".to_string(),
    );
    let (rx, mut conn, mut session) = two_pane_session(
        "ws-noact",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    chord(&mut session, &mut conn, b'W');
    assert_eq!(drained(&rx), vec!["list-workspaces".to_string()]);
    assert_eq!(session.window, "@0");
}

/// Card 01a11bd1: a workspace landing takes the session the daemon
/// resumed (the bare `switch-client` answer), not the first listed one —
/// the session every follower is told to show.
#[test]
fn workspace_landing_takes_the_resumed_session_not_the_first_listed() {
    let mut replies = std::collections::HashMap::new();
    replies.insert(
        "list-sessions -t +1".to_string(),
        "+1: beta: $1: first\n+1: beta: $2: resumed".to_string(),
    );
    replies.insert("switch-client".to_string(), "$2".to_string());
    replies.insert("list-windows -t $2".to_string(), "@9 * r".to_string());
    replies.insert("list-panes -t @9".to_string(), "%9".to_string());
    let (rx, mut conn, mut session) = two_pane_session(
        "ws-resumed",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    session.land_on_workspace(&mut conn, "+1");
    settle(&mut session, &mut conn);
    let lines = drained(&rx);
    assert!(
        lines.contains(&"list-windows -t $2".to_string()),
        "{lines:?}"
    );
    assert!(
        !lines.contains(&"list-windows -t $1".to_string()),
        "{lines:?}"
    );
    assert!(
        lines.contains(&"switch-client -t @9".to_string()),
        "{lines:?}"
    );
    assert_eq!(session.window, "@9");
}

/// Landing on a workspace with no sessions selects it but leaves the
/// view on its window and marks the status stale.
#[test]
fn landing_on_an_empty_workspace_only_marks_the_status_stale() {
    let (rx, mut conn, mut session) = two_pane_session("ws-empty", FakeScript::default());
    session.status_inflight.dirty = false;
    session.land_on_workspace(&mut conn, "+3");
    settle(&mut session, &mut conn);
    assert_eq!(
        drained(&rx),
        vec![
            "select-workspace -t +3".to_string(),
            "list-sessions -t +3".to_string(),
            "switch-client".to_string()
        ]
    );
    assert_eq!(session.window, "@0");
    assert!(session.status_inflight.dirty);
}

/// The workspace-picker chord lists the roster, opens on the active
/// row, and Enter on another row lands there; an empty roster opens
/// nothing.
#[test]
fn workspace_picker_opens_on_the_active_row_and_lands_on_enter() {
    let mut replies = std::collections::HashMap::new();
    replies.insert(
        "list-workspaces".to_string(),
        "+0: alpha\n+1: beta active\n+2: gamma".to_string(),
    );
    let (rx, mut conn, mut session) = two_pane_session(
        "wspick",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    chord(&mut session, &mut conn, b'g');
    assert!(session.is_picker());
    assert_eq!(
        session.picker().selected,
        1,
        "opens on the active workspace"
    );
    assert_eq!(
        session.renderer.overlay.as_ref().map(|o| o.0),
        Some(crate::mux::attach::WORKSPACE_PICKER_OVERLAY_TITLE)
    );
    let text = overlay_text(&session).join("\n");
    assert!(
        text.contains(">+1  beta *"),
        "the active row is marked: {text}"
    );
    assert!(text.contains(" +2  gamma"), "{text}");
    drained(&rx);
    session.route_key(&mut conn, &TermKeyEvent::functional(TermKey::Down, 0));
    settle(&mut session, &mut conn);
    session.picker_byte(&mut conn, b'\r');
    settle(&mut session, &mut conn);
    // Closing the picker drops its workspace roster with it (the state
    // lives in the closed Modal::Picker).
    assert!(!session.is_picker());
    let lines = drained(&rx);
    assert_eq!(lines[0], "select-workspace -t +2", "{lines:?}");

    let (rx, mut conn, mut session) = two_pane_session("wspick-none", FakeScript::default());
    chord(&mut session, &mut conn, b'g');
    assert!(!session.is_picker(), "no workspaces: no picker");
    assert_eq!(drained(&rx), vec!["list-workspaces".to_string()]);
}

/// Each rename target's commit spelling: the pane title and the
/// workspace name ride `wire_quote` (their parsers take one quoted
/// word), a plain window name rides UNQUOTED (a daemon from before
/// rename-window unquoted would keep the quotes). Every commit closes the prompt and
/// marks the status stale.
#[test]
fn prompt_commits_send_each_targets_wire_spelling() {
    let (rx, mut conn, mut session) = two_pane_session("prompt-ren", FakeScript::default());
    for (target, typed, wire) in [
        (
            PromptTarget::Pane(1),
            "my build",
            "select-pane -t %1 -T 'my build'",
        ),
        (
            PromptTarget::Window("@0".to_string()),
            "my notes",
            "rename-window -t @0 my notes",
        ),
        (
            PromptTarget::Window("@0".to_string()),
            "-- x",
            "rename-window -t @0 -- -- x",
        ),
        (
            PromptTarget::Workspace("+2".to_string()),
            "it's",
            "rename-workspace -t +2 'it'\\''s'",
        ),
    ] {
        session.enter_prompt(target.clone());
        session.status_inflight.dirty = false;
        type_and_commit(&mut session, &mut conn, typed);
        assert_eq!(drained(&rx), vec![wire.to_string()], "{target:?}");
        assert!(!session.is_prompt(), "{target:?}: the commit closes");
        assert_eq!(session.renderer.overlay, None);
        assert!(
            session.status_inflight.dirty,
            "{target:?}: the status re-queries"
        );
    }
}

/// An empty or whitespace-only input cancels: nothing rides the wire
/// (an empty name is not expressible on it).
#[test]
fn whitespace_only_prompt_cancels_without_sending() {
    let (rx, mut conn, mut session) = two_pane_session("prompt-empty", FakeScript::default());
    session.enter_prompt(PromptTarget::Window("@0".to_string()));
    type_and_commit(&mut session, &mut conn, "   ");
    assert!(!session.is_prompt());
    assert!(drained(&rx).is_empty());
}

/// The rename prompt refuses a name another tab of the shown session
/// shows — the prompt stays with the typed text and flashes the
/// collision — but not the tab's own current name (an unchanged commit
/// is a plain rename), and a free name commits.
#[test]
fn rename_prompt_refuses_a_taken_name_but_not_its_own() {
    let mut replies = std::collections::HashMap::new();
    replies.insert("list-sessions".to_string(), "$0: work".to_string());
    replies.insert(
        "list-windows -t $0".to_string(),
        "@0 * main\n@3 - logs".to_string(),
    );
    let (rx, mut conn, mut session) = two_pane_session(
        "prompt-ren-taken",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    session.status.refresh(&mut conn, "@0", 1).expect("refresh");
    drained(&rx);

    session.enter_prompt(PromptTarget::Window("@0".to_string()));
    assert_eq!(session.prompt().text, "main", "seeded with its own name");
    session.commit_prompt(&mut conn);
    settle(&mut session, &mut conn);
    assert!(
        !session.is_prompt(),
        "the tab's own name is not a refusal: {:?}",
        session.chrome.flash_text()
    );
    assert_eq!(drained(&rx), vec!["rename-window -t @0 main".to_string()]);

    session.enter_prompt(PromptTarget::Window("@0".to_string()));
    type_and_commit(&mut session, &mut conn, "logs");
    assert!(session.is_prompt(), "another tab's name is refused");
    assert_eq!(session.prompt().text, "logs", "the typed text stays");
    assert_eq!(
        session.chrome.flash_text(),
        Some("tab name already in use: logs")
    );
    assert!(drained(&rx).is_empty(), "nothing renames onto a taken name");

    type_and_commit(&mut session, &mut conn, "traces");
    assert!(!session.is_prompt(), "a free name commits");
    assert_eq!(drained(&rx), vec!["rename-window -t @0 traces".to_string()]);
}

/// The prompt's byte editing: printable bytes append, Backspace pops,
/// ^C clears, non-printable bytes are ignored, and Escape cancels
/// without sending; the overlay mirrors the buffer as it edits.
#[test]
fn prompt_bytes_edit_the_buffer_and_escape_cancels() {
    let (rx, mut conn, mut session) = two_pane_session("prompt-edit", FakeScript::default());
    session.enter_prompt(PromptTarget::Window("@0".to_string()));
    session.prompt_mut().text.clear();
    for &b in b"abc" {
        assert!(session.prompt_byte(&mut conn, b));
    }
    assert!(session.prompt_byte(&mut conn, 0x7f));
    assert_eq!(session.prompt().text, "ab");
    assert!(
        overlay_text(&session).join("\n").contains("ab"),
        "the overlay mirrors the buffer"
    );
    assert!(session.prompt_byte(&mut conn, 0x01), "^A is ignored");
    assert_eq!(session.prompt().text, "ab");
    assert!(session.prompt_byte(&mut conn, 0x03));
    assert_eq!(session.prompt().text, "", "^C clears the input");
    session.prompt_byte(&mut conn, b'z');
    assert!(!session.prompt_byte(&mut conn, 0x1b), "Escape closes");
    assert!(!session.is_prompt());
    assert!(drained(&rx).is_empty(), "a cancel sends nothing");
}

/// The prompt's key path: characters (including non-ASCII) append,
/// other keys are consumed without effect, Escape cancels; the mouse
/// is swallowed while it is up.
#[test]
fn prompt_keys_append_chars_and_swallow_the_mouse() {
    let (rx, mut conn, mut session) = two_pane_session("prompt-key", FakeScript::default());
    session.enter_prompt(PromptTarget::Pane(1));
    session.prompt_mut().text.clear();
    session.route_key(&mut conn, &TermKeyEvent::char_('é', 0));
    session.route_key(&mut conn, &TermKeyEvent::functional(TermKey::Left, 0));
    assert_eq!(session.prompt().text, "é");
    session.route_mouse(
        &mut conn,
        SgrMouse {
            cb: 0,
            col: 10,
            row: 6,
            release: false,
        },
    );
    assert_eq!(session.renderer.focused(), Some(1));
    assert!(session.is_prompt(), "the click did not dismiss it");
    assert!(drained(&rx).is_empty(), "the click selected nothing");
    session.route_key(&mut conn, &TermKeyEvent::functional(TermKey::Escape, 0));
    assert!(!session.is_prompt());
}

/// Shifted CSI-u text — `ESC[64;2u` decodes to Char '@' carrying the
/// shift bit — lands in the rename prompt's buffer (card 01a18127).
#[test]
fn csi_u_shifted_chars_land_in_the_rename_prompt_buffer() {
    let (_rx, mut conn, mut session) = two_pane_session("prompt-shift", FakeScript::default());
    session.enter_prompt(PromptTarget::Pane(1));
    session.prompt_mut().text.clear();
    session.route_stdin_bytes(&mut conn, b"\x1b[64;2u\x1b[65;2u");
    assert_eq!(session.prompt().text, "@A");
    assert!(session.is_prompt(), "typing left the prompt up");
}

/// The new-tab prompt seeds the next free index; its commit creates
/// the window (quoted name), selects it, and lands the view there.
/// With no session known it cancels without sending.
#[test]
fn new_window_prompt_creates_and_lands_on_the_window() {
    let script = || {
        let mut replies = std::collections::HashMap::new();
        replies.insert("new-window -t $0 -n 'logs'".to_string(), "@3".to_string());
        reseed_replies(&mut replies, "@0 - 0\n@3 * logs", "@3", "%5");
        FakeScript {
            replies,
            ..FakeScript::default()
        }
    };
    let (rx, mut conn, mut session) = two_pane_session("prompt-neww", script());
    session.status.refresh(&mut conn, "@0", 1).expect("refresh");
    drained(&rx);
    session.enter_prompt(PromptTarget::NewWindow);
    assert_eq!(
        session.prompt().text,
        "4",
        "one past the highest window ordinal (@3)"
    );
    assert_eq!(
        session.renderer.overlay.as_ref().map(|o| o.0),
        Some(crate::mux::attach::PROMPT_NEW_WINDOW_OVERLAY_TITLE)
    );
    // One canned listing serves every `list-windows`, so this roster
    // already shows the tab the commit would create; the commit itself
    // runs on a view whose roster does not (a shown name is refused —
    // `new_window_prompt_refuses_a_name_a_tab_holds`).
    session.prompt_byte(&mut conn, 0x1b);
    let (rx, mut conn, mut session) = two_pane_session("prompt-neww-commit", script());
    drained(&rx);
    session.enter_prompt(PromptTarget::NewWindow);
    type_and_commit(&mut session, &mut conn, "logs");
    let lines = drained(&rx);
    assert_eq!(lines[0], "new-window -t $0 -n 'logs'");
    assert_eq!(lines[1], "switch-client -t @3");
    assert_eq!(session.window, "@3");

    let (rx, mut conn) = recording_conn("prompt-neww-no");
    let mut orphan = WindowSession::new(80, 25);
    drained(&rx);
    orphan.enter_prompt(PromptTarget::NewWindow);
    type_and_commit(&mut orphan, &mut conn, "x");
    assert!(!orphan.is_prompt());
    assert!(drained(&rx).is_empty());
}

/// The new-tab prompt refuses a name a tab of the shown session already
/// shows: Enter keeps the prompt with the typed text and flashes the
/// collision, nothing rides the wire, and a free name then commits.
#[test]
fn new_window_prompt_refuses_a_name_a_tab_holds() {
    let mut replies = std::collections::HashMap::new();
    replies.insert("list-sessions".to_string(), "$0: work".to_string());
    replies.insert(
        "list-windows -t $0".to_string(),
        "@0 * main\n@3 - logs".to_string(),
    );
    let (rx, mut conn, mut session) = two_pane_session(
        "prompt-neww-taken",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    session.status.refresh(&mut conn, "@0", 1).expect("refresh");
    drained(&rx);
    session.enter_prompt(PromptTarget::NewWindow);
    type_and_commit(&mut session, &mut conn, "logs");
    assert!(session.is_prompt(), "a shown name keeps the prompt up");
    assert_eq!(session.prompt().text, "logs", "the typed text stays");
    assert_eq!(
        session.chrome.flash_text(),
        Some("tab name already in use: logs")
    );
    assert!(
        drained(&rx).is_empty(),
        "nothing is created under a taken name"
    );

    type_and_commit(&mut session, &mut conn, "traces");
    assert!(!session.is_prompt(), "a free name commits");
    assert_eq!(
        drained(&rx),
        vec!["new-window -t $0 -n 'traces'".to_string()]
    );
}

/// The new-workspace prompt's commit creates the workspace and lands
/// on the id the reply names; a refused create closes the prompt and
/// lands nowhere.
#[test]
fn new_workspace_prompt_creates_and_lands_or_stops_on_error() {
    let mut replies = std::collections::HashMap::new();
    replies.insert("new-workspace -n 'ops'".to_string(), "+4".to_string());
    let (rx, mut conn, mut session) = two_pane_session(
        "prompt-newws",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    session.enter_prompt(PromptTarget::NewWorkspace);
    type_and_commit(&mut session, &mut conn, "ops");
    let lines = drained(&rx);
    assert_eq!(
        lines[..4].to_vec(),
        vec![
            "new-workspace -n 'ops'",
            "select-workspace -t +4",
            "select-workspace -t +4",
            "list-sessions -t +4",
        ]
    );

    let mut failing = std::collections::HashSet::new();
    failing.insert("new-workspace -n 'ops'".to_string());
    let (rx, mut conn, mut session) = two_pane_session(
        "prompt-newws-no",
        FakeScript {
            failing,
            ..FakeScript::default()
        },
    );
    session.enter_prompt(PromptTarget::NewWorkspace);
    type_and_commit(&mut session, &mut conn, "ops");
    assert_eq!(drained(&rx), vec!["new-workspace -n 'ops'".to_string()]);
    assert!(!session.is_prompt());
}

/// The tab menu's close on a window the view is NOT showing: only
/// the kill rides the wire, and the status is marked stale.
#[test]
fn closing_an_unshown_tab_only_kills_it() {
    let (rx, mut conn, mut session) = two_pane_session("close-other", FakeScript::default());
    session.status_inflight.dirty = false;
    session.open_menu(MenuTarget::Tab("@7".to_string()));
    session.menu_click(&mut conn, 2);
    settle(&mut session, &mut conn);
    assert!(session.menu().is_none());
    assert_eq!(drained(&rx), vec!["kill-window -t @7".to_string()]);
    assert_eq!(session.window, "@0");
    assert!(session.status_inflight.dirty);
}

/// Closing the SHOWN tab lands on the session's `*`-marked survivor
/// (not merely the first window); closing the last window leaves
/// nothing to land on and marks the view stale instead.
#[test]
fn closing_the_shown_tab_lands_on_the_marked_survivor() {
    let mut replies = std::collections::HashMap::new();
    reseed_replies(&mut replies, "@1 - one\n@2 * two", "@2", "%4");
    let (rx, mut conn, mut session) = two_pane_session(
        "close-shown",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    session.open_menu(MenuTarget::Tab("@0".to_string()));
    session.menu_click(&mut conn, 2);
    settle(&mut session, &mut conn);
    let lines = drained(&rx);
    assert_eq!(
        lines[..3].to_vec(),
        vec![
            "kill-window -t @0",
            "list-windows -t $0",
            "switch-client -t @2"
        ]
    );
    assert_eq!(session.window, "@2");

    let (rx, mut conn, mut session) = two_pane_session("close-last", FakeScript::default());
    session.status_inflight.dirty = false;
    session.open_menu(MenuTarget::Tab("@0".to_string()));
    session.menu_click(&mut conn, 2);
    settle(&mut session, &mut conn);
    assert_eq!(
        drained(&rx),
        vec![
            "kill-window -t @0".to_string(),
            "list-windows -t $0".to_string()
        ]
    );
    assert_eq!(session.window, "@0");
    assert!(session.status_inflight.dirty);
}

/// The tab menu's move rows: one row per move for the RIGHT-CLICKED
/// tab — `move-window -s {id} -t {slot}` from the cached window order;
/// an edge left flashes and sends nothing (the move chords' rule).
#[test]
fn tab_menu_move_rows_reorder_the_targeted_tab() {
    let lines = |body: &[&str]| body.iter().map(|l| l.to_string()).collect::<Vec<_>>();
    let (rx, mut conn, mut session) = two_pane_session("tab-move", FakeScript::default());
    session.status.apply_snapshot_for_test(&lines(&[
        "snapshot 1",
        "workspace +0 * default",
        "session $0 * +0 work",
        "window @0 - one",
        "window @1 * one",
        "pane %0",
        "pane %1",
    ]));
    session.status_inflight.dirty = false;
    session.open_menu(MenuTarget::Tab("@1".to_string()));
    session.menu_click(&mut conn, 6); // the "move to start" row
    settle(&mut session, &mut conn);
    assert_eq!(drained(&rx), vec!["move-window -s @1 -t 0".to_string()]);
    assert!(session.status_inflight.dirty);

    // The first tab's move left flashes and sends nothing.
    let (rx, mut conn, mut session) = two_pane_session("tab-move-edge", FakeScript::default());
    session.status.apply_snapshot_for_test(&lines(&[
        "snapshot 1",
        "workspace +0 * default",
        "session $0 * +0 work",
        "window @0 - one",
        "window @1 * one",
        "pane %0",
        "pane %1",
    ]));
    session.status_inflight.dirty = false;
    session.open_menu(MenuTarget::Tab("@0".to_string()));
    session.menu_click(&mut conn, 4); // the "move left" row
    settle(&mut session, &mut conn);
    assert_eq!(drained(&rx), Vec::<String>::new());
    assert_eq!(
        session.chrome.flash_text(),
        Some("already the first tab"),
        "the edge press flashes"
    );
}

/// The palette's `move tab to start` row: typing filters to it and
/// Enter sends the shown window's move — the same move-window command
/// the tab menu's row sends for its right-clicked tab.
#[test]
fn palette_move_tab_rows_send_the_move_window_command() {
    let lines = |body: &[&str]| body.iter().map(|l| l.to_string()).collect::<Vec<_>>();
    let (rx, mut conn, mut session) = two_pane_session("palette-move", FakeScript::default());
    // The shown window (@0) seeded NOT first: the start move has a slot
    // to change.
    session.status.apply_snapshot_for_test(&lines(&[
        "snapshot 1",
        "workspace +0 * default",
        "session $0 * +0 work",
        "window @1 * one",
        "window @0 - one",
        "pane %0",
        "pane %1",
    ]));
    chord(&mut session, &mut conn, b':');
    drained(&rx);
    settle(&mut session, &mut conn);
    for byte in b"to start" {
        session.route_plain(&[*byte], &mut conn);
    }
    settle(&mut session, &mut conn);
    session.route_plain(b"\r", &mut conn);
    settle(&mut session, &mut conn);
    let sent = drained(&rx);
    assert!(
        !matches!(session.modals.current, Modal::Picker(_)),
        "the palette dismissed after running the action"
    );
    assert_eq!(
        sent.iter()
            .filter(|command| command.starts_with("move-window"))
            .collect::<Vec<_>>(),
        vec!["move-window -s @0 -t 0"],
        "the move-window command rode the wire: {sent:?}"
    );
}

/// The workspace menu's close: when the shown session lives in the
/// killed workspace, the view lands on the first surviving one; when
/// it does not, only the kill rides; when none survive, the view is
/// marked stale.
#[test]
fn closing_a_workspace_lands_on_a_survivor_only_when_it_was_shown() {
    let mut replies = std::collections::HashMap::new();
    replies.insert(
        "list-sessions -t +0".to_string(),
        "+0: main: $0: work".to_string(),
    );
    replies.insert("list-workspaces".to_string(), "+1: beta active".to_string());
    let (rx, mut conn, mut session) = two_pane_session(
        "closews-shown",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    session.open_menu(MenuTarget::Workspace("+0".to_string()));
    session.menu_click(&mut conn, 2);
    settle(&mut session, &mut conn);
    let lines = drained(&rx);
    assert_eq!(
        lines[..5].to_vec(),
        vec![
            "list-sessions -t +0",
            "kill-workspace -t +0",
            "list-workspaces",
            "select-workspace -t +1",
            "select-workspace -t +1",
        ]
    );

    // Another workspace's close: the shown session is not inside it.
    let mut replies = std::collections::HashMap::new();
    replies.insert(
        "list-sessions -t +5".to_string(),
        "+5: far: $9: else".to_string(),
    );
    let (rx, mut conn, mut session) = two_pane_session(
        "closews-other",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    session.status_inflight.dirty = false;
    session.open_menu(MenuTarget::Workspace("+5".to_string()));
    session.menu_click(&mut conn, 2);
    settle(&mut session, &mut conn);
    assert_eq!(
        drained(&rx),
        vec![
            "list-sessions -t +5".to_string(),
            "kill-workspace -t +5".to_string()
        ]
    );
    assert!(session.status_inflight.dirty);

    // The last workspace: nothing survives to land on.
    let mut replies = std::collections::HashMap::new();
    replies.insert(
        "list-sessions -t +0".to_string(),
        "+0: main: $0: work".to_string(),
    );
    let (rx, mut conn, mut session) = two_pane_session(
        "closews-last",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    session.status_inflight.dirty = false;
    session.open_menu(MenuTarget::Workspace("+0".to_string()));
    session.menu_click(&mut conn, 2);
    settle(&mut session, &mut conn);
    assert_eq!(
        drained(&rx),
        vec![
            "list-sessions -t +0".to_string(),
            "kill-workspace -t +0".to_string(),
            "list-workspaces".to_string()
        ]
    );
    assert!(session.status_inflight.dirty);
    assert_eq!(session.window, "@0");
}

/// A repo workspace with linked worktree workspaces: the menu's close
/// is refused by the group rule, so the client flashes the linked count
/// and the `-g` remedy instead of silently doing nothing, and the
/// workspace's next menu offers `close group`, which sends
/// `kill-workspace -g` — landing on a survivor when the view's session
/// lived in a linked member.
#[test]
fn refused_workspace_close_flashes_and_arms_the_group_close() {
    let refusal = "workspace +0 has linked worktree workspaces (+1, +2); use -g to close the group";
    let mut replies = std::collections::HashMap::new();
    replies.insert(
        "list-sessions -t +0".to_string(),
        "+0: app: $9: main".to_string(),
    );
    replies.insert("kill-workspace -t +0".to_string(), refusal.to_string());
    replies.insert(
        "list-sessions".to_string(),
        "+0: app: $9: main\n+2: app/feat: $0: work\n+3: other: $4: misc".to_string(),
    );
    replies.insert(
        "list-workspaces".to_string(),
        "+3: other active".to_string(),
    );
    let failing = std::collections::HashSet::from(["kill-workspace -t +0".to_string()]);
    let (rx, mut conn, mut session) = two_pane_session(
        "closews-group",
        FakeScript {
            replies,
            failing,
            ..FakeScript::default()
        },
    );
    session.status_inflight.dirty = false;
    session.open_menu(MenuTarget::Workspace("+0".to_string()));
    assert_eq!(overlay_text(&session)[2].trim(), "close");
    session.menu_click(&mut conn, 2);
    settle(&mut session, &mut conn);
    assert_eq!(
        drained(&rx),
        vec![
            "list-sessions -t +0".to_string(),
            "kill-workspace -t +0".to_string()
        ],
        "a refused close lands nowhere"
    );
    let flash = session.chrome.flash_text().expect("the refusal flashes");
    assert!(
        flash.contains("2 linked worktrees") && flash.contains("-g"),
        "{flash}"
    );
    assert!(!session.status_inflight.dirty, "nothing closed");

    // The same workspace's menu now offers the group close in place.
    session.open_menu(MenuTarget::Workspace("+0".to_string()));
    assert_eq!(overlay_text(&session)[2].trim(), "close group");
    assert_eq!(
        session.menu().expect("menu up").actions[2],
        Some(MenuAction::CloseGroup)
    );
    // The offer lapsing while the menu is up never relabels a row that
    // still dispatches the group close.
    let until = session.modals.group_close.as_ref().expect("armed").until;
    session.modals.group_close.as_mut().expect("armed").until = std::time::Instant::now();
    session.repaint_menu();
    assert_eq!(overlay_text(&session)[2].trim(), "close group");
    session.modals.group_close.as_mut().expect("armed").until = until;
    // Another workspace's menu keeps the plain close.
    session.leave_menu();
    session.open_menu(MenuTarget::Workspace("+3".to_string()));
    assert_eq!(overlay_text(&session)[2].trim(), "close");
    session.leave_menu();

    session.open_menu(MenuTarget::Workspace("+0".to_string()));
    session.menu_click(&mut conn, 2);
    settle(&mut session, &mut conn);
    let lines = drained(&rx);
    assert_eq!(
        lines[..4].to_vec(),
        vec![
            "list-sessions",
            "kill-workspace -t +0 -g",
            "list-workspaces",
            "select-workspace -t +3",
        ],
        "the view's session lived in linked member +2, so the group close lands"
    );
    assert!(session.modals.group_close.is_none(), "the offer is spent");
}

/// The group refusal's member list parses out of the daemon's error
/// text; any other reply is not a group refusal.
#[test]
fn group_refusal_parses_only_the_group_rule() {
    assert_eq!(
        crate::mux::attach::render::modal_menu::parse_group_refusal(
            "workspace +0 has linked worktree workspaces (+4); use -g to close the group"
        ),
        Some(vec!["+4".to_string()])
    );
    assert_eq!(
        crate::mux::attach::render::modal_menu::parse_group_refusal("no such workspace: +9"),
        None
    );
    assert_eq!(
        crate::mux::attach::render::modal_menu::group_refusal_flash("app", 1),
        "app: 1 linked worktree - menu 'close group' sends -g"
    );
}

/// The workspace menu's `respawn on exit` row sends the toggle and
/// flashes the state the daemon replies.
#[test]
fn workspace_menu_respawn_row_toggles_and_flashes_the_state() {
    let mut replies = std::collections::HashMap::new();
    replies.insert(
        "set-workspace-respawn -t +2 toggle".to_string(),
        "on".to_string(),
    );
    let (rx, mut conn, mut session) = two_pane_session(
        "menu-respawn",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    session.open_menu(MenuTarget::Workspace("+2".to_string()));
    assert_eq!(overlay_text(&session)[4].trim(), "respawn on exit");
    session.menu_click(&mut conn, 4);
    assert!(session.menu().is_none(), "the click closes the menu");
    settle(&mut session, &mut conn);
    assert_eq!(
        drained(&rx),
        vec!["set-workspace-respawn -t +2 toggle".to_string()]
    );
    assert_eq!(session.chrome.flash_text(), Some("respawn on exit: on"));
}

/// The workspace menu's `exit:` rows send `set-exit-action -t {id}
/// {value}` and flash the state the daemon replies; the click closes
/// the menu like every row dispatch.
#[test]
fn workspace_menu_exit_rows_send_set_exit_action_and_flash() {
    let mut replies = std::collections::HashMap::new();
    replies.insert("set-exit-action -t +2 hold".to_string(), "hold".to_string());
    let (rx, mut conn, mut session) = two_pane_session(
        "menu-exit",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    session.open_menu(MenuTarget::Workspace("+2".to_string()));
    let text = overlay_text(&session);
    assert_eq!(text[5].trim(), "exit: remove");
    assert_eq!(text[6].trim(), "exit: hold");
    assert_eq!(text[7].trim(), "exit: shell");
    session.menu_click(&mut conn, 6);
    assert!(session.menu().is_none(), "the click closes the menu");
    settle(&mut session, &mut conn);
    assert_eq!(drained(&rx), vec!["set-exit-action -t +2 hold".to_string()]);
    assert_eq!(session.chrome.flash_text(), Some("exit action: hold"));
}

/// The tab and workspace menus' remaining rows open their prompts
/// with the right target and seed; keys/bytes other than q/Escape
/// leave the menu up.
#[test]
fn menu_rows_open_their_prompts_and_q_or_escape_close() {
    let (rx, mut conn, mut session) = two_pane_session("menu-rows", FakeScript::default());
    for (target, row, expected) in [
        (
            MenuTarget::Tab("@9".to_string()),
            1,
            PromptTarget::Window("@9".to_string()),
        ),
        (
            MenuTarget::Tab("@9".to_string()),
            3,
            PromptTarget::NewWindow,
        ),
        (
            MenuTarget::Workspace("+2".to_string()),
            1,
            PromptTarget::Workspace("+2".to_string()),
        ),
        (
            MenuTarget::Workspace("+2".to_string()),
            3,
            PromptTarget::NewWorkspace,
        ),
    ] {
        session.open_menu(target.clone());
        session.menu_click(&mut conn, row);
        assert!(session.menu().is_none());
        assert!(session.is_prompt(), "{target:?} row {row}");
        assert_eq!(session.prompt().target, expected);
        session.leave_prompt();
    }
    assert!(drained(&rx).is_empty(), "opening prompts sends nothing");

    session.open_menu(MenuTarget::Tab("@0".to_string()));
    assert_eq!(
        overlay_text(&session)[0],
        " @0 ",
        "an unknown window's menu names its id"
    );
    session.menu_click(&mut conn, 9);
    settle(&mut session, &mut conn);
    assert!(session.menu().is_some(), "an off-panel row is consumed");
    assert!(
        session.menu_byte(&mut conn, b'x'),
        "other bytes leave it up"
    );
    session.route_key(&mut conn, &TermKeyEvent::functional(TermKey::Down, 0));
    assert!(session.menu().is_some());
    session.route_key(&mut conn, &TermKeyEvent::functional(TermKey::Escape, 0));
    assert!(session.menu().is_none());
    session.open_menu(MenuTarget::Commands);
    session.route_plain(b"aq", &mut conn);
    assert!(session.menu().is_none(), "q in a plain run closes the menu");
    assert!(drained(&rx).is_empty(), "nothing leaked into the pane");
}

/// prefix n / p: the next/previous window of the shown session,
/// wrapping at both ends; a refused select leaves the view put; a
/// view whose window vanished from the list moves nowhere.
#[test]
fn window_switch_chords_wrap_and_respect_a_refused_select() {
    let mut replies = std::collections::HashMap::new();
    reseed_replies(&mut replies, "@0 * a\n@1 - b\n@2 - c", "@2", "%6");
    let (rx, mut conn, mut session) = two_pane_session(
        "win-sw",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    chord(&mut session, &mut conn, b'p');
    let lines = drained(&rx);
    assert_eq!(
        lines[..2].to_vec(),
        vec!["list-windows -t $0", "switch-client -t @2"],
        "p from the first window wraps to the last"
    );
    assert_eq!(session.window, "@2");
    chord(&mut session, &mut conn, b'n');
    assert_eq!(
        drained(&rx)[1],
        "switch-client -t @0",
        "n from the last wraps to the first"
    );

    let mut replies = std::collections::HashMap::new();
    replies.insert(
        "list-windows -t $0".to_string(),
        "@0 * a\n@1 - b".to_string(),
    );
    // Both landing spellings refused (the window is gone): the
    // switch-client attempt, then the select-window fallback an older
    // daemon answers — and no reseed.
    let mut failing = std::collections::HashSet::new();
    failing.insert("switch-client -t @1".to_string());
    failing.insert("select-window -t @1".to_string());
    let (rx, mut conn, mut session) = two_pane_session(
        "win-sw-no",
        FakeScript {
            replies,
            failing,
            ..FakeScript::default()
        },
    );
    chord(&mut session, &mut conn, b'n');
    assert_eq!(
        drained(&rx),
        vec![
            "list-windows -t $0".to_string(),
            "switch-client -t @1".to_string(),
            "select-window -t @1".to_string()
        ],
        "a refused landing reseeds nothing"
    );
    assert_eq!(session.window, "@0");

    session.window = "@8".to_string();
    chord(&mut session, &mut conn, b'n');
    assert_eq!(
        drained(&rx),
        vec!["list-windows -t $0".to_string()],
        "an unlisted shown window: nowhere to move from"
    );
}

/// prefix ( / ): the neighbor session in roster order (wrapping),
/// landing on its `*` window; a stale shown window (not in its
/// session any more) falls back to the roster head.
#[test]
fn session_switch_chords_land_on_the_neighbors_active_window() {
    let mut replies = std::collections::HashMap::new();
    replies.insert(
        "list-sessions".to_string(),
        "$0: work\n$1: lab\n$2: ops".to_string(),
    );
    replies.insert("list-windows -t $0".to_string(), "@0 * a".to_string());
    replies.insert(
        "list-windows -t $2".to_string(),
        "@7 - x\n@8 * y".to_string(),
    );
    replies.insert("list-windows -t $1".to_string(), "@4 - only".to_string());
    let (rx, mut conn, mut session) = two_pane_session(
        "sess-sw",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    chord(&mut session, &mut conn, b'(');
    let lines = drained(&rx);
    assert_eq!(
        lines[..4].to_vec(),
        vec![
            "list-sessions",
            "list-windows -t $0",
            "list-windows -t $2",
            "switch-client -t @8"
        ],
        "( from the head wraps to the last session's active window"
    );
    assert_eq!(session.window, "@8");

    // A stale state: the shown window is not in $0's list, so the
    // head ($0) is the base and ) moves to $1, whose only window is
    // unmarked — the first window is the landing.
    session.window = "@99".to_string();
    session.status.session_id = Some("$0".to_string());
    chord(&mut session, &mut conn, b')');
    let lines = drained(&rx);
    assert_eq!(lines[2], "list-windows -t $1", "{lines:?}");
    assert_eq!(lines[3], "switch-client -t @4");
}

/// prefix o cycles focus through the layout order (wrapping) and
/// tells the daemon; a single pane does nothing.
#[test]
fn cycle_chord_walks_the_layout_and_wraps() {
    let (rx, mut conn, mut session) = two_pane_session("cycle", FakeScript::default());
    chord(&mut session, &mut conn, b'o');
    assert_eq!(session.renderer.focused(), Some(2));
    chord(&mut session, &mut conn, b'o');
    assert_eq!(session.renderer.focused(), Some(1), "wraps to the first");
    assert_eq!(
        drained(&rx),
        vec![
            "select-pane -t %2".to_string(),
            "select-pane -t %1".to_string()
        ]
    );
}

/// The plain-byte router's own cases: a literal prefix (prefix
/// prefix) forwards one prefix byte, an unbound chord key is
/// consumed, typed bytes forward as hex `send-keys`, `d` detaches,
/// and resize mode swallows a typed run while leaving the mode.
#[test]
fn plain_router_forwards_literals_and_consumes_unbound_keys() {
    let (rx, mut conn, mut session) = two_pane_session("plain", FakeScript::default());
    assert!(!session.route_plain(
        &[crate::mux::attach::C_B, crate::mux::attach::C_B, b'a'],
        &mut conn,
    ));
    settle(&mut session, &mut conn);
    assert_eq!(drained(&rx), vec!["send-keys -t %1 -H 02 61".to_string()]);
    assert!(!session.route_plain(&[crate::mux::attach::C_B, b'Q'], &mut conn));
    settle(&mut session, &mut conn);
    assert!(drained(&rx).is_empty(), "an unbound chord key is consumed");
    // A prefix at the END of one run completes in the next run.
    assert!(!session.route_plain(&[crate::mux::attach::C_B], &mut conn));
    settle(&mut session, &mut conn);
    assert!(session.chords.input_route.prefix_pending);
    assert!(session.route_plain(b"d", &mut conn), "d detaches");
    settle(&mut session, &mut conn);

    session.modals.current = Modal::Resize;
    assert!(!session.route_plain(b"xyz", &mut conn));
    settle(&mut session, &mut conn);
    assert!(!session.is_resize(), "a typed run leaves resize mode");
    assert_eq!(
        drained(&rx),
        vec!["send-keys -t %1 -H 79 7a".to_string()],
        "only the key that leaves it is consumed"
    );
}

/// IME / CJK input after the prefix: a non-ASCII chord key is
/// swallowed whole (split across runs too) with a hint, so the pane
/// never receives a torn UTF-8 tail; a fullwidth form folds to its
/// ASCII chord (fullwidth `ｄ` detaches); CJK typed without the prefix
/// forwards verbatim.
#[test]
fn non_ascii_chord_key_is_swallowed_whole_or_folded() {
    let (rx, mut conn, mut session) = two_pane_session("cjk-chord", FakeScript::default());
    let kanji = "中".as_bytes();
    assert!(!session.route_plain(&[crate::mux::attach::C_B, kanji[0]], &mut conn));
    assert!(
        session.chords.input_route.prefix_pending,
        "armed until the character completes"
    );
    assert!(!session.route_plain(&kanji[1..], &mut conn));
    settle(&mut session, &mut conn);
    assert!(!session.chords.input_route.prefix_pending);
    assert!(drained(&rx).is_empty(), "no byte of it reached the pane");
    assert_eq!(
        session.chrome.flash_text(),
        Some(super::super::input_route::keyboard::non_ascii_chord_hint('中').as_str())
    );

    assert!(!session.route_plain("日本".as_bytes(), &mut conn));
    settle(&mut session, &mut conn);
    assert_eq!(
        drained(&rx),
        vec!["send-keys -t %1 -H e6 97 a5 e6 9c ac".to_string()]
    );

    let mut chord = vec![crate::mux::attach::C_B];
    chord.extend_from_slice("ｄ".as_bytes());
    assert!(
        session.route_plain(&chord, &mut conn),
        "fullwidth d detaches"
    );
}

/// The modal text fields take committed IME text: CJK typed into the
/// rename prompt reassembles from its UTF-8 bytes and commits on the
/// wire intact (quoted for select-pane, verbatim for rename-window),
/// and the picker filter accepts it too.
#[test]
fn cjk_text_reaches_the_prompt_and_commits_intact() {
    let (rx, mut conn, mut session) = two_pane_session("cjk-prompt", FakeScript::default());
    session.enter_prompt(PromptTarget::Pane(1));
    type_and_commit(&mut session, &mut conn, "ビルド 1");
    assert_eq!(
        drained(&rx),
        vec!["select-pane -t %1 -T 'ビルド 1'".to_string()]
    );
    session.enter_prompt(PromptTarget::Window("@0".to_string()));
    type_and_commit(&mut session, &mut conn, "編集");
    assert_eq!(drained(&rx), vec!["rename-window -t @0 編集".to_string()]);

    // A torn byte (stray continuation) never enters the field.
    session.enter_prompt(PromptTarget::Pane(1));
    session.prompt_mut().text.clear();
    session.route_plain(&[0x80, b'a'], &mut conn);
    assert_eq!(session.prompt().text, "a");
}

/// The copy-mode search line takes CJK and the render status row paints
/// it whole: each wide glyph two columns, the next glyph past its right
/// half (one char per cell would let the buffer diff skip the glyph
/// after every wide one).
#[test]
fn cjk_search_echo_paints_whole_in_the_status_row() {
    let (_rx, mut conn, mut session) = two_pane_session("cjk-search", FakeScript::default());
    chord(&mut session, &mut conn, b'[');
    assert!(session.is_copy());
    assert!(!session.route_plain("/日本語".as_bytes(), &mut conn));
    assert_eq!(session.copy_state().search_query, "日本語");
    let text = status_row_text(&mut session);
    assert!(text.contains("search: 日本語"), "{text:?}");
}

/// prefix + arrow focuses the neighbor in that direction (an edge
/// sends nothing); Shift+arrow swaps with it and flashes, and at an
/// edge flashes "no pane in that direction" without a swap. While
/// zoomed the cached daemon layout is the geometry, so an arrow can
/// aim at a pane the zoomed renderer does not even hold.
#[test]
fn prefix_arrows_navigate_swap_and_aim_through_a_zoom() {
    let (rx, mut conn, mut session) = two_pane_session("arrows", FakeScript::default());
    let right = TermKeyEvent::functional(TermKey::Right, 0);
    let left = TermKeyEvent::functional(TermKey::Left, 0);
    session.prefix_pane_arrow(&mut conn, &left);
    settle(&mut session, &mut conn);
    assert!(drained(&rx).is_empty(), "the left edge: nowhere to go");
    session.prefix_pane_arrow(&mut conn, &right);
    settle(&mut session, &mut conn);
    assert_eq!(session.renderer.focused(), Some(2));
    assert_eq!(drained(&rx), vec!["select-pane -t %2".to_string()]);
    session.prefix_pane_arrow(
        &mut conn,
        &TermKeyEvent::functional(TermKey::Right, par_term_emu_core::keyboard::modifiers::ALT),
    );
    settle(&mut session, &mut conn);
    assert!(drained(&rx).is_empty(), "a non-shift modifier is ignored");

    let shift = par_term_emu_core::keyboard::modifiers::SHIFT;
    session.prefix_pane_arrow(&mut conn, &TermKeyEvent::functional(TermKey::Right, shift));
    settle(&mut session, &mut conn);
    assert!(drained(&rx).is_empty());
    assert_eq!(
        session.chrome.flash_text(),
        Some("no pane in that direction")
    );
    session.prefix_pane_arrow(&mut conn, &TermKeyEvent::functional(TermKey::Left, shift));
    settle(&mut session, &mut conn);
    assert_eq!(drained(&rx), vec!["swap-pane -s %2 -t %1".to_string()]);
    assert_eq!(session.chrome.flash_text(), Some("swapped %2 with %1"));
}

/// The `%layout-change` of the two-pane window with `pane` zoomed.
fn zoomed_on(pane: u32) -> String {
    format!("%layout-change @0 {TWO_PANE_LAYOUT} 0000,80x24,0,0,{pane} *Z")
}

fn apply_zoom(
    session: &mut WindowSession,
    conn: &mut crate::mux::attach::conn::AttachConn,
    pane: u32,
) {
    session.on_layout_change(TWO_PANE_LAYOUT, &format!("0000,80x24,0,0,{pane}"), "*Z");
    pump_until_quiet(session, conn);
    session.renderer.focus(pane);
    assert!(session.zoomed);
    assert_eq!(session.renderer.layout().len(), 1);
}

/// r7-attach-01: the arrows and `o` leave a zoom entered through the
/// daemon's `%layout-change`, and the text behind them goes where they
/// landed.
#[test]
fn a_chord_leaves_a_zoom_for_the_neighbor() {
    let cases: [(&str, &str, u32, u32); 3] = [
        ("z-left", "\x02\x1b[Dls", 2, 1),
        ("z-right", "\x02\x1b[Cls", 1, 2),
        ("z-cycle", "\x02ols", 1, 2),
    ];
    for (tag, run, from, to) in cases {
        let unzoomed = format!("%layout-change @0 {TWO_PANE_LAYOUT} {TWO_PANE_LAYOUT} *");
        let mut notify = std::collections::HashMap::new();
        // The daemon writes the select's reply ahead of the unzoom's push.
        notify.insert("switch-client".to_string(), unzoomed);
        let (rx, mut conn, mut session) = two_pane_session(
            tag,
            FakeScript {
                notify,
                ..FakeScript::default()
            },
        );
        apply_zoom(&mut session, &mut conn, from);
        drained(&rx);
        session.route_stdin_bytes(&mut conn, run.as_bytes());
        pump_until_quiet(&mut session, &mut conn);
        let sent: Vec<String> = drained(&rx)
            .into_iter()
            .filter(|l| {
                ["select-pane", "switch-client", "send-keys"]
                    .iter()
                    .any(|verb| l.starts_with(verb))
            })
            .collect();
        assert_eq!(
            sent,
            [
                format!("select-pane -t %{to}"),
                "switch-client".to_string(),
                format!("send-keys -t %{to} -H 6c 73"),
            ],
            "{tag}"
        );
        assert_eq!(session.renderer.focused(), Some(to), "{tag}");
    }
}

/// r7-attach-01: a shifted arrow aims through the zoom, and a refused
/// select keeps the view and releases the input.
#[test]
fn a_zoomed_swap_and_a_refused_select() {
    let mut notify = std::collections::HashMap::new();
    notify.insert("swap-pane -s %2 -t %1".to_string(), zoomed_on(2));
    let mut failing = std::collections::HashSet::new();
    failing.insert("select-pane -t %1".to_string());
    let (rx, mut conn, mut session) = two_pane_session(
        "z-swap",
        FakeScript {
            notify,
            failing,
            ..FakeScript::default()
        },
    );
    apply_zoom(&mut session, &mut conn, 2);
    drained(&rx);
    session.route_stdin_bytes(&mut conn, b"\x02\x1b[1;2D");
    pump_until_quiet(&mut session, &mut conn);
    let sent = drained(&rx);
    assert!(
        sent.contains(&"swap-pane -s %2 -t %1".to_string()),
        "{sent:?}"
    );

    // The swap chord counts the whole tree too.
    session.route_stdin_bytes(&mut conn, b"\x02}");
    pump_until_quiet(&mut session, &mut conn);
    let sent = drained(&rx);
    assert!(sent.iter().any(|l| l.starts_with("swap-pane")), "{sent:?}");

    session.route_stdin_bytes(&mut conn, b"\x02\x1b[Dls");
    pump_until_quiet(&mut session, &mut conn);
    let sent = drained(&rx);
    assert_eq!(typed_lines(&sent), ["send-keys -t %2 -H 6c 73"], "{sent:?}");
    assert_eq!(session.pending.layout_focus, None);
}

/// r7-attach-01: an agent-row click on a pane the zoom hides lands on it.
#[test]
fn a_row_click_leaves_a_zoom_for_its_pane() {
    let mut notify = std::collections::HashMap::new();
    // The unzoom is the select's push, ahead of the landing query's reply.
    notify.insert(
        "select-pane -t %1".to_string(),
        format!("%layout-change @0 {TWO_PANE_LAYOUT} {TWO_PANE_LAYOUT} *"),
    );
    let mut replies = std::collections::HashMap::new();
    replies.insert("switch-client -t %1".to_string(), "@0".to_string());
    let (rx, mut conn, mut session) = two_pane_session(
        "z-row",
        FakeScript {
            notify,
            replies,
            ..FakeScript::default()
        },
    );
    apply_zoom(&mut session, &mut conn, 2);
    drained(&rx);
    session.navigation(|s| s.focus_pane(&mut conn, 1));
    session.route_stdin_bytes(&mut conn, b"ls");
    pump_until_quiet(&mut session, &mut conn);
    let sent = drained(&rx);
    assert_eq!(typed_lines(&sent), ["send-keys -t %1 -H 6c 73"], "{sent:?}");
    assert_eq!(session.renderer.focused(), Some(1));
}

/// Copy mode's functional keys: Up/PgUp roam back, Down/PgDn forward,
/// Home/End jump the line's ends, and q (plain byte or key) leaves the
/// mode back at live.
#[test]
fn copy_mode_keys_move_the_cursor_and_exit() {
    let (_rx, mut conn, mut session) = two_pane_session("copykeys", FakeScript::default());
    for i in 0..60 {
        session
            .renderer
            .feed_output(1, format!("line{i}\r\n").as_bytes());
    }
    chord(&mut session, &mut conn, b'[');
    assert!(session.is_copy());
    let start = session.copy_state().cursor_absolute_line;
    session.copy_mode_input(&mut conn, &TermKeyEvent::functional(TermKey::Up, 0));
    assert_eq!(session.copy_state().cursor_absolute_line, start - 1);
    session.copy_mode_input(&mut conn, &TermKeyEvent::functional(TermKey::Down, 0));
    assert_eq!(session.copy_state().cursor_absolute_line, start);
    session.copy_mode_input(&mut conn, &TermKeyEvent::functional(TermKey::PageDown, 0));
    assert_eq!(
        session.copy_state().cursor_absolute_line.min(start),
        start,
        "a page down clamps at the buffer bottom"
    );
    session.copy_mode_input(&mut conn, &TermKeyEvent::functional(TermKey::PageUp, 0));
    session.copy_mode_input(&mut conn, &TermKeyEvent::functional(TermKey::Home, 0));
    assert_eq!(session.copy_state().cursor_col, 0, "Home is line start");
    session.copy_mode_input(&mut conn, &TermKeyEvent::functional(TermKey::End, 0));
    assert!(session.copy_state().cursor_col > 0, "End is line end");
    session.route_key(&mut conn, &TermKeyEvent::char_('q', 0));
    assert!(!session.is_copy(), "q leaves too");
    assert_eq!(session.renderer.scroll_offset_of(1), 0, "back at live");
}

/// prefix [ enters copy mode on EVERY pane — an empty-scrollback pane
/// roams its visible screen. Typed bytes never reach the pane and q
/// leaves it.
#[test]
fn scroll_chord_enters_copy_mode_on_every_pane() {
    let (rx, mut conn, mut session) = two_pane_session("copychord", FakeScript::default());
    chord(&mut session, &mut conn, b'[');
    assert!(
        session.is_copy(),
        "an empty pane enters: it roams the screen"
    );
    session.route_plain(b"abc", &mut conn);
    assert!(session.is_copy());
    assert!(drained(&rx).is_empty(), "typed bytes stay out of the pane");
    session.route_plain(b"q", &mut conn);
    assert!(!session.is_copy());
}

/// An alt-screen pane enters copy mode too: the mode roams the alt
/// screen's visible rows (the frozen snapshot).
#[test]
fn scroll_chord_enters_copy_mode_on_alt_screen() {
    let (_rx, mut conn, mut session) = two_pane_session("copyalt", FakeScript::default());
    session
        .renderer
        .feed_output(1, b"\x1b[?1049h".to_vec().as_slice());
    assert!(session
        .renderer
        .pane_terminal(1)
        .expect("pane")
        .is_alt_screen_active());
    chord(&mut session, &mut conn, b'[');
    assert!(session.is_copy(), "alt screen roams its visible rows");
    session.route_plain(b"q", &mut conn);
    assert!(!session.is_copy());
}

/// The help panel's key path: j/k and arrows scroll (clamped at the
/// top), `/` opens the filter that typed chars extend, a non-char
/// key commits the filter, and an unbound key closes the panel.
#[test]
fn help_keys_scroll_filter_and_close() {
    let (_rx, mut conn, mut session) = two_pane_session("helpkeys", FakeScript::default());
    session.enter_help();
    session.route_key(&mut conn, &TermKeyEvent::char_('k', 0));
    assert_eq!(session.help().scroll, 0, "clamped at the top");
    session.route_key(&mut conn, &TermKeyEvent::char_('j', 0));
    session.route_key(&mut conn, &TermKeyEvent::functional(TermKey::Down, 0));
    assert_eq!(session.help().scroll, 2);
    session.route_key(&mut conn, &TermKeyEvent::functional(TermKey::Up, 0));
    session.route_key(&mut conn, &TermKeyEvent::functional(TermKey::PageDown, 0));
    assert_eq!(session.help().scroll, 11);
    session.route_key(&mut conn, &TermKeyEvent::functional(TermKey::PageUp, 0));
    assert_eq!(session.help().scroll, 1);
    session.route_key(&mut conn, &TermKeyEvent::char_('/', 0));
    assert!(session.help().filtering);
    for c in "zoom".chars() {
        session.route_key(&mut conn, &TermKeyEvent::char_(c, 0));
    }
    assert_eq!(session.help().filter, "zoom");
    assert!(overlay_text(&session).join("\n").contains("zoom"));
    session.route_key(&mut conn, &TermKeyEvent::functional(TermKey::Down, 0));
    assert!(
        !session.help().filtering,
        "a non-char key commits the filter"
    );
    assert_eq!(session.help().filter, "zoom", "the filter is kept");
    assert!(session.is_help());
    for key in [TermKey::Tab, TermKey::End, TermKey::Left, TermKey::Insert] {
        session.route_key(&mut conn, &TermKeyEvent::functional(key, 0));
        assert!(session.is_help(), "{key:?} is ignored");
    }
    session.route_key(&mut conn, &TermKeyEvent::char_('x', 0));
    assert!(session.is_help(), "an unbound character is ignored");
    session.route_key(&mut conn, &TermKeyEvent::char_('q', 0));
    assert!(!session.is_help(), "q closes");
    assert_eq!(session.renderer.overlay, None);

    session.enter_help();
    session.route_key(&mut conn, &TermKeyEvent::char_('/', 0));
    session.route_key(&mut conn, &TermKeyEvent::functional(TermKey::Escape, 0));
    assert!(!session.is_help(), "Escape in the filter closes the panel");
    session.enter_help();
    session.help_byte(b'/');
    session.help_byte(b'a');
    session.help_byte(0x7f);
    assert_eq!(session.help().filter, "", "Backspace pops the filter");
    session.help_byte(b'\r');
    assert!(!session.help().filtering && session.is_help());
}

/// The picker's key and byte paths from the live-filter open: typing
/// filters immediately (no `/` first), arrows move the selection
/// without leaving the filter, Enter activates straight from the
/// filter, Backspace pops, Escape closes, and an unbound key commits
/// the box (then j moves, `q` closes).
#[test]
fn picker_opens_in_search_mode_filters_arrows_and_enter() {
    let replies = std::collections::HashMap::from([
        ("list-sessions".to_string(), "$0: work\n$1: lab".to_string()),
        ("list-windows -t $0".to_string(), "@0 * main".to_string()),
        ("list-windows -t $1".to_string(), "@2 * logs".to_string()),
    ]);
    let (rx, mut conn, mut session) = two_pane_session(
        "pickkeys",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    chord(&mut session, &mut conn, b'w');
    assert!(session.is_picker());
    assert!(
        session.picker().filtering,
        "the filter is live from the open"
    );
    let count = session.picker().refs.len();
    assert_eq!(
        count, 2,
        "two sessions with one window each, no session rows"
    );
    assert_eq!(session.picker().selected, 0, "opens on the shown window");

    // Arrows move the selection without leaving the filter.
    session.route_key(&mut conn, &TermKeyEvent::functional(TermKey::Up, 0));
    assert_eq!(
        session.picker().selected,
        count - 1,
        "Up wraps to the bottom"
    );
    assert!(session.picker().filtering, "arrows keep the filter up");
    session.route_key(&mut conn, &TermKeyEvent::functional(TermKey::Down, 0));
    assert_eq!(session.picker().selected, 0);

    // Typing filters immediately, no `/` first.
    for c in "logs".chars() {
        session.route_key(&mut conn, &TermKeyEvent::char_(c, 0));
    }
    assert_eq!(session.picker().filter, "logs");
    assert!(session.picker().filtering);
    assert_eq!(
        session.picker().refs.len(),
        1,
        "only the lab session's logs window remains"
    );
    let text = overlay_text(&session).join("\n");
    assert!(text.contains("logs") && !text.contains("main"), "{text}");

    // Enter activates the selected row straight from the live filter —
    // the clamped selection sits on the logs window row (@2), the
    // landing target.
    drained(&rx);
    session.picker_byte(&mut conn, b'\r');
    settle(&mut session, &mut conn);
    assert!(!session.is_picker(), "Enter from the live filter activates");
    assert_eq!(drained(&rx)[0], "switch-client -t @2");

    // Reopen: Backspace pops the live filter; Escape closes from it.
    chord(&mut session, &mut conn, b'w');
    for c in "logs".chars() {
        session.picker_byte(&mut conn, c as u8);
    }
    session.picker_byte(&mut conn, 0x7f);
    assert_eq!(session.picker().filter, "log");
    assert!(!session.picker_byte(&mut conn, 0x1b), "Escape closes");
    assert!(!session.is_picker());

    // An unbound key commits the box; j moves the committed list and
    // `q` closes it, `/` re-opening the box.
    chord(&mut session, &mut conn, b'w');
    session.route_key(&mut conn, &TermKeyEvent::functional(TermKey::Tab, 0));
    assert!(
        !session.picker().filtering,
        "a non-char key commits the box"
    );
    assert!(session.is_picker());
    let count = session.picker().refs.len();
    let before = session.picker().selected;
    session.picker_byte(&mut conn, b'j');
    assert_eq!(
        session.picker().selected,
        (before + 1) % count,
        "j moved the committed list by one"
    );
    session.picker_byte(&mut conn, b'q');
    assert!(!session.is_picker(), "q closes the committed box");
}

/// Coordinates SGR never sends (column or row 0) are dropped
/// outright, and a press in the content area focuses the pane under
/// the pointer with select-pane (no forwarding: the pane does not
/// track the mouse).
#[test]
fn mouse_press_focuses_and_zero_coordinates_drop() {
    let (rx, mut conn, mut session) = two_pane_session("m-press", FakeScript::default());
    session.route_mouse(&mut conn, sgr(0, 0, 5, false));
    settle(&mut session, &mut conn);
    session.route_mouse(&mut conn, sgr(0, 60, 0, false));
    settle(&mut session, &mut conn);
    assert!(drained(&rx).is_empty(), "zero coordinates are dropped");
    // Host col 61 (x 60), host row 6 (content row 4): pane 2.
    session.route_mouse(&mut conn, sgr(0, 61, 6, false));
    settle(&mut session, &mut conn);
    assert_eq!(session.renderer.focused(), Some(2));
    assert_eq!(drained(&rx), vec!["select-pane -t %2".to_string()]);
    // A release/motion over a pane that does not own the mouse does
    // nothing; neither does a press past the layout's last row.
    session.route_mouse(&mut conn, sgr(0, 61, 6, true));
    settle(&mut session, &mut conn);
    session.route_mouse(&mut conn, sgr(32, 10, 6, false));
    settle(&mut session, &mut conn);
    // (The 24-row daemon layout overhangs the 23-row renderer, so
    // the first row past it is host row 26.)
    session.route_mouse(&mut conn, sgr(0, 10, 26, false));
    settle(&mut session, &mut conn);
    assert!(drained(&rx).is_empty());
    assert_eq!(session.renderer.focused(), Some(2));
}

/// A drop-target report (DECSET 2032) focuses the pane under its cell,
/// and the typed path the host sends right after it forwards to the NEW
/// focus in the same stdin burst — the file drop lands in the
/// dropped-on mux pane, not the previously active one (card 01a25159).
#[test]
fn drop_report_focuses_and_the_path_lands_in_that_pane() {
    let (rx, mut conn, mut session) = two_pane_session("drop-target", FakeScript::default());
    // Host col 61 row 6 is pane 2's content (the press test's cell).
    assert!(
        !session.route_stdin_bytes(&mut conn, b"\x1b[?2032;61;6nls\r"),
        "the burst does not detach"
    );
    settle(&mut session, &mut conn);
    assert_eq!(
        session.renderer.focused(),
        Some(2),
        "the drop focuses pane 2"
    );
    assert_eq!(
        drained(&rx),
        vec![
            "select-pane -t %2".to_string(),
            "send-keys -t %2 -H 6c 73 0d".to_string(),
        ],
        "focus first, then the path into the new focus"
    );
    // A re-drop on the already-focused pane moves nothing.
    session.route_stdin_bytes(&mut conn, b"\x1b[?2032;61;6n");
    settle(&mut session, &mut conn);
    assert!(drained(&rx).is_empty(), "no re-select on the focused pane");
}

/// A drop report on a pane that owns the mouse focuses it but forwards
/// no mouse event: unlike a synthetic click (the rejected design), the
/// pane's emulator sees no `ESC[<…` report — only the typed path that
/// follows as keystrokes.
#[test]
fn drop_report_on_a_mouse_owning_pane_forwards_no_mouse_event() {
    let (rx, mut conn, mut session) = two_pane_session("drop-target-mouse", FakeScript::default());
    session.renderer.feed_output(2, b"\x1b[?1000h\x1b[?1006h");
    session.route_stdin_bytes(&mut conn, b"\x1b[?2032;61;6n");
    settle(&mut session, &mut conn);
    assert_eq!(session.renderer.focused(), Some(2));
    assert_eq!(
        drained(&rx),
        vec!["select-pane -t %2".to_string()],
        "focus only — no mouse report reaches the pane"
    );
}

/// A drop report on the tab/session strips, past the layout, or while
/// an overlay owns the pointer changes nothing: no select-pane, no
/// forwarding, focus stays where it was.
#[test]
fn drop_report_outside_the_pane_area_changes_nothing() {
    let (rx, mut conn, mut session) = two_pane_session("drop-target-chrome", FakeScript::default());
    let before = session.renderer.focused();
    // Host rows 1 and 2 are the session and tab strips; host row 26 is
    // past the renderer's last row.
    for (col, row) in [(10u16, 1u16), (10, 2), (10, 26)] {
        let burst = format!("\x1b[?2032;{col};{row}n");
        session.route_stdin_bytes(&mut conn, burst.as_bytes());
        settle(&mut session, &mut conn);
        assert!(
            drained(&rx).is_empty(),
            "cell ({col}, {row}) must change nothing"
        );
    }
    // An overlay owns the pointer: a drop on a pane cell under the
    // commands menu changes nothing.
    session.open_menu(crate::mux::attach::render::MenuTarget::Commands);
    session.route_stdin_bytes(&mut conn, b"\x1b[?2032;61;6n");
    settle(&mut session, &mut conn);
    assert!(drained(&rx).is_empty(), "the menu eats the drop");
    assert_eq!(session.renderer.focused(), before, "focus stays");
}

/// A pane that tracks the mouse gets its events re-encoded as
/// pane-relative SGR over `send-keys -H`: the press (after the focus
/// select), the release, and the wheel — which then does NOT scroll
/// the client's scrollback.
#[test]
fn mouse_owning_pane_receives_rebased_sgr_reports() {
    let (rx, mut conn, mut session) = two_pane_session("m-fwd", FakeScript::default());
    session.renderer.feed_output(2, b"\x1b[?1000h\x1b[?1006h");
    // Host (61, 6) 1-based → x 60, content row 4 → pane 2 origin
    // x 40: pane-relative (20, 4) → SGR `ESC[<0;21;5M`.
    session.route_mouse(&mut conn, sgr(0, 61, 6, false));
    settle(&mut session, &mut conn);
    let hex = |s: &str| {
        s.bytes()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    assert_eq!(
        drained(&rx),
        vec![
            "select-pane -t %2".to_string(),
            format!("send-keys -t %2 -H {}", hex("\x1b[<0;21;5M"))
        ]
    );
    session.route_mouse(&mut conn, sgr(0, 61, 6, true));
    settle(&mut session, &mut conn);
    assert_eq!(
        drained(&rx),
        vec![format!("send-keys -t %2 -H {}", hex("\x1b[<0;21;5m"))]
    );
    for i in 0..30 {
        session
            .renderer
            .feed_output(2, format!("h{i}\r\n").as_bytes());
    }
    session.route_mouse(&mut conn, sgr(64, 61, 6, false));
    settle(&mut session, &mut conn);
    assert_eq!(
        drained(&rx),
        vec![format!("send-keys -t %2 -H {}", hex("\x1b[<64;21;5M"))]
    );
    assert_eq!(
        session.renderer.scroll_offset_of(2),
        0,
        "the owning pane's wheel is the app's, not the scrollback's"
    );
}

/// The host captures in any-event mode, so every hover arrives as a
/// report — but a pane that negotiated only mode 1000 (htop's
/// press/release tracking) never asked for motion, and a forwarded
/// hover (cb 35) reads as button-3 activity to an ncurses app: the
/// manual-pass "menus on mouse-over" defect. Motion — hover AND drag
/// — is consumed over a Normal-mode pane; press/release still land.
#[test]
fn motion_is_not_forwarded_to_a_normal_mode_pane() {
    let (rx, mut conn, mut session) = two_pane_session("m-hover", FakeScript::default());
    session.renderer.feed_output(2, b"\x1b[?1000h\x1b[?1006h");
    // Hover motion (cb 35) over pane 2: consumed, nothing sent.
    session.route_mouse(&mut conn, sgr(35, 61, 6, false));
    settle(&mut session, &mut conn);
    assert!(
        drained(&rx).is_empty(),
        "hover forwarded to a mode-1000 pane"
    );
    // Drag motion (cb 32) is also not part of mode 1000.
    session.route_mouse(&mut conn, sgr(32, 61, 6, false));
    settle(&mut session, &mut conn);
    assert!(
        drained(&rx).is_empty(),
        "drag motion forwarded to a mode-1000 pane"
    );
    // A press still focuses and forwards.
    session.route_mouse(&mut conn, sgr(0, 61, 6, false));
    settle(&mut session, &mut conn);
    assert_eq!(drained(&rx).len(), 2, "select-pane + send-keys");
    // A release still forwards (mode 1000 reports press and release).
    session.route_mouse(&mut conn, sgr(0, 61, 6, true));
    settle(&mut session, &mut conn);
    assert_eq!(drained(&rx).len(), 1);
}

/// Motion forwarding follows the pane's negotiated mode: a 1002 pane
/// receives drags (motion with a button held) but not hovers; a 1003
/// pane asked for every motion and gets them.
#[test]
fn motion_forwarding_follows_the_panes_mouse_mode() {
    let (rx, mut conn, mut session) = two_pane_session("m-motion", FakeScript::default());
    session.renderer.feed_output(2, b"\x1b[?1002h\x1b[?1006h");
    // Drag motion forwards to the button-event pane.
    session.route_mouse(&mut conn, sgr(32, 61, 6, false));
    settle(&mut session, &mut conn);
    assert_eq!(drained(&rx).len(), 1, "drag forwards in mode 1002");
    // Hover motion does not.
    session.route_mouse(&mut conn, sgr(35, 61, 6, false));
    settle(&mut session, &mut conn);
    assert!(
        drained(&rx).is_empty(),
        "hover forwarded to a mode-1002 pane"
    );
    // The same hover forwards once the pane upgrades to 1003.
    session.renderer.feed_output(2, b"\x1b[?1003h");
    session.route_mouse(&mut conn, sgr(35, 61, 6, false));
    settle(&mut session, &mut conn);
    assert_eq!(drained(&rx).len(), 1, "hover forwards in mode 1003");
}

/// A click on the already-focused pane must not re-select it: every
/// press used to send `select-pane`, the daemon broadcasts
/// `%layout-change` for it, and the client re-seeds the whole window —
/// the flash-and-redraw htop showed as the menu opening twice (the
/// manual-pass report). The wire for a re-click carries ONLY the
/// forwarded press; focus follows press on change alone.
#[test]
fn reclicking_the_focused_pane_does_not_reselect_it() {
    let (rx, mut conn, mut session) = two_pane_session("m-recl", FakeScript::default());
    session.renderer.feed_output(2, b"\x1b[?1000h\x1b[?1006h");
    let hex = |s: &str| {
        s.bytes()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let press = format!("send-keys -t %2 -H {}", hex("\x1b[<0;21;5M"));
    // First click: focus switches, one select-pane + one press.
    session.route_mouse(&mut conn, sgr(0, 61, 6, false));
    settle(&mut session, &mut conn);
    assert_eq!(
        drained(&rx),
        vec!["select-pane -t %2".to_string(), press.clone()]
    );
    // Second click on the same pane: the press alone, no reselect.
    session.route_mouse(&mut conn, sgr(0, 61, 6, false));
    settle(&mut session, &mut conn);
    assert_eq!(drained(&rx), vec![press]);
}

/// The side panel's pointer: a left press on a workspace row lands
/// on it, a RIGHT press opens that workspace's menu, the `new` chip
/// opens the new-workspace prompt, and a release in the panel does
/// nothing. A click on the TOP row inside the panel's width is the
/// tab strip's, not the panel's.
#[test]
fn sidebar_pointer_lands_opens_menus_and_prompts() {
    let (rx, mut conn, mut session) = two_pane_session("m-side", FakeScript::default());
    show_sidebar(&mut session);
    session
        .renderer
        .set_sidebar_sections(Some(vec![super::super::super::SidebarSection {
            title: "workspaces",
            rows: vec![
                srow(SidebarRowId::Workspace("+0".into()), "alpha", true),
                srow(SidebarRowId::Workspace("+1".into()), "beta", false),
            ],
        }]));
    // Host row 2 (1-based 3) is the second workspace row (the panel
    // opens with its rows — the title lives on the tab strip).
    session.route_mouse(&mut conn, sgr(2, 3, 3, false));
    settle(&mut session, &mut conn);
    assert_eq!(
        session.menu().map(|m| m.target.clone()),
        Some(MenuTarget::Workspace("+1".to_string()))
    );
    assert!(drained(&rx).is_empty(), "opening the menu sends nothing");
    session.leave_menu();
    session.route_mouse(&mut conn, sgr(0, 3, 3, true));
    settle(&mut session, &mut conn);
    assert!(drained(&rx).is_empty(), "a release does nothing");
    session.route_mouse(&mut conn, sgr(0, 3, 3, false));
    settle(&mut session, &mut conn);
    assert_eq!(
        drained(&rx)[..2].to_vec(),
        vec!["select-workspace -t +1", "list-sessions -t +1"],
        "a left press lands on the workspace"
    );
    // The ` new ` chip: the workspace area's last row (12 of the
    // 23-row frame: composed row 11 = host row 12, SGR 13); col 2.
    session.route_mouse(&mut conn, sgr(0, 3, 13, false));
    settle(&mut session, &mut conn);
    assert!(session.is_prompt());
    assert_eq!(session.prompt().target, PromptTarget::NewWorkspace);
}

/// The tab strip's right press opens that tab's context menu; a
/// right press on a gap opens nothing; wheel and release on the strip
/// do nothing; the `+` button opens the new-tab prompt.
#[test]
fn tab_strip_right_press_opens_the_tab_menu() {
    let mut replies = std::collections::HashMap::new();
    replies.insert("list-sessions".to_string(), "$0: work".to_string());
    replies.insert(
        "list-windows -t $0".to_string(),
        "@0 * main\n@1 - vim".to_string(),
    );
    let (rx, mut conn, mut session) = two_pane_session(
        "m-tabmenu",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    session.status.refresh(&mut conn, "@0", 1).expect("refresh");
    session.draw_tab_strip();
    drained(&rx);
    session.route_mouse(&mut conn, sgr(2, 9, 1, false));
    assert!(session.menu().is_none(), "the gap column opens nothing");
    session.route_mouse(&mut conn, sgr(2, 13, 1, false));
    assert_eq!(
        session.menu().map(|m| m.target.clone()),
        Some(MenuTarget::Tab("@1".to_string()))
    );
    assert_eq!(overlay_text(&session)[0], " vim ", "the menu names the tab");
    session.leave_menu();
    session.route_mouse(&mut conn, sgr(64, 13, 1, false));
    session.route_mouse(&mut conn, sgr(0, 13, 1, true));
    assert_eq!(session.window, "@0", "wheel/release never switch");
    // Clicking the shown tab is a no-op.
    session.route_mouse(&mut conn, sgr(0, 3, 1, false));
    assert!(drained(&rx).is_empty());
    let plus = (0..80u16)
        .find(|x| session.chrome.tab_strip.plus_hit(*x))
        .expect("the strip paints a + button");
    session.route_mouse(&mut conn, sgr(0, plus + 1, 1, false));
    assert!(session.is_prompt());
    assert_eq!(session.prompt().target, PromptTarget::NewWindow);
}

/// A tab-width change repaints the strip in the same apply: the new
/// bounds paint at once instead of waiting for the next periodic
/// status repaint (the settings-dialog ~5s delay report).
#[test]
fn tab_width_change_repaints_the_strip_immediately() {
    let mut replies = std::collections::HashMap::new();
    replies.insert("list-sessions".to_string(), "$0: work".to_string());
    replies.insert(
        "list-windows -t $0".to_string(),
        "@0 * main\n@1 - vim".to_string(),
    );
    let (rx, mut conn, mut session) = two_pane_session(
        "m-tabwidth",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    session.status.refresh(&mut conn, "@0", 1).expect("refresh");
    session.draw_tab_strip();
    drained(&rx);

    let file: crate::mux::config::ConfigFile =
        toml::from_str("[client]\ntab-width-min = 20\ntab-width-max = 30\n").expect("parses");
    let chords = crate::mux::config::reload_client_chords(
        &file,
        &crate::mux::config::Chords::with_defaults(),
    )
    .expect("resolves");
    session.apply_chords(&chords, &file);
    assert_eq!(
        session.chrome.tab_strip.bounds,
        crate::mux::attach::tabs::TabBounds { min: 20, max: 30 }
    );
    // The apply repainted under the new bounds: the second tab's block
    // starts after the floored 20-col first tab and its gap.
    let diff: Vec<u16> = session
        .chrome
        .tab_strip
        .diff()
        .iter()
        .map(|(x, _, _)| *x)
        .collect();
    assert!(!diff.is_empty(), "the apply repainted the strip");
    assert_eq!(
        session.chrome.tab_strip.hit_test(21),
        Some(1),
        "both tabs sit at the 20-col floor"
    );
}

/// The pickers are modal for the pointer: wheels move the selection,
/// a click on a content row activates it, the footer and drags do
/// nothing, and while filtering a click on the filter line re-opens
/// the filter box.
#[test]
fn picker_pointer_wheels_move_and_a_click_activates() {
    let mut replies = std::collections::HashMap::new();
    replies.insert(
        "list-workspaces".to_string(),
        "+0: alpha active\n+1: beta\n+2: gamma".to_string(),
    );
    let (rx, mut conn, mut session) = two_pane_session(
        "m-picker",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    chord(&mut session, &mut conn, b'g');
    drained(&rx);
    session.route_mouse(&mut conn, sgr(65, 40, 10, false));
    settle(&mut session, &mut conn);
    assert_eq!(session.picker().selected, 1, "wheel down moves down");
    session.route_mouse(&mut conn, sgr(64, 40, 10, false));
    settle(&mut session, &mut conn);
    assert_eq!(session.picker().selected, 0, "wheel up moves up");
    session.route_mouse(&mut conn, sgr(32, 40, 10, false));
    settle(&mut session, &mut conn);
    session.route_mouse(&mut conn, sgr(0, 40, 10, true));
    settle(&mut session, &mut conn);
    assert!(session.is_picker(), "drags and releases do nothing");

    let (x0, y0, _, _) = session.renderer.overlay_geometry().expect("picker up");
    // The footer (the panel's last row; panel row r sits at SGR row
    // y0 + 3 + r): consumed.
    let footer = session.picker().panel_len - 1;
    session.route_mouse(
        &mut conn,
        sgr(0, (x0 + 4) as u16, (y0 + 3 + footer) as u16, false),
    );
    settle(&mut session, &mut conn);
    assert!(session.is_picker(), "the footer does nothing");
    assert!(drained(&rx).is_empty());

    // The picker opens with the live filter up: panel row 0 is the
    // filter line, and a click on a content row activates straight
    // from the filter.
    let (x0, y0, _, _) = session.renderer.overlay_geometry().expect("picker up");
    session.route_mouse(&mut conn, sgr(0, (x0 + 4) as u16, (y0 + 3) as u16, false));
    settle(&mut session, &mut conn);
    assert!(
        session.picker().filtering,
        "the filter line keeps the box up"
    );
    assert!(drained(&rx).is_empty());
    // Content row 2 (gamma) sits at panel row 3.
    session.route_mouse(&mut conn, sgr(0, (x0 + 4) as u16, (y0 + 6) as u16, false));
    settle(&mut session, &mut conn);
    assert!(!session.is_picker(), "a content click activates");
    assert_eq!(drained(&rx)[0], "select-workspace -t +2");
}

/// With a context menu up, motion and releases are swallowed (wheels
/// move the selection — the wheel test below); a press outside the
/// panel closes the menu without reaching the pane under it
/// (click-away, like the settings dialog).
#[test]
fn open_menu_swallows_non_press_pointer_events() {
    let (rx, mut conn, mut session) = two_pane_session("m-menu", FakeScript::default());
    session.open_menu(MenuTarget::Commands);
    for event in [sgr(32, 40, 12, false), sgr(0, 40, 12, true)] {
        session.route_mouse(&mut conn, event);
    }
    assert!(session.menu().is_some(), "still up");
    session.route_mouse(&mut conn, sgr(0, 1, 2, false));
    assert!(session.menu().is_none(), "a press outside closes it");
    assert!(!session.detach_requested && !session.is_help());
    assert!(drained(&rx).is_empty());
    assert_eq!(session.renderer.focused(), Some(1), "no click-through");
}

/// A wheel while a context menu is up moves the selection the way the
/// arrow keys do — the same cursor, wrapping at the ends — and the
/// menu stays up.
#[test]
fn menu_pointer_wheel_moves_the_selection() {
    let (rx, mut conn, mut session) = two_pane_session("m-menuwheel", FakeScript::default());
    session.open_menu(MenuTarget::Commands);
    let rows: Vec<usize> = session
        .menu()
        .unwrap()
        .actions
        .iter()
        .enumerate()
        .filter_map(|(row, action)| action.is_some().then_some(row))
        .collect();
    let start = session.menu().unwrap().selected;
    assert_eq!(start, rows[0], "the menu opens on the first action row");
    session.route_mouse(&mut conn, sgr(65, 40, 12, false));
    assert_eq!(
        session.menu().unwrap().selected,
        rows[1],
        "wheel down moves down"
    );
    session.route_mouse(&mut conn, sgr(64, 40, 12, false));
    assert_eq!(
        session.menu().unwrap().selected,
        rows[0],
        "wheel up moves back up"
    );
    session.route_mouse(&mut conn, sgr(64, 40, 12, false));
    assert_eq!(
        session.menu().unwrap().selected,
        rows[rows.len() - 1],
        "wheel up wraps to the last action row"
    );
    assert!(session.menu().is_some(), "the menu stays up");
    assert!(drained(&rx).is_empty());
}

/// With no modal up, a wheel over a pane still scrolls the pane's
/// client-side scrollback — the modal wheel arms must not steal it.
#[test]
fn pane_scrollback_still_takes_the_wheel_with_no_modal() {
    let (rx, mut conn, mut session) = two_pane_session("m-panewheel", FakeScript::default());
    for i in 0..30 {
        session
            .renderer
            .feed_output(2, format!("hist-{i:02}\r\n").as_bytes());
    }
    // A wheel up over the right pane (%2): the client view scrolls.
    session.route_mouse(&mut conn, sgr(64, 60, 12, false));
    assert_eq!(session.renderer.scroll_offset_of(2), 3, "the pane scrolled");
    session.route_mouse(&mut conn, sgr(65, 60, 12, false));
    assert_eq!(
        session.renderer.scroll_offset_of(2),
        0,
        "wheel down returns to live"
    );
    assert!(drained(&rx).is_empty());
}

/// The menus' selection highlight: a no-button motion over an action
/// row reverses that row's label span on the next frame (the settings
/// dialog's selection mechanism) — the same selection index the arrow
/// keys move — and the footer never highlights.
#[test]
fn menu_hover_highlights_the_row_under_the_pointer() {
    use ratatui::style::Modifier as RtModifier;
    let (rx, mut conn, mut session) = two_pane_session("m-hover", FakeScript::default());
    session.open_menu(MenuTarget::Commands);
    let (x0, y0, _inner, _height) = session.renderer.overlay_geometry().expect("menu up");
    // Panel row 1 (" keybinds ") paints at host row y0+3; SGR rows are
    // 1-based.
    session.route_mouse(&mut conn, sgr(35, (x0 + 4) as u16, (y0 + 4) as u16, false));
    assert_eq!(session.menu().unwrap().selected, 1, "the row is selected");
    let mut sink = RecordingSink::default();
    session.frame(&mut sink);
    let reversed = sink
        .cells
        .iter()
        .filter(|row| row.1 as usize == y0 + 3)
        .filter(|(_, _, cell)| cell.modifier.contains(RtModifier::REVERSED))
        .count();
    assert!(
        reversed > 0,
        "the selected row paints reversed: {:?}",
        sink.cells
    );
    // The footer row (the last one) never highlights, nor the header.
    let footer_off = sink
        .cells
        .iter()
        .filter(|row| row.1 as usize != y0 + 3)
        .all(|(_, _, cell)| !cell.modifier.contains(RtModifier::REVERSED));
    assert!(footer_off, "no other row carries the highlight");
    // A motion off the panel leaves the selection where it was (the
    // keyboard cursor never empties), so the highlight persists.
    session.route_mouse(&mut conn, sgr(35, 2, 2, false));
    assert_eq!(
        session.menu().unwrap().selected,
        1,
        "off the panel the selection stays"
    );
    assert_eq!(
        session.renderer.overlay_highlights,
        vec![(
            1,
            0,
            crate::mux::attach::text_input::display_width(" keybinds ")
        )],
        "the highlight persists"
    );
    assert!(drained(&rx).is_empty(), "hover sends nothing");
}

/// The help panel owns the pointer: the wheel scrolls the panel (up
/// clamped at 0) and a press neither focuses nor closes.
#[test]
fn help_panel_pointer_scrolls_and_swallows_presses() {
    let (rx, mut conn, mut session) = two_pane_session("m-help", FakeScript::default());
    session.enter_help();
    session.route_mouse(&mut conn, sgr(65, 61, 6, false));
    assert_eq!(session.help().scroll, 3);
    session.route_mouse(&mut conn, sgr(64, 61, 6, false));
    session.route_mouse(&mut conn, sgr(64, 61, 6, false));
    assert_eq!(session.help().scroll, 0);
    session.route_mouse(&mut conn, sgr(0, 61, 6, false));
    assert!(session.is_help());
    assert_eq!(session.renderer.focused(), Some(1));
    assert!(drained(&rx).is_empty());
}

/// While a divider drag is held the wheel waits, and a drag that
/// wanders onto the tab-strip row still ends on release.
#[test]
fn drag_owns_the_pointer_until_release_even_on_the_strip_row() {
    let (rx, mut conn, mut session) = two_pane_session("m-selcp", FakeScript::default());
    session.route_mouse(&mut conn, sgr(0, 40, 6, false));
    settle(&mut session, &mut conn);
    assert!(matches!(session.drag, Some(DragState::Pending { .. })));
    session.route_mouse(&mut conn, sgr(64, 10, 6, false));
    settle(&mut session, &mut conn);
    assert!(session.drag.is_some(), "the wheel waits for the drag");
    session.route_mouse(&mut conn, sgr(0, 42, 1, true));
    settle(&mut session, &mut conn);
    assert!(session.drag.is_none(), "release on the strip row ends it");
    // A motionless drag is a click: no resize, the release point's
    // pane (content row 0 under the strip row) takes focus.
    assert_eq!(drained(&rx), vec!["select-pane -t %2".to_string()]);
}

// ---- ARC-001: the pure hit-testers behind route_mouse / route_plain.
// Each Hit and PrefixChord variant pinned against the state that
// produces it; the router suites above pin the effects.

/// The zero coordinates, the menu modal, and the sidebar strip.
#[test]
fn mouse_hit_maps_zero_coordinates_menu_and_sidebar() {
    let mut session = WindowSession::new(80, 25);
    session
        .renderer
        .apply_layout(parse_layout(TWO_PANE_LAYOUT).expect("parses"));
    assert_eq!(session.mouse_hit(&sgr(0, 0, 5, false)), Hit::Consumed);
    assert_eq!(session.mouse_hit(&sgr(0, 5, 0, false)), Hit::Consumed);

    session.open_menu(MenuTarget::Commands);
    let (x0, y0, _, _) = session.renderer.overlay_geometry().expect("menu up");
    // Panel row r sits at SGR row y0 + 3 + r, SGR col x0 + 2 is inside.
    let (col, row) = ((x0 + 2) as u16, (y0 + 3 + 1) as u16);
    assert_eq!(session.mouse_hit(&sgr(0, col, row, false)), Hit::MenuRow(1));
    assert_eq!(
        session.mouse_hit(&sgr(0, col, row, true)),
        Hit::Consumed,
        "a release on a menu row is consumed"
    );
    assert_eq!(
        session.mouse_hit(&sgr(0, 1, 2, false)),
        Hit::MenuClose,
        "a press off the panel closes the menu"
    );
    session.leave_menu();

    show_sidebar(&mut session);
    session
        .renderer
        .set_sidebar_sections(Some(vec![super::super::super::SidebarSection {
            title: "workspaces",
            rows: vec![srow(SidebarRowId::Workspace("+1".into()), "beta", false)],
        }]));
    // Host row 1 (SGR row 2) is the first workspace row — the panel
    // opens with its rows (the title lives on the tab strip).
    assert_eq!(
        session.mouse_hit(&sgr(0, 3, 2, false)),
        Hit::SidebarWorkspace {
            id: "+1".to_string(),
            menu: false
        }
    );
    assert_eq!(
        session.mouse_hit(&sgr(2, 3, 2, false)),
        Hit::SidebarWorkspace {
            id: "+1".to_string(),
            menu: true
        },
        "a right press opens the workspace menu"
    );
    assert_eq!(
        session.mouse_hit(&sgr(0, 3, 2, true)),
        Hit::Consumed,
        "a release in the strip is consumed"
    );
    // Host row 2 (SGR row 3), past the single row: empty filler.
    assert_eq!(session.mouse_hit(&sgr(0, 3, 3, false)), Hit::Consumed);
    // The footer chips on the workspace area's last row (SGR row 13).
    assert_eq!(
        session.mouse_hit(&sgr(0, 3, 13, false)),
        Hit::SidebarNewWorkspace
    );
    assert_eq!(session.mouse_hit(&sgr(0, 17, 13, false)), Hit::SidebarMenu);
    // The chevron: the panel's last row beside the divider (composed
    // 22, host row 23, SGR 24; col 18 = SGR 19).
    assert_eq!(
        session.mouse_hit(&sgr(0, 19, 24, false)),
        Hit::SidebarCollapse
    );
}

/// The side panel's resize affordances: a press on the strip's right
/// edge starts a WIDTH drag (the motion re-reports the reduced grid,
/// throttled, the release landing the final width), a press on the rule
/// row starts a SPLIT drag (the rule follows the pointer locally), and
/// a motion with no drag in flight is consumed by the strip.
#[test]
fn sidebar_edges_resize_the_panel_and_the_areas() {
    let (rx, mut conn, mut session) = two_pane_session("m-sbresize", FakeScript::default());
    show_sidebar(&mut session);
    session.renderer.set_sidebar_sections(Some(vec![
        super::super::super::SidebarSection {
            title: "workspaces",
            rows: vec![
                srow(SidebarRowId::Workspace("+0".into()), "alpha", true),
                srow(SidebarRowId::Workspace("+1".into()), "beta", false),
            ],
        },
        super::super::super::SidebarSection {
            title: "agents",
            rows: vec![srow(SidebarRowId::Pane(7), "kimi (blocked)", false)],
        },
    ]));
    // The width handle: the strip's right-edge column (SGR col 20 at
    // width 20; host x 19).
    assert_eq!(session.mouse_hit(&sgr(0, 20, 5, false)), Hit::SidebarResize);
    // The rule row: the default split puts it at composed row 12 of
    // the 23-row frame = host row 13 = SGR row 14.
    assert_eq!(
        session.mouse_hit(&sgr(0, 3, 14, false)),
        Hit::SidebarSplitDrag
    );
    // Rows still classify around the handles (beta at host row 2 =
    // SGR row 3).
    assert_eq!(
        session.mouse_hit(&sgr(0, 3, 3, false)),
        Hit::SidebarWorkspace {
            id: "+1".to_string(),
            menu: false
        }
    );

    // Split drag: press the rule, drag up four rows, release — the
    // rule lands four rows higher, held as the ratio (local, no daemon
    // round trip).
    session.route_mouse(&mut conn, sgr(0, 3, 14, false));
    session.route_mouse(&mut conn, sgr(32, 3, 10, false));
    session.route_mouse(&mut conn, sgr(0, 3, 10, true));
    settle(&mut session, &mut conn);
    assert_eq!(session.renderer.sidebar_rule_y(), Some(8));
    assert!((session.renderer.sidebar_split() - 8.0 / 23.0).abs() < 1e-6);
    assert!(drained(&rx).is_empty(), "the split drag sends nothing");
    // A drag past the top clamps: the workspace area keeps 3 rows.
    session.route_mouse(&mut conn, sgr(0, 3, 10, false));
    session.route_mouse(&mut conn, sgr(0, 3, 1, true));
    assert_eq!(session.renderer.sidebar_rule_y(), Some(3));

    // Width drag: press the edge, drag right 5, release — the panel
    // widens by 5 and the release lands the final width (the grid
    // re-report is parked for the pump).
    session.route_mouse(&mut conn, sgr(0, 20, 5, false));
    session.pending.grid_refit = false;
    session.route_mouse(&mut conn, sgr(32, 25, 5, false));
    session.route_mouse(&mut conn, sgr(0, 25, 5, true));
    settle(&mut session, &mut conn);
    assert_eq!(session.renderer.sidebar_width(), 25);
    assert!(
        session.pending.grid_refit,
        "the new width re-reports the grid"
    );
}

/// herdr's active entry: a subtle band lifted from the host background
/// (never REVERSED), the entry's first line in the full foreground and
/// bold, its later lines still dim, and the status glyph keeping its
/// state color on the band. A failed background probe falls back to
/// herdr's default band.
#[test]
fn sidebar_active_entry_paints_a_subtle_band() {
    use crate::mux::attach::panels::SidebarSection;
    use ratatui::style::{Color as RtColor, Modifier as RtModifier};
    let mut session = WindowSession::new(80, 25);
    show_sidebar(&mut session);
    session.renderer.set_background(Some(RtColor::Rgb(0, 0, 0)));
    let mut agent = srow(SidebarRowId::Pane(7), "\u{25CF} main", true);
    agent.status = crate::mux::attach::panels::AgentStatus::Working;
    agent.continuation = vec!["claude".to_string()];
    session.renderer.set_sidebar_sections(Some(vec![
        SidebarSection {
            title: "workspaces",
            rows: vec![
                srow(SidebarRowId::Workspace("+0".into()), "alpha", true),
                srow(SidebarRowId::Workspace("+1".into()), "beta", false),
            ],
        },
        SidebarSection {
            title: "agents",
            rows: vec![agent],
        },
    ]));
    session.renderer.paint_sidebar();
    let band = RtColor::Rgb(28, 28, 41);
    let buf = &session.renderer.frames.buffer;
    // The active workspace (composed row 0 — the panel opens with its
    // rows): band across the content width, bold, never reversed.
    for x in 0..19 {
        assert_eq!(buf[(x, 0)].bg, band, "col {x} of the active workspace");
        assert!(!buf[(x, 0)].modifier.contains(RtModifier::REVERSED));
    }
    assert!(buf[(3, 0)].modifier.contains(RtModifier::BOLD));
    assert!(!buf[(3, 0)].modifier.contains(RtModifier::DIM));
    // An inactive row: the host bg, dim.
    assert_eq!(buf[(3, 1)].bg, RtColor::Rgb(0, 0, 0));
    assert!(buf[(3, 1)].modifier.contains(RtModifier::DIM));
    // The active agent entry (rows 14 and 15 of the 23-row frame: the
    // rule at 12, the header at 13): the band on both lines, the glyph
    // yellow on it, the second line dim.
    assert_eq!(buf[(3, 14)].symbol(), "\u{25D0}");
    assert_eq!(buf[(3, 14)].fg, RtColor::Indexed(3), "working stays yellow");
    assert_eq!(buf[(3, 14)].bg, band);
    assert_eq!(buf[(3, 15)].bg, band);
    assert!(buf[(3, 15)].modifier.contains(RtModifier::DIM));
    // The band follows the probed background; no probe uses herdr's.
    assert_eq!(
        super::super::sidebar::active_row_bg(Some(RtColor::Rgb(250, 250, 250))),
        RtColor::Rgb(225, 228, 234)
    );
    assert_eq!(
        super::super::sidebar::active_row_bg(None),
        RtColor::Rgb(30, 30, 46)
    );
}

/// The chevron collapses the panel to herdr's 2-column status rail and
/// expands it back: the strip width follows (the grid re-reports), the
/// rail's entries stay clickable, its edge column is no resize handle,
/// and the drag/toggle state persists only when the session has a prefs
/// path (a real attach) — a unit-test session never writes.
#[test]
fn sidebar_chevron_collapses_to_the_rail_and_persists() {
    use crate::mux::attach::panels::{SidebarSection, SIDEBAR_RAIL_WIDTH};
    let (_rx, mut conn, mut session) = two_pane_session("m-sbrail", FakeScript::default());
    show_sidebar(&mut session);
    let sections = vec![
        SidebarSection {
            title: "workspaces",
            rows: vec![
                srow(SidebarRowId::Workspace("+0".into()), "alpha", true),
                srow(SidebarRowId::Workspace("+1".into()), "beta", false),
            ],
        },
        SidebarSection {
            title: "agents",
            rows: vec![srow(SidebarRowId::Pane(7), "kimi (blocked)", false)],
        },
    ];
    session
        .renderer
        .set_sidebar_sections(Some(sections.clone()));
    session.pending.grid_refit = false;
    // Collapse: the chevron at the panel's last row (SGR 19, 24).
    session.route_mouse(&mut conn, sgr(0, 19, 24, false));
    settle(&mut session, &mut conn);
    assert!(session.sidebar.is_collapsed());
    assert_eq!(session.renderer.sidebar_width(), SIDEBAR_RAIL_WIDTH);
    assert!(session.pending.grid_refit, "the narrower strip re-reports");
    session
        .renderer
        .set_sidebar_sections(Some(sections.clone()));
    // The rail: workspace 2 at composed row 1 (SGR row 3), the agent
    // below the rule, the expand chevron on the last row.
    assert_eq!(
        session.mouse_hit(&sgr(0, 1, 3, false)),
        Hit::SidebarWorkspace {
            id: "+1".to_string(),
            menu: false
        }
    );
    assert_eq!(
        session.mouse_hit(&sgr(0, 1, 14, false)),
        Hit::SidebarSplitDrag,
        "the rail's rule still drags the split"
    );
    assert_eq!(
        session.mouse_hit(&sgr(0, 2, 15, false)),
        Hit::SidebarPane { pane: 7 }
    );
    assert_eq!(
        session.mouse_hit(&sgr(0, 2, 10, false)),
        Hit::Consumed,
        "the rail's edge column is no width handle"
    );
    assert_eq!(
        session.mouse_hit(&sgr(0, 2, 24, false)),
        Hit::SidebarCollapse
    );
    // The rail paints its glyphs, no divider column.
    session.renderer.paint_sidebar();
    assert_eq!(session.renderer.frames.buffer[(0, 1)].symbol(), "2");
    assert_eq!(session.renderer.frames.buffer[(1, 0)].symbol(), "·");
    assert_eq!(session.renderer.frames.buffer[(1, 22)].symbol(), "»");
    // Expand: the configured width returns.
    session.pending.grid_refit = false;
    session.route_mouse(&mut conn, sgr(0, 2, 24, false));
    settle(&mut session, &mut conn);
    assert!(!session.sidebar.is_collapsed());
    assert_eq!(session.renderer.sidebar_width(), 20);
    assert!(session.pending.grid_refit);

    // Persistence: a prefs path makes the chevron and drag releases
    // write the state.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("client-state.json");
    session.sidebar.set_prefs_path(path.clone());
    session.renderer.set_sidebar_sections(Some(sections));
    session.route_mouse(&mut conn, sgr(0, 19, 24, false));
    settle(&mut session, &mut conn);
    let saved = crate::mux::attach::prefs::load(&path);
    assert_eq!(saved.sidebar_collapsed, Some(true));
    assert_eq!(saved.sidebar_width, Some(20));
    assert_eq!(saved.sidebar_split, Some(0.5));
}

/// An agent row click lands on the agent's pane: the hit resolves the
/// `pane:` id and the handler moves the daemon's shared focus.
#[test]
fn sidebar_agent_row_click_focuses_the_pane() {
    let mut session = WindowSession::new(80, 25);
    show_sidebar(&mut session);
    session
        .renderer
        .set_sidebar_sections(Some(vec![super::super::super::SidebarSection {
            title: "workspaces",
            rows: vec![srow(
                SidebarRowId::Pane(7),
                "main \u{b7} kimi (blocked)",
                false,
            )],
        }]));
    // The agent row opens the panel (no header above it): composed
    // row 0 = SGR row 2 (the same mapping the workspace rows follow).
    assert_eq!(
        session.mouse_hit(&sgr(0, 3, 2, false)),
        Hit::SidebarPane { pane: 7 },
        "a left press on the agent row resolves its pane"
    );
}

/// Drags in flight, the prompt, the picker, and the help panel.
#[test]
fn mouse_hit_maps_drags_and_the_pointer_modals() {
    let mut session = WindowSession::new(80, 25);
    session
        .renderer
        .apply_layout(parse_layout(TWO_PANE_LAYOUT).expect("parses"));
    let divider = session.renderer.divider_near(40, 4, 1).expect("divider");
    session.drag = Some(DragState::Pending {
        divider,
        x: 40,
        y: 4,
    });
    // Motion on the strip row saturates to content row 0.
    assert_eq!(
        session.mouse_hit(&sgr(32, 43, 1, false)),
        Hit::Drag {
            x: 42,
            y: 0,
            release: false
        }
    );
    assert_eq!(
        session.mouse_hit(&sgr(0, 43, 6, true)),
        Hit::Drag {
            x: 42,
            y: 4,
            release: true
        }
    );
    assert_eq!(
        session.mouse_hit(&sgr(64, 10, 6, false)),
        Hit::Consumed,
        "a wheel waits while the button is held"
    );
    session.drag = None;

    session.modals.current = Modal::Prompt(PromptState {
        text: String::new(),
        target: PromptTarget::Pane(1),
    });
    assert_eq!(session.mouse_hit(&sgr(0, 10, 6, false)), Hit::Consumed);
    session.modals.current = Modal::None;

    session.modals.current = Modal::Help(HelpState::default());
    assert_eq!(
        session.mouse_hit(&sgr(64, 10, 6, false)),
        Hit::HelpScroll(-3)
    );
    assert_eq!(
        session.mouse_hit(&sgr(65, 10, 6, false)),
        Hit::HelpScroll(3)
    );
    assert_eq!(session.mouse_hit(&sgr(0, 10, 6, false)), Hit::Consumed);
    session.modals.current = Modal::None;

    session.modals.current = Modal::Picker(PickerState::default());
    session.picker_mut().entries = vec![super::super::super::PickerEntry {
        session_id: "$0".to_string(),
        session_name: "work".to_string(),
        windows: vec![
            ("@0".to_string(), "main".to_string()),
            ("@1".to_string(), "vim".to_string()),
        ],
        active_window: Some("@0".to_string()),
        current: true,
    }];
    session.refresh_picker();
    assert_eq!(
        session.mouse_hit(&sgr(64, 10, 6, false)),
        Hit::PickerMove(-1)
    );
    assert_eq!(
        session.mouse_hit(&sgr(65, 10, 6, false)),
        Hit::PickerMove(1)
    );
    assert_eq!(session.mouse_hit(&sgr(32, 10, 6, false)), Hit::Consumed);
    let (x0, y0, _, _) = session.renderer.overlay_geometry().expect("picker up");
    let col = (x0 + 4) as u16;
    assert_eq!(
        session.mouse_hit(&sgr(0, col, (y0 + 3 + 1) as u16, false)),
        Hit::PickerRow(1)
    );
    let footer = session.picker().panel_len - 1;
    assert_eq!(
        session.mouse_hit(&sgr(0, col, (y0 + 3 + footer) as u16, false)),
        Hit::Consumed,
        "the footer does nothing"
    );
    session.picker_mut().filtering = true;
    session.refresh_picker();
    let (x0, y0, _, _) = session.renderer.overlay_geometry().expect("picker up");
    assert_eq!(
        session.mouse_hit(&sgr(0, (x0 + 4) as u16, (y0 + 3) as u16, false)),
        Hit::PickerFilter
    );
    assert_eq!(
        session.mouse_hit(&sgr(0, (x0 + 4) as u16, (y0 + 3 + 1) as u16, false)),
        Hit::PickerRow(0),
        "content starts under the filter line"
    );
}

/// The tab strip row and the pane area.
#[test]
fn mouse_hit_maps_the_tab_strip_and_the_pane_area() {
    let mut replies = std::collections::HashMap::new();
    replies.insert("list-sessions".to_string(), "$0: work".to_string());
    replies.insert(
        "list-windows -t $0".to_string(),
        "@0 * main\n@1 - vim".to_string(),
    );
    let (_rx, mut conn, mut session) = two_pane_session(
        "m-hit",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    session.status.refresh(&mut conn, "@0", 1).expect("refresh");
    session.draw_tab_strip();
    assert_eq!(
        session.mouse_hit(&sgr(2, 13, 1, false)),
        Hit::TabMenu {
            id: "@1".to_string(),
            anchor: (9, 0)
        }
    );
    assert_eq!(
        session.mouse_hit(&sgr(2, 9, 1, false)),
        Hit::Consumed,
        "a right press on a gap column"
    );
    assert_eq!(session.mouse_hit(&sgr(0, 13, 1, false)), Hit::TabPress(12));
    assert_eq!(session.mouse_hit(&sgr(64, 13, 1, false)), Hit::Consumed);

    // Pane 2 holds cols 40..80; content row 4 is SGR row 6.
    let pane2 = *session.renderer.pane_at(60, 4).expect("pane 2");
    assert_eq!(
        session.mouse_hit(&sgr(0, 61, 6, false)),
        Hit::PanePress(pane2)
    );
    assert_eq!(
        session.mouse_hit(&sgr(64, 61, 6, false)),
        Hit::Wheel {
            rect: pane2,
            x: 60,
            cy: 4,
            delta: 3
        }
    );
    assert_eq!(
        session.mouse_hit(&sgr(0, 61, 6, true)),
        Hit::Consumed,
        "a release over a pane that does not own the mouse"
    );
    session.renderer.feed_output(2, b"\x1b[?1000h");
    assert_eq!(
        session.mouse_hit(&sgr(0, 61, 6, true)),
        Hit::PaneForward(pane2)
    );
    // The divider cell itself (content col 39; the painted column that
    // overlays pane 2's first cell boundary) is the drag handle…
    let divider = session.renderer.divider_near(39, 4, 0).expect("divider");
    assert_eq!(
        session.mouse_hit(&sgr(0, 40, 6, false)),
        Hit::DragStart {
            divider,
            x: 39,
            y: 4
        }
    );
    // …and the content cells beside it are pane clicks, never drags.
    assert_eq!(
        session.mouse_hit(&sgr(0, 41, 6, false)),
        Hit::PanePress(pane2)
    );
}

/// Divider drag start on BOTH border cells of a shared divider, both
/// axes: under `pane-borders` each pane paints its own ring, so the
/// boundary is two adjacent cells and either one starts the same drag.
#[test]
fn both_border_cells_of_a_shared_divider_start_the_same_drag() {
    for (layout, vertical) in [
        ("0000,80x24,0,0{40x24,0,0,1,40x24,40,0,2}", true),
        ("0000,80x24,0,0[80x12,0,0,1,80x12,0,12,2]", false),
    ] {
        let mut session = WindowSession::new(80, 25);
        session.renderer.set_pane_borders(true);
        session
            .renderer
            .apply_layout(parse_layout(layout).expect("parses"));
        // Content coordinates of the two border cells beside the seam.
        let (near, far) = if vertical { (39u16, 40u16) } else { (11, 12) };
        let cell = |line: u16| if vertical { (line, 6) } else { (20, line) };
        let divider = session
            .renderer
            .divider_near(cell(near).0, cell(near).1, 0)
            .expect("divider");
        assert_eq!(divider.vertical, vertical);
        for line in [near, far] {
            let (cx, cy) = cell(line);
            assert_eq!(
                session.renderer.divider_near(cx, cy, 0),
                Some(divider),
                "border cell {line} resolves to the shared divider"
            );
            // SGR is 1-based and the tab strip takes the first host row.
            assert_eq!(
                session.mouse_hit(&sgr(0, cx + 1, cy + 2, false)),
                Hit::DragStart {
                    divider,
                    x: cx,
                    y: cy
                },
                "press on border cell {line} starts the drag"
            );
        }
        // Cells inside the panes are still plain clicks.
        let (ix, iy) = cell(near - 2);
        assert_eq!(session.renderer.divider_near(ix, iy, 0), None);
        let (ix, iy) = cell(far + 2);
        assert_eq!(session.renderer.divider_near(ix, iy, 0), None);
    }
}

/// Same rebase, opposite dialect: a pane that enabled only 1000 (its
/// terminfo lacked the SGR caps - htop under iTerm.app's bundled
/// terminfo, whose TERMINFO_DIRS the daemon's panes inherit) is answered
/// in the classic `ESC[M` spelling. The manual-pass report: an
/// always-SGR forwarder handed htop reports it never asked for, and
/// ncurses' misparse opened the sort-selection dialog instead of
/// sorting.
#[test]
fn a_pane_that_skipped_sgr_is_answered_in_classic_reports() {
    let (rx, mut conn, mut session) = two_pane_session("m-fwd-x10", FakeScript::default());
    session.renderer.feed_output(2, b"\x1b[?1000h");
    // Host (61, 6) -> pane-relative (20, 4): press `ESC[M` + 32/53/37;
    // the release's button bits read 3 -> +35.
    session.route_mouse(&mut conn, sgr(0, 61, 6, false));
    settle(&mut session, &mut conn);
    let hex = |s: &str| {
        s.bytes()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    assert_eq!(
        drained(&rx),
        vec![
            "select-pane -t %2".to_string(),
            format!("send-keys -t %2 -H {}", hex("\x1b[M\x20\x35\x25"))
        ]
    );
    session.route_mouse(&mut conn, sgr(0, 61, 6, true));
    settle(&mut session, &mut conn);
    assert_eq!(
        drained(&rx),
        vec![format!("send-keys -t %2 -H {}", hex("\x1b[M\x23\x35\x25"))]
    );
}

/// Same click as `mouse_owning_pane_receives_rebased_sgr_reports`, with
/// the per-pane border boxes on (the shipped default config): the border
/// ring insets the content by one cell, and the rebase must follow the
/// paint inset — the manual-pass +1-row/+1-col report.
#[test]
fn mouse_rebase_follows_the_pane_border_inset() {
    let (rx, mut conn, mut session) = two_pane_session("m-fwd-b", FakeScript::default());
    session.renderer.set_pane_borders(true);
    session.renderer.feed_output(2, b"\x1b[?1000h\x1b[?1006h");
    // Host (61, 6) 1-based: content (60, 4) 0-based = the pane's inner
    // cell (19, 3) under the border ring (pane x 40 + 1, y 0 + 1).
    session.route_mouse(&mut conn, sgr(0, 61, 6, false));
    settle(&mut session, &mut conn);
    let hex = |s: &str| {
        s.bytes()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    assert_eq!(
        drained(&rx),
        vec![
            "select-pane -t %2".to_string(),
            format!("send-keys -t %2 -H {}", hex("\x1b[<0;20;4M"))
        ]
    );
}

/// Every PrefixChord arm, and the precedence between the configurable
/// keys and the fixed table.
#[test]
fn prefix_chord_classifies_bytes_in_precedence_order() {
    let mut session = WindowSession::new(80, 25);
    assert_eq!(session.chords.prefix_chord(0x12), PrefixChord::Reload);
    assert_eq!(
        session.chords.prefix_chord(b'%'),
        PrefixChord::Management(ManagementKey::SplitRight)
    );
    assert_eq!(
        session.chords.prefix_chord(b's'),
        PrefixChord::Management(ManagementKey::Sidebar)
    );
    assert_eq!(session.chords.prefix_chord(b'R'), PrefixChord::Resize);
    assert_eq!(session.chords.prefix_chord(b'?'), PrefixChord::Help);
    assert_eq!(session.chords.prefix_chord(b'w'), PrefixChord::Picker);
    assert_eq!(session.chords.prefix_chord(b'd'), PrefixChord::Detach);
    assert_eq!(session.chords.prefix_chord(b'['), PrefixChord::CopyMode);
    assert_eq!(
        session.chords.prefix_chord(b'e'),
        PrefixChord::EditScrollback
    );
    for key in *b"np()o" {
        assert_eq!(session.chords.prefix_chord(key), PrefixChord::Switch);
    }
    assert_eq!(session.chords.prefix_chord(0x02), PrefixChord::Literal);
    assert_eq!(session.chords.prefix_chord(b'q'), PrefixChord::Unbound);

    // A management key rebound onto a fixed-table byte wins over it.
    session.chords.management.zoom = crate::mux::config::ChordKey::plain(b'n');
    assert_eq!(
        session.chords.prefix_chord(b'n'),
        PrefixChord::Management(ManagementKey::Zoom)
    );
    // The reload key never shadows detach.
    session.chords.input_route.reload_key = b'd';
    assert_eq!(session.chords.prefix_chord(b'd'), PrefixChord::Detach);
    // Reload outranks a management chord on the same byte.
    session.chords.input_route.reload_key = b'%';
    assert_eq!(session.chords.prefix_chord(b'%'), PrefixChord::Reload);
}

/// The flash lives about a second of wall clock, however fast the pump
/// spins (QA-235): 200 immediate ticks used to burn the old 60-tick
/// budget in milliseconds under an event flood.
#[ignore = "load-sensitive: timing assertions; run via make test-rust-sensitive"]
#[test]
fn flash_survives_a_fast_pump_and_clears_after_its_deadline() {
    use std::time::{Duration, Instant};
    let mut session = WindowSession::new(80, 25);
    let start = Instant::now();
    session.chrome.flash("config reloaded".to_string());
    // The arming tick paints the row: flash sites do not repaint it
    // themselves, and a raised flash used to wait for an unrelated
    // repaint (often none before the deadline) — the reload chord's
    // no-indication report.
    session.tick_flash(start);
    assert!(
        status_row_text(&mut session).contains("config reloaded"),
        "the raised flash paints on its arming tick"
    );
    for _ in 0..200 {
        session.tick_flash(start);
    }
    assert_eq!(
        session.chrome.flash_text(),
        Some("config reloaded"),
        "200 immediate ticks must not clear the flash"
    );
    session.tick_flash(start + FLASH_LIFETIME - Duration::from_millis(1));
    assert!(
        session.chrome.flash_text().is_some(),
        "still up just before the deadline"
    );
    session.tick_flash(start + FLASH_LIFETIME);
    assert_eq!(session.chrome.flash_text(), None, "cleared at the deadline");
    assert_eq!(
        session.chrome.flash_until, None,
        "the deadline disarms with it"
    );

    // A fresh flash re-arms from its own first tick, not the old deadline.
    session.chrome.flash("labels on".to_string());
    session.tick_flash(start + Duration::from_secs(5));
    assert!(
        session.chrome.flash_text().is_some(),
        "a new flash survives its first tick"
    );
}

/// The prefix chord is visible: sending the prefix paints the row's
/// `prefix` cue while the second key is pending, and completing the
/// chord clears it (tmux's status-line prefix indication).
#[test]
fn prefix_indicator_paints_the_row_and_clears_on_the_next_key() {
    let (rx, mut conn) = recording_conn("prefix-cue");
    let mut session = WindowSession::new(80, 25);
    drained(&rx);
    assert!(
        !session.route_plain(&[crate::mux::attach::C_B], &mut conn),
        "the prefix alone never detaches"
    );
    assert!(
        session.chords.input_route.prefix_pending,
        "the chord is armed"
    );
    assert!(
        status_row_text(&mut session).contains("prefix"),
        "the armed prefix paints the row cue"
    );
    assert!(!session.route_plain(b"Q", &mut conn));
    assert!(
        !session.chords.input_route.prefix_pending,
        "the unbound key consumed the chord"
    );
    assert!(
        !status_row_text(&mut session).contains("prefix"),
        "the completed chord clears the cue"
    );
}

/// The reload chord's outcome paints on the row the tick it is raised:
/// `config reloaded` (or the failure) reaches the row through the
/// arming tick, not an unrelated repaint.
#[ignore = "load-sensitive: timing assertions; run via make test-rust-sensitive"]
#[test]
fn reload_chord_flash_paints_on_the_arming_tick() {
    let (rx, mut conn) = recording_conn("reload-flash");
    let mut session = WindowSession::new(80, 25);
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[client]\n").unwrap();
    session.settings_path = Some(path);
    drained(&rx);
    let reload = session.chords.input_route.reload_key;
    assert!(!session.route_plain(&[crate::mux::attach::C_B, reload], &mut conn));
    session.tick_flash(std::time::Instant::now());
    assert!(
        status_row_text(&mut session).contains("config reloaded"),
        "the reload's flash paints on the row"
    );
    // Bounded wait, not drained(): the recording conn's reader thread
    // forwards asynchronously, so an immediate drain races the line's
    // arrival (exposed by a heavier parallel test set shifting scheduling).
    assert_eq!(wait_recorded(&rx, "reload-config"), "reload-config");
}

/// The exit cue and the respawn chord (render mode): a `%pane-exited`
/// for the focused pane paints `(exited N — C-b r respawns)` on the
/// status row; the chord sends `respawn-pane -t <focused>` only while it
/// is held (a live pane gets a flash, never a `-k`); `%pane-respawned`
/// clears the cue and parks the pane's emulator reset + replay.
#[test]
fn exit_cue_and_respawn_chord_follow_the_held_pane() {
    let (rx, mut conn, mut session) = two_pane_session("respawn-chord", FakeScript::default());
    session.renderer.focus(1);
    // A live pane: the chord refuses locally and sends nothing.
    chord(&mut session, &mut conn, b'r');
    assert!(drained(&rx).is_empty(), "a live pane is never respawned");
    assert_eq!(session.chrome.flash_text(), Some("pane is running"));

    session.handle_event(TmuxNotification::PaneExited {
        pane_id: "%1".to_string(),
        exit_code: Some(3),
    });
    session.draw_status_row();
    let row = status_row_text(&mut session);
    assert!(row.contains("(exited 3 — C-b r respawns)"), "{row}");

    // The other pane focused: the cue names the held one.
    session.renderer.focus(2);
    assert_eq!(session.exit_cue().as_deref(), Some("(%1 exited 3)"));
    session.renderer.focus(1);

    chord(&mut session, &mut conn, b'r');
    assert_eq!(drained(&rx), vec!["respawn-pane -t %1".to_string()]);

    // Seed the dead screen, then the respawn broadcast: the cue clears
    // and the pane is parked for a reset + replay.
    session.renderer.feed_output(1, b"DEAD-SCREEN");
    session.handle_event(TmuxNotification::PaneRespawned {
        pane_id: "%1".to_string(),
    });
    assert!(session.exit_cue().is_none(), "the cue clears");
    assert_eq!(session.pending.respawned, vec![1]);
    session.renderer.reset_pane(1);
    let text = session.renderer.pane_terminal(1).expect("pane 1").content();
    assert!(
        !text.contains("DEAD-SCREEN"),
        "the dead screen is gone: {text:?}"
    );

    // The chord is configurable: a rebound key drives it (one no default
    // claims — `!` broke out to break-pane).
    session.handle_event(TmuxNotification::PaneExited {
        pane_id: "%1".to_string(),
        exit_code: None,
    });
    session.chords.management.respawn = crate::mux::config::ChordKey::plain(b'&');
    assert_eq!(
        session.exit_cue().as_deref(),
        Some("(exited ? — C-b & respawns)")
    );
    chord(&mut session, &mut conn, b'&');
    assert_eq!(drained(&rx), vec!["respawn-pane -t %1".to_string()]);
}

/// A left-button drag over a pane that is NOT capturing the mouse
/// selects its text: the press arms a pending selection (a click so far
/// — nothing highlights, nothing forwards), the first motion promotes
/// it and sweeps, and release copies the swept text as an OSC 52 write
/// and clears. The pane receives no mouse bytes — it never asked for
/// any.
#[test]
fn drag_selects_and_copies_over_a_non_tracking_pane() {
    let (rx, mut conn, mut session) = two_pane_session("m-drag", FakeScript::default());
    session.renderer.focus(1); // already focused: no select-pane noise
    drained(&rx);
    for i in 0..6 {
        session
            .renderer
            .feed_output(1, format!("pane one line {i}\r\n").as_bytes());
    }
    // Press at content (2,1) — host (3,3), the `n` of "one" on line 1.
    session.route_mouse(&mut conn, sgr(0, 3, 3, false));
    settle(&mut session, &mut conn);
    assert!(
        session.renderer.selection.is_none(),
        "a press that has not moved selects nothing"
    );
    assert!(
        drained(&rx).is_empty(),
        "a non-tracking pane receives no mouse bytes"
    );
    // Motion to (2,3): the sweep runs line 1 col 2 through line 3
    // col 2.
    session.route_mouse(&mut conn, sgr(32, 3, 5, false));
    settle(&mut session, &mut conn);
    assert_eq!(
        session.renderer.selection,
        Some(Selection::Chars {
            pane: 1,
            anchor: (1, 2),
            head: (3, 2),
        })
    );
    // Release copies the swept text and clears.
    session.route_mouse(&mut conn, sgr(0, 3, 5, true));
    use base64::Engine as _;
    let outbox = session.notify.outbox.clone();
    let start = outbox
        .windows(7)
        .position(|w| w == b"\x1b]52;c;")
        .expect("the copy rides an OSC 52 write");
    let body = &outbox[start + 7..];
    let end = body
        .windows(2)
        .position(|w| w == b"\x1b\\")
        .expect("the OSC 52 is ST-terminated");
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(&body[..end])
        .expect("base64 payload");
    assert_eq!(
        String::from_utf8_lossy(&decoded),
        "ne one line 1\npane one line 2\npan",
        "the copy is exactly the swept text"
    );
    assert!(session.renderer.selection.is_none(), "release clears");
    assert!(session.text_drag.is_none(), "the drag is over");
}

/// A pane that negotiated mouse tracking keeps every report: press,
/// drag, and release forward, and no selection arms. Shift bypasses the
/// pane — tmux's own escape hatch — so a shift-drag selects instead.
#[test]
fn tracking_pane_keeps_reports_and_shift_drag_selects() {
    let (rx, mut conn, mut session) = two_pane_session("m-selsh", FakeScript::default());
    session.renderer.focus(1);
    session.renderer.feed_output(1, b"\x1b[?1002h\x1b[?1006h");
    drained(&rx);
    // Plain press/motion/release forward pane-relative; nothing selects.
    session.route_mouse(&mut conn, sgr(0, 3, 3, false));
    settle(&mut session, &mut conn);
    assert_eq!(drained(&rx).len(), 1, "the press forwards");
    assert!(session.renderer.selection.is_none());
    session.route_mouse(&mut conn, sgr(32, 3, 5, false));
    settle(&mut session, &mut conn);
    assert_eq!(drained(&rx).len(), 1, "the drag forwards");
    session.route_mouse(&mut conn, sgr(0, 3, 5, true));
    settle(&mut session, &mut conn);
    assert_eq!(drained(&rx).len(), 1, "the release forwards");
    assert!(
        session.text_drag.is_none(),
        "no selection arms on a tracking pane"
    );
    // Shift-drag (cb 4 press, cb 36 motion): the pane is bypassed and
    // the same sweep selects.
    session.route_mouse(&mut conn, sgr(4, 3, 3, false));
    settle(&mut session, &mut conn);
    assert!(drained(&rx).is_empty(), "the shift press bypasses the pane");
    session.route_mouse(&mut conn, sgr(36, 3, 5, false));
    settle(&mut session, &mut conn);
    assert_eq!(
        session.renderer.selection,
        Some(Selection::Chars {
            pane: 1,
            anchor: (1, 2),
            head: (3, 2),
        })
    );
}

/// The swept cells paint REVERSED — the visible highlight — and only
/// them: middle rows whole, the first row from its anchor column, the
/// last row through its head.
#[test]
fn drag_selection_paints_the_swept_cells_reversed() {
    let (_rx, _conn, mut session) = two_pane_session("m-selp", FakeScript::default());
    for i in 0..6 {
        session
            .renderer
            .feed_output(1, format!("pane one line {i}\r\n").as_bytes());
    }
    session.renderer.set_selection(Some(Selection::Chars {
        pane: 1,
        anchor: (1, 2),
        head: (3, 4),
    }));
    session.renderer.render_frame();
    let reversed = |x: u16, y: u16| {
        session.renderer.frames.buffer[(x, y)]
            .modifier
            .contains(ratatui::style::Modifier::REVERSED)
    };
    // First row from col 2, middle rows whole, last row through col 4.
    assert!(!reversed(1, 1), "before the anchor is untouched");
    assert!(reversed(2, 1) && reversed(5, 1), "row 1 from the anchor on");
    assert!(reversed(0, 2) && reversed(10, 2), "row 2 is covered whole");
    assert!(reversed(4, 3), "row 3 through the head");
    assert!(!reversed(5, 3), "past the head is untouched");
    assert!(!reversed(2, 4), "below the span is untouched");
    assert!(!reversed(2, 0), "above the span is untouched");
}

/// Committing a layout row's chord writes `layout-* = "M-1"`; a bogus
/// chord flashes and writes nothing.
#[test]
fn settings_chord_prompt_accepts_m_keys() {
    let (_rx, mut conn, mut session) = command_menu_session("layoutchord");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[client]\n").unwrap();
    session.settings_path = Some(path.clone());
    session.enter_settings();
    session.route_stdin_bytes(&mut conn, b"\t\t\t\t\t");
    // layout-even-horizontal sits five rows above the last (respawn).
    let Modal::Settings(keys_state) = &session.modals.current else {
        panic!("settings dialog open");
    };
    let row = keys_state.section.row_count(keys_state) - 6;
    for _ in 0..row {
        session.route_stdin_bytes(&mut conn, b"j");
    }
    session.route_stdin_bytes(&mut conn, b"\r");
    assert!(session.is_prompt(), "the layout row opens the prompt");
    type_and_commit(&mut session, &mut conn, "bogus");
    assert!(session.is_prompt(), "a bogus chord keeps the prompt up");
    assert!(session.chrome.flash_text().is_some(), "and flashes");
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(!written.contains("layout-"), "nothing written: {written}");
    type_and_commit(&mut session, &mut conn, "M-1");
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(
        written.contains("layout-even-horizontal = \"M-1\""),
        "{written}"
    );
}

/// The help panel and the palette both list the five layout chords at
/// their live bindings.
#[test]
fn help_and_palette_list_the_layout_chords() {
    let rows = crate::mux::attach::help_rows(0x02, 0x12, Default::default(), 1);
    assert!(
        rows.iter()
            .any(|r| r.text.contains("C-b M-1 / M-2 / M-3 / M-4 / M-5")),
        "help lists the layout chords"
    );
    let m = crate::mux::config::Management::default();
    let chords: Vec<_> = crate::mux::attach::panels::PALETTE_ACTIONS
        .iter()
        .enumerate()
        .filter(|(_, (_, l))| l.starts_with("layout "))
        .map(|(i, _)| crate::mux::attach::panels::palette_action_chord(i, 0x02, 0x12, &m).unwrap())
        .collect();
    assert_eq!(
        chords,
        ["C-b M-1", "C-b M-2", "C-b M-3", "C-b M-4", "C-b M-5"]
    );
}

/// The bytes forwarded to panes among the recorded lines.
fn forwarded(rx: &std::sync::mpsc::Receiver<(String, String)>) -> Vec<String> {
    let mut lines = drained(rx);
    lines.retain(|line| line.starts_with("send-keys"));
    lines
}

/// Route one report and return what it forwarded.
fn report(
    session: &mut WindowSession,
    conn: &mut crate::mux::attach::conn::AttachConn,
    rx: &std::sync::mpsc::Receiver<(String, String)>,
    mouse: SgrMouse,
) -> Vec<String> {
    session.route_mouse(conn, mouse);
    settle(session, conn);
    forwarded(rx)
}

/// A pane's border ring, gap band and scrollbar gutter are not its
/// content: a click or wheel step there reaches no program.
#[test]
fn clicks_and_wheels_outside_the_content_are_not_forwarded() {
    type Setup = fn(&mut WindowSession);
    // SGR cells (1-based; the tab strip takes host row 1) on pane %2,
    // whose rect starts at content column 40.
    let cases: [(&str, Setup, u16, u16); 4] = [
        ("top border", |s| s.renderer.set_pane_borders(true), 61, 2),
        ("right border", |s| s.renderer.set_pane_borders(true), 80, 6),
        ("gap", |s| s.renderer.set_pane_gaps(1), 80, 6),
        ("gutter", |s| s.renderer.set_scrollbar_gutter(true), 80, 6),
    ];
    for (i, (name, setup, col, row)) in cases.into_iter().enumerate() {
        let (rx, mut conn, mut session) =
            two_pane_session(&format!("m-edge{i}"), FakeScript::default());
        setup(&mut session);
        session.renderer.feed_output(2, b"\x1b[?1003h\x1b[?1006h");
        session.route_mouse(&mut conn, sgr(0, col, row, false));
        settle(&mut session, &mut conn);
        let lines = drained(&rx);
        assert_eq!(lines, vec!["select-pane -t %2".to_string()], "{name} press");
        for (what, cb, release) in [
            ("release", 0, true),
            ("wheel", 64, false),
            ("hover", 35, false),
        ] {
            let sent = report(&mut session, &mut conn, &rx, sgr(cb, col, row, release));
            assert_eq!(sent, Vec::<String>::new(), "{name} {what}");
        }
    }
}

/// A drag that started in the content keeps reaching its program when
/// it leaves: the release on the border is sent, clamped.
#[test]
fn a_drag_released_on_the_border_still_reaches_the_pressed_pane() {
    let (rx, mut conn, mut session) = two_pane_session("m-edge-drag", FakeScript::default());
    session.renderer.set_pane_borders(true);
    session.renderer.feed_output(2, b"\x1b[?1002h\x1b[?1006h");
    let mut send = |session: &mut WindowSession, mouse| report(session, &mut conn, &rx, mouse);
    assert_eq!(send(&mut session, sgr(0, 61, 6, false)).len(), 1, "press");
    assert_eq!(send(&mut session, sgr(32, 80, 6, false)).len(), 1, "drag");
    assert_eq!(send(&mut session, sgr(0, 80, 6, true)).len(), 1, "release");
    // The release ended the press: a later one there is nobody's.
    assert!(send(&mut session, sgr(0, 80, 6, true)).is_empty());
}

/// The rename prompt's text arrives as typed: what the daemon's
/// unquoting or blank-joining would change is sent quoted.
#[test]
fn rename_prompt_quotes_only_what_the_daemon_would_change() {
    let (rx, mut conn, mut session) = two_pane_session("prompt-quote", FakeScript::default());
    for (typed, wire) in [
        ("\"draft\"", "rename-window -t @0 '\"draft\"'"),
        ("q\"x", "rename-window -t @0 'q\"x'"),
        ("q'x", "rename-window -t @0 'q'\\''x'"),
        ("a\\b", "rename-window -t @0 'a\\b'"),
        ("two  blanks", "rename-window -t @0 'two  blanks'"),
        ("my notes", "rename-window -t @0 my notes"),
        ("-- x", "rename-window -t @0 -- -- x"),
    ] {
        session.enter_prompt(PromptTarget::Window("@0".to_string()));
        type_and_commit(&mut session, &mut conn, typed);
        assert_eq!(drained(&rx), vec![wire.to_string()], "{typed:?}");
        // The daemon's parser reads the typed name back.
        match crate::mux::parse_command(wire) {
            Ok(crate::mux::MuxCommand::RenameWindow { name, .. }) => assert_eq!(name, typed),
            other => panic!("{wire:?}: {other:?}"),
        }
    }
}

/// A name the daemon refuses flashes its error, whichever prompt sent it.
#[test]
fn a_refused_name_flashes_in_every_naming_prompt() {
    let failing = [
        "select-pane *",
        "rename-window *",
        "rename-workspace *",
        "new-window *",
        "new-workspace *",
        "break-pane *",
    ];
    let why = "invalid name: it looks like an id";
    let (_rx, mut conn, mut session) = two_pane_session(
        "prompt-refused",
        FakeScript {
            replies: failing
                .iter()
                .map(|line| (line.to_string(), why.to_string()))
                .collect(),
            failing: failing.iter().map(|line| line.to_string()).collect(),
            ..FakeScript::default()
        },
    );
    for target in [
        PromptTarget::Pane(1),
        PromptTarget::Window("@0".to_string()),
        PromptTarget::Workspace("+2".to_string()),
        PromptTarget::NewWindow,
        PromptTarget::NewWorkspace,
        PromptTarget::PromotePane(1),
    ] {
        session.chrome.flash(String::new());
        session.enter_prompt(target.clone());
        type_and_commit(&mut session, &mut conn, "@7");
        assert_eq!(session.chrome.flash_text(), Some(why), "{target:?}");
    }
}

/// The replies the window picker's roster chain needs.
fn picker_roster_script() -> FakeScript {
    let mut replies = std::collections::HashMap::new();
    replies.insert("list-sessions".to_string(), "$0: main".to_string());
    replies.insert(
        "list-windows -t $0".to_string(),
        "@0 * shell\n@1 - logs".to_string(),
    );
    replies.insert(
        "list-workspaces".to_string(),
        "+0: alpha active\n+1: beta".to_string(),
    );
    FakeScript {
        replies,
        ..FakeScript::default()
    }
}

/// Text in the same run as the chord that opens a dialog belongs to the
/// dialog, not to the pane.
#[test]
fn text_in_the_chords_run_reaches_the_dialog() {
    let (rx, mut conn, mut session) = two_pane_session("run-dialog", picker_roster_script());
    session.route_plain(
        &[crate::mux::attach::C_B, b',', 0x15, b'a', b'b', b'c'],
        &mut conn,
    );
    settle(&mut session, &mut conn);
    match &session.modals.current {
        Modal::Prompt(prompt) => assert_eq!(prompt.text, "abc"),
        other => panic!("no prompt up: {other:?}"),
    }
    let sent = drained(&rx);
    assert!(sent.iter().all(|l| !l.starts_with("send-keys")), "{sent:?}");
}

/// r6-attach-02: text and Enter typed before the rows arrive filter them
/// and take the row; what follows waits for the landing.
#[test]
fn a_picker_takes_text_typed_before_its_rows_arrive() {
    for (key, typed, lands) in [
        (b'w', "logs", "switch-client -t @1"),
        (b'J', "logs", "list-panes -t @1"),
        (b'g', "beta", "select-workspace -t +1"),
    ] {
        let (rx, mut conn, mut session) = two_pane_session("picker-early", picker_roster_script());
        let mut run = vec![crate::mux::attach::C_B, key];
        run.extend_from_slice(typed.as_bytes());
        run.extend_from_slice(b"\rls");
        session.route_plain(&run, &mut conn);
        assert!(session.is_picker(), "{}: open at once", key as char);
        assert_eq!(session.picker().filter, typed, "nothing after Enter");
        settle(&mut session, &mut conn);
        assert!(!session.is_picker(), "{}: the row is taken", key as char);
        let sent = drained(&rx);
        let landed = sent.iter().position(|l| l == lands);
        let text = sent.iter().position(|l| l.starts_with("send-keys"));
        assert!(landed.is_some() && landed < text, "{sent:?}");
        assert!(sent[text.unwrap()].ends_with("-H 6c 73"), "{sent:?}");
    }

    // No matching row: the picker stays, and what followed filters it.
    let (rx, mut conn, mut session) = two_pane_session("picker-none", picker_roster_script());
    session.route_plain(b"\x02wzz\rq", &mut conn);
    settle(&mut session, &mut conn);
    assert!(session.is_picker());
    assert_eq!(session.picker().filter, "zzq");
    assert!(drained(&rx).iter().all(|l| l.starts_with("list-")));
}

/// A reply for a picker that was closed or replaced changes nothing, and a
/// refused or empty roster closes the waiting picker.
#[test]
fn a_late_or_empty_picker_reply_opens_nothing() {
    let (_rx, mut conn, mut session) = two_pane_session("picker-late", picker_roster_script());
    session.route_plain(&[crate::mux::attach::C_B, b'w', 0x1b], &mut conn);
    assert!(!session.is_picker(), "Escape closes the waiting picker");
    settle(&mut session, &mut conn);
    assert!(!session.is_picker(), "the late reply reopens nothing");
    assert_eq!(session.renderer.overlay, None);

    // Replaced by the workspace picker while the window roster is in flight.
    session.route_plain(&[crate::mux::attach::C_B, b'w', 0x1b], &mut conn);
    session.route_plain(&[crate::mux::attach::C_B, b'g'], &mut conn);
    settle(&mut session, &mut conn);
    assert_eq!(
        session.renderer.overlay.as_ref().map(|o| o.0),
        Some(crate::mux::attach::WORKSPACE_PICKER_OVERLAY_TITLE)
    );
    assert_eq!(session.picker().refs.len(), 2);
    session.leave_picker();

    for (tag, script) in [
        ("picker-empty", FakeScript::default()),
        (
            "picker-refused",
            FakeScript {
                failing: ["list-sessions", "list-workspaces"]
                    .map(String::from)
                    .into(),
                ..FakeScript::default()
            },
        ),
    ] {
        let (_rx, mut conn, mut session) = two_pane_session(tag, script);
        for key in *b"wg" {
            chord(&mut session, &mut conn, key);
            assert!(!session.is_picker(), "{tag} {}", key as char);
            assert_eq!(session.renderer.overlay, None);
        }
    }
}

/// Page Up/Down and Home/End move a picker's selection and stop at the
/// ends; a key the picker does not bind leaves it, and its filter, alone.
#[test]
fn picker_paging_keys_stop_at_the_ends_and_unbound_keys_are_ignored() {
    let (_rx, mut conn, mut session) = two_pane_session("pickerpage", FakeScript::default());
    session.enter_palette();
    let last = session.picker().refs.len() - 1;
    assert!(last > 20, "the palette is long enough to page");
    for filtering in [true, false] {
        if !filtering {
            session.picker_byte(&mut conn, b'\t');
        }
        assert_eq!(session.picker().filtering, filtering);
        for (key, at) in [
            (TermKey::PageDown, 10),
            (TermKey::PageDown, 20),
            (TermKey::PageUp, 10),
            (TermKey::PageUp, 0),
            (TermKey::PageUp, 0),
            (TermKey::End, last),
            (TermKey::PageDown, last),
            (TermKey::Home, 0),
        ] {
            session.route_key(&mut conn, &TermKeyEvent::functional(key, 0));
            assert!(session.is_picker(), "{key:?} keeps the picker");
            assert_eq!(session.picker().selected, at, "{key:?}");
        }
        for key in [TermKey::Left, TermKey::Insert, TermKey::Delete] {
            session.route_key(&mut conn, &TermKeyEvent::functional(key, 0));
            assert!(session.is_picker(), "{key:?} is ignored");
            assert_eq!(session.picker().filtering, filtering, "{key:?}");
        }
    }
    session.route_key(&mut conn, &TermKeyEvent::char_('x', 0));
    assert!(session.is_picker(), "an unbound character is ignored");
    session.route_key(&mut conn, &TermKeyEvent::functional(TermKey::Escape, 0));
    assert!(!session.is_picker(), "Escape closes");
}

/// How a host sends one key: as the plain bytes, or as a CSI u or CSI 27
/// sequence.
#[derive(Clone, Copy, PartialEq)]
enum Form {
    Plain,
    CsiU,
    Csi27,
}

/// One dialog key.
#[derive(Clone, Copy, Debug)]
enum DKey {
    Ch(char),
    Ctrl(char),
    Enter,
    Backspace,
    Tab,
    Escape,
}

fn send_key(
    session: &mut WindowSession,
    conn: &mut crate::mux::attach::conn::AttachConn,
    key: DKey,
    form: Form,
) {
    let (code, mods, plain) = match key {
        DKey::Ch(c) => (
            u32::from(c),
            if c.is_uppercase() || "$?^".contains(c) {
                2
            } else {
                1
            },
            c.to_string().into_bytes(),
        ),
        DKey::Ctrl(c) => (u32::from(c), 5, vec![c as u8 & 0x1f]),
        DKey::Enter => (13, 1, vec![b'\r']),
        DKey::Backspace => (127, 1, vec![0x7f]),
        DKey::Tab => (9, 1, vec![b'\t']),
        DKey::Escape => (27, 1, vec![0x1b]),
    };
    match form {
        Form::Plain => {
            session.route_plain(&plain, conn);
        }
        Form::CsiU => {
            session.route_stdin_bytes(conn, format!("\x1b[{code};{mods}u").as_bytes());
        }
        Form::Csi27 => {
            session.route_stdin_bytes(conn, format!("\x1b[27;{mods};{code}~").as_bytes());
        }
    }
    settle(session, conn);
}

/// Every dialog and state of one, by name.
const DIALOGS: &[&str] = &[
    "prompt",
    "help",
    "help-search",
    "picker-search",
    "picker-list",
    "colors",
    "menu",
    "layouts",
    "layouts-save",
    "settings",
    "theme-editor",
    "theme-delete",
    "copy",
    "copy-search",
];

/// A fresh session with `dialog` open.
fn dialog_session(
    dialog: &str,
) -> (
    crate::mux::attach::conn::AttachConn,
    WindowSession,
    tempfile::TempDir,
) {
    use DKey::*;
    let (_rx, mut conn, mut session) = two_pane_session("forms", FakeScript::default());
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "[client]\ntheme = \"mine\"\n[themes.mine]\nbase = \"nord\"\naccent = \"#010203\"\n",
    )
    .expect("config");
    session.settings_path = Some(path);
    session.reload_config(&mut conn);
    for i in 0..60 {
        session
            .renderer
            .feed_output(1, format!("line{i} two words\r\n").as_bytes());
    }
    let mut keys: Vec<DKey> = Vec::new();
    match dialog {
        "prompt" => {
            session.enter_prompt(PromptTarget::Window("@0".to_string()));
            keys = vec![Ch('a'), Ch('b')];
        }
        "help" => session.enter_help(),
        "help-search" => {
            session.enter_help();
            keys = vec![Ch('/'), Ch('a')];
        }
        "picker-search" => {
            session.enter_palette();
            keys = vec![Ch('e')];
        }
        "picker-list" => {
            session.enter_palette();
            keys = vec![Tab];
        }
        "colors" => {
            session.enter_color_palette(super::modal_palette::PaletteTarget::Pane(1));
        }
        "menu" => session.open_menu(MenuTarget::Commands),
        "layouts" => session.enter_layouts(),
        "layouts-save" => {
            session.enter_layouts();
            keys = vec![Enter, Ch('a'), Ch('b')];
        }
        "settings" => session.enter_settings(),
        "theme-editor" | "theme-delete" => {
            session.enter_settings();
            keys = vec![Tab];
        }
        "copy" => {
            chord(&mut session, &mut conn, b'[');
            keys = vec![Ch('k'), Ch('k'), Ch('k')];
        }
        "copy-search" => {
            chord(&mut session, &mut conn, b'[');
            keys = vec![Ch('?'), Ch('l'), Ch('i')];
        }
        other => panic!("unknown dialog {other}"),
    }
    for key in keys {
        send_key(&mut session, &mut conn, key, Form::Plain);
    }
    if dialog.starts_with("theme-") {
        // Walk to the `edit theme` row, open the editor.
        for _ in 0..20 {
            let selected = overlay_text(&session)
                .into_iter()
                .find(|row| row.contains('\u{25B8}'))
                .unwrap_or_default();
            if selected.contains("edit theme") {
                break;
            }
            send_key(&mut session, &mut conn, Ch('j'), Form::Plain);
        }
        send_key(&mut session, &mut conn, Enter, Form::Plain);
        if dialog == "theme-delete" {
            for _ in 0..20 {
                send_key(&mut session, &mut conn, Ch('j'), Form::Plain);
            }
            send_key(&mut session, &mut conn, Enter, Form::Plain);
        }
    }
    (conn, session, dir)
}

fn dialog_state(session: &WindowSession) -> (String, Vec<String>, Option<String>, bool) {
    (
        format!("{:?}", session.modals.current),
        if session.renderer.overlay.is_some() {
            overlay_text(session)
        } else {
            Vec::new()
        },
        session.chrome.flash_text().map(str::to_string),
        session.detach_requested,
    )
}

/// r6-attach-04..07, -18: a dialog does the same for a key whatever form
/// the host sends it in.
#[test]
fn every_dialog_key_works_in_csi_u_and_csi_27_form() {
    use DKey::*;
    let mut wrong: Vec<String> = Vec::new();
    for &dialog in DIALOGS {
        let keys: &[DKey] = match dialog {
            "prompt" => &[
                Ch('x'),
                Ch('X'),
                Ch('é'),
                Backspace,
                Ctrl('c'),
                Enter,
                Escape,
            ],
            "help" => &[Ch('/'), Ch('j'), Ch('k'), Ch('q'), Enter, Escape],
            "help-search" => &[Ch('x'), Ch(' '), Backspace, Ctrl('c'), Enter, Escape],
            "picker-search" => &[Ch('x'), Backspace, Tab, Ctrl('c'), Enter, Escape],
            "picker-list" => &[Ch('/'), Ch('j'), Ch('k'), Ch('q'), Enter, Escape],
            "colors" => &[
                Ch('h'),
                Ch('j'),
                Ch('k'),
                Ch('l'),
                Ch(' '),
                Ch('q'),
                Enter,
                Escape,
            ],
            "menu" => &[Ch('j'), Ch('k'), Ch('q'), Enter, Escape],
            "layouts" => &[Ch('j'), Ch('k'), Ch('q'), Enter, Escape],
            "layouts-save" => &[Ch('x'), Ch('X'), Backspace, Ctrl('c'), Enter, Escape],
            "settings" => &[
                Ch('j'),
                Ch('k'),
                Ch('h'),
                Ch('l'),
                Ch(' '),
                Ch('q'),
                Tab,
                Enter,
                Escape,
            ],
            "theme-editor" => &[Ch('j'), Ch('k'), Ch('q'), Ch(' '), Enter, Escape],
            "theme-delete" => &[Ch('y'), Ch('n'), Escape],
            "copy" => &[
                Ch('h'),
                Ch('j'),
                Ch('k'),
                Ch('l'),
                Ch('w'),
                Ch('b'),
                Ch('e'),
                Ch('0'),
                Ch('$'),
                Ch('^'),
                Ch('g'),
                Ch('G'),
                Ch('v'),
                Ch('V'),
                Ch('y'),
                Ch('/'),
                Ch('?'),
                Ch('n'),
                Ch('N'),
                Ch('m'),
                Ch('\''),
                Ch('H'),
                Ch('M'),
                Ch('L'),
                Ch('5'),
                Ch('q'),
                Ctrl('d'),
                Ctrl('u'),
                Ctrl('f'),
                Ctrl('v'),
            ],
            "copy-search" => &[Ch('x'), Ch('V'), Ch('$'), Ch(' '), Backspace, Enter, Escape],
            other => panic!("no keys for {other}"),
        };
        for &key in keys {
            let (mut conn, mut session, _dir) = dialog_session(dialog);
            send_key(&mut session, &mut conn, key, Form::Plain);
            let want = dialog_state(&session);
            for (form, name) in [(Form::CsiU, "CSI u"), (Form::Csi27, "CSI 27")] {
                // Escape in copy mode stays on the key path.
                let (mut conn, mut session, _dir) = dialog_session(dialog);
                send_key(&mut session, &mut conn, key, form);
                if dialog_state(&session) != want {
                    wrong.push(format!("{dialog}: {key:?} as {name}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} differ: {wrong:#?}", wrong.len());
}

/// r6-attach-04: keypad Enter commits and Ctrl+C clears the prompt.
#[test]
fn the_prompt_takes_keypad_enter_and_ctrl_c_in_csi_u_form() {
    let (_rx, mut conn, mut session) = two_pane_session("prompt-csiu", FakeScript::default());
    session.enter_prompt(PromptTarget::Window("@0".to_string()));
    session.route_stdin_bytes(&mut conn, b"ab\x1b[99;5u");
    assert_eq!(session.prompt().text, "", "Ctrl+C clears");
    session.route_stdin_bytes(&mut conn, b"cd\x1b[127u");
    assert_eq!(session.prompt().text, "c");
    session.route_stdin_bytes(&mut conn, b"\x1b[57414u");
    settle(&mut session, &mut conn);
    assert!(!session.is_prompt(), "keypad Enter commits");
}

/// r6-attach-05: shifted characters and Ctrl chords in copy mode.
#[test]
fn copy_mode_takes_shifted_and_ctrl_keys_in_csi_forms() {
    let (mut conn, mut session, _dir) = dialog_session("copy");
    session.route_stdin_bytes(&mut conn, b"\x1b[118:86;2u");
    assert_eq!(
        session.copy_state().visual_mode,
        copy_mode::VisualMode::Line,
        "V selects lines"
    );
    session.route_stdin_bytes(&mut conn, b"\x1b[27;2;71~");
    let bottom = session.copy_state().cursor_absolute_line;
    assert_eq!(bottom, session.copy_state().max_line(), "G goes to the end");
    session.route_stdin_bytes(&mut conn, b"\x1b[117;5u");
    let up = session.copy_state().cursor_absolute_line;
    assert!(up < bottom, "Ctrl+U moves up");
    session.route_stdin_bytes(&mut conn, b"\x1b[100;5u");
    assert!(
        session.copy_state().cursor_absolute_line > up,
        "Ctrl+D moves down"
    );
}

/// r6-attach-07: Ctrl and Alt chords leave every filter alone.
#[test]
fn ctrl_and_alt_chords_do_not_type_into_filters() {
    for dialog in ["picker-search", "help-search"] {
        let (mut conn, mut session, _dir) = dialog_session(dialog);
        let before = dialog_state(&session);
        for chord in [
            &b"\x1b[99;5u"[..],
            b"\x1b[120;3u",
            b"\x1b[27;5;99~",
            b"\x1b[27;3;120~",
            b"\x1b[49;5u",
        ] {
            session.route_stdin_bytes(&mut conn, chord);
            assert_eq!(dialog_state(&session), before, "{dialog}: {chord:?}");
        }
    }
}

/// r6-attach-11: the pane rename prompt names the pane it was opened on,
/// wherever the focus is by the commit, and a refusal flashes.
#[test]
fn pane_rename_prompt_keeps_the_pane_it_opened_on() {
    let (rx, mut conn, mut session) = two_pane_session("panekeep", FakeScript::default());
    chord(&mut session, &mut conn, b'$');
    session.renderer.focus(2);
    drained(&rx);
    type_and_commit(&mut session, &mut conn, "build");
    assert_eq!(
        drained(&rx),
        vec!["select-pane -t %1 -T 'build'".to_string()]
    );

    let mut failing = std::collections::HashSet::new();
    failing.insert("select-pane -t %1 -T 'gone'".to_string());
    let mut replies = std::collections::HashMap::new();
    replies.insert(
        "select-pane -t %1 -T 'gone'".to_string(),
        "no such pane".to_string(),
    );
    let (rx, mut conn, mut session) = two_pane_session(
        "panegone",
        FakeScript {
            failing,
            replies,
            ..FakeScript::default()
        },
    );
    chord(&mut session, &mut conn, b'$');
    session.renderer.focus(2);
    drained(&rx);
    type_and_commit(&mut session, &mut conn, "gone");
    assert_eq!(
        drained(&rx),
        vec!["select-pane -t %1 -T 'gone'".to_string()]
    );
    assert_eq!(session.chrome.flash_text(), Some("no such pane"));

    // No focused pane: nothing to name, no prompt.
    let (_rx, mut conn) = recording_conn("panenone");
    let mut empty = WindowSession::new(80, 25);
    chord(&mut empty, &mut conn, b'$');
    assert!(!empty.is_prompt());
}

/// Two windows of `$0`, the view on `@0` pane 1; `@1` holds pane 5.
fn next_window_script() -> FakeScript {
    let mut replies = std::collections::HashMap::new();
    reseed_replies(&mut replies, "@0 * a\n@1 - b", "@1", "%5");
    let mut notify = std::collections::HashMap::new();
    notify.insert(
        "refresh-client -t %5 -C 80x23".to_string(),
        "%layout-change @1 0000,80x23,0,0,5 0000,80x23,0,0,5 *".to_string(),
    );
    FakeScript {
        replies,
        notify,
        ..FakeScript::default()
    }
}

/// The input lines sent to panes: `(pane, hex bytes)`.
pub(super) fn typed_lines(sent: &[String]) -> Vec<&str> {
    sent.iter()
        .filter(|l| l.starts_with("send-keys") || l.starts_with("paste"))
        .map(String::as_str)
        .collect()
}

/// r6-attach-13: text in the same run as a navigating chord goes to the
/// pane the chord lands on, as bytes, keys and pastes, in order.
#[test]
fn text_behind_a_window_chord_goes_to_the_landing_pane() {
    let (rx, mut conn, mut session) = two_pane_session("q-next", next_window_script());
    session.route_stdin_bytes(&mut conn, b"a\x02nls\x1b[200~x\x1b[201~z");
    settle(&mut session, &mut conn);
    let sent = drained(&rx);
    assert_eq!(
        typed_lines(&sent),
        [
            "send-keys -t %1 -H 61",
            "send-keys -t %5 -H 6c 73",
            "send-keys -t %5 -H 78",
            "send-keys -t %5 -H 7a",
        ],
        "{sent:?}"
    );
}

/// r6-attach-13: a refusal releases the input where the view stays.
#[test]
fn a_refused_navigation_releases_the_input() {
    let mut failing = std::collections::HashSet::new();
    failing.insert("split-window -t %1 -h".to_string());
    let (rx, mut conn, mut session) = two_pane_session(
        "q-refused",
        FakeScript {
            failing,
            ..FakeScript::default()
        },
    );
    session.route_stdin_bytes(&mut conn, b"\x02%ls");
    settle(&mut session, &mut conn);
    assert_eq!(
        drained(&rx),
        ["split-window -t %1 -h", "send-keys -t %1 -H 6c 73"]
    );
}

/// r6-attach-13: a reply that never comes holds input, Ctrl-C and detach
/// with it, only for the interactive timeout.
#[test]
fn a_silent_daemon_holds_input_only_for_the_interactive_timeout() {
    let mut delays = std::collections::HashMap::new();
    delays.insert(
        "split-window -t %1 -h".to_string(),
        crate::mux::test_wait::CEILING * 4,
    );
    let (rx, mut conn, mut session) = two_pane_session(
        "q-silent",
        FakeScript {
            delays,
            ..FakeScript::default()
        },
    );
    session.pending_cmds.limit = None;
    let typed = std::time::Instant::now();
    assert!(!session.route_stdin_bytes(&mut conn, b"\x02%\x03"));
    assert!(!session.route_stdin_bytes(&mut conn, b"\x02d"));
    assert!(session.input_held(), "held");
    assert_eq!(session.pending_cmds.input.len(), 2);
    while !session.release_held_input(&mut conn) {
        assert!(
            typed.elapsed() < crate::mux::test_wait::CEILING,
            "never released"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(typed.elapsed() >= crate::mux::attach::conn::INTERACTIVE_TIMEOUT);
    assert_eq!(wait_recorded(&rx, "split-window"), "split-window -t %1 -h");
}

/// r6-attach-13: a status refresh, a fire-and-forget command and another
/// client's change hold nothing.
#[test]
fn only_a_keyboard_navigation_holds_input() {
    let (rx, mut conn, mut session) = two_pane_session("q-free", FakeScript::default());
    session.seed_status_snapshot(&mut conn, Vec::new());
    session.route_stdin_bytes(&mut conn, b"a");
    session.route_stdin_bytes(&mut conn, b"\x02ob");
    session.handle_event(TmuxNotification::SessionWindowChanged {
        session_id: "$0".to_string(),
        window_id: "@1".to_string(),
    });
    session.route_stdin_bytes(&mut conn, b"c");
    assert!(session.pending_cmds.input.is_empty(), "nothing waited");
    settle(&mut session, &mut conn);
    let sent = drained(&rx);
    assert_eq!(typed_lines(&sent).len(), 3, "{sent:?}");
}

/// r6-attach-16: a name typed at once after `prefix !` fills the prompt of
/// a pane without a name, and follows a named pane to its new tab.
#[test]
fn a_name_typed_behind_promote_never_reaches_the_old_pane() {
    let (rx, mut conn, mut session) = two_pane_session("q-promote", FakeScript::default());
    session.route_stdin_bytes(&mut conn, b"\x02!\x03logs\r");
    settle(&mut session, &mut conn);
    let sent = drained(&rx);
    assert!(
        sent.contains(&"break-pane -s %1 -n 'logs'".to_string()),
        "{sent:?}"
    );
    assert!(typed_lines(&sent).is_empty(), "{sent:?}");

    let mut script = next_window_script();
    script.replies.insert(
        "list-panes -t %1 -F '#{pane_id} #{pane_user_title}'".to_string(),
        "%1 build".to_string(),
    );
    script
        .replies
        .insert("break-pane -s %1 -n 'build'".to_string(), "@1".to_string());
    let (rx, mut conn, mut session) = two_pane_session("q-promoted", script);
    session.route_stdin_bytes(&mut conn, b"\x02!\x03logs\r");
    settle(&mut session, &mut conn);
    let sent = drained(&rx);
    assert_eq!(
        typed_lines(&sent),
        ["send-keys -t %5 -H 03 6c 6f 67 73 0d"],
        "{sent:?}"
    );
}

/// r6-attach-14: a chord pressed twice in one run is computed from what
/// the first press left.
#[test]
fn a_chord_pressed_twice_counts_twice() {
    let mut replies = std::collections::HashMap::new();
    reseed_replies(&mut replies, "@0 * a\n@1 - b\n@2 - c", "@0", "%1");
    let script = FakeScript {
        replies,
        ..FakeScript::default()
    };
    let (rx, mut conn, mut session) = two_pane_session("q-twice", script);
    session.status.refresh(&mut conn, "@0", 1).expect("refresh");
    session
        .renderer
        .apply_layout(parse_layout(TWO_PANE_LAYOUT).expect("parses"));
    drained(&rx);
    let swaps = |rx: &std::sync::mpsc::Receiver<(String, String)>, verb: &str| {
        drained(rx)
            .into_iter()
            .filter(|l| l.starts_with(verb))
            .collect::<Vec<_>>()
    };

    session.route_plain(b"\x02>\x02>", &mut conn);
    settle(&mut session, &mut conn);
    assert_eq!(
        swaps(&rx, "swap-window"),
        ["swap-window -s @0 -t @1", "swap-window -s @0 -t @2"]
    );

    session.route_plain(b"\x02z\x02z", &mut conn);
    settle(&mut session, &mut conn);
    assert_eq!(swaps(&rx, "resize-pane").len(), 2);
    assert!(!session.zoomed, "zoomed and back");

    // A refused swap leaves the cached order alone.
    let mut failing = std::collections::HashSet::new();
    failing.insert("swap-window -s @0 -t @1".to_string());
    let mut replies = std::collections::HashMap::new();
    reseed_replies(&mut replies, "@0 * a\n@1 - b", "@0", "%1");
    let (rx, mut conn, mut session) = two_pane_session(
        "q-twice-no",
        FakeScript {
            replies,
            failing,
            ..FakeScript::default()
        },
    );
    session.status.refresh(&mut conn, "@0", 1).expect("refresh");
    drained(&rx);
    session.route_plain(b"\x02>\x02>", &mut conn);
    settle(&mut session, &mut conn);
    assert_eq!(
        swaps(&rx, "swap-window"),
        ["swap-window -s @0 -t @1", "swap-window -s @0 -t @1"]
    );
}

/// r6-attach-03: what follows the key that closes a dialog in the same read
/// is routed by the state then in force.
#[test]
fn text_behind_a_closing_key_is_not_lost() {
    // A prompt, closed by Escape, by CR LF, and followed by a chord.
    for close in [&b"\x1b"[..], b"\r\n", b"\r"] {
        let (rx, mut conn, mut session) = two_pane_session("q-close", FakeScript::default());
        chord(&mut session, &mut conn, b'$');
        session.prompt_mut().text.clear();
        drained(&rx);
        let mut run = close.to_vec();
        run.extend_from_slice(b"ls");
        session.route_plain(&run, &mut conn);
        settle(&mut session, &mut conn);
        assert_eq!(drained(&rx), ["send-keys -t %1 -H 6c 73"], "{close:?}");
    }

    // The copy-mode search line: what follows Enter drives copy mode.
    let (rx, mut conn, mut session) = two_pane_session("q-search", FakeScript::default());
    for i in 0..60 {
        session
            .renderer
            .feed_output(1, format!("line{i}\r\n").as_bytes());
    }
    chord(&mut session, &mut conn, b'[');
    session.route_plain(b"?line\rqls", &mut conn);
    settle(&mut session, &mut conn);
    assert!(!session.is_copy(), "q after the commit leaves copy mode");
    assert_eq!(typed_lines(&drained(&rx)), ["send-keys -t %1 -H 6c 73"]);

    // A paste with a CR into a prompt: the tail never reaches the pane.
    let (rx, mut conn, mut session) = two_pane_session("q-paste", FakeScript::default());
    chord(&mut session, &mut conn, b'$');
    session.route_stdin_bytes(&mut conn, b"\x1b[200~name\rrm -rf x\x1b[201~");
    settle(&mut session, &mut conn);
    let sent = drained(&rx);
    assert!(!session.is_prompt());
    assert!(typed_lines(&sent).is_empty(), "{sent:?}");

    // Detach chosen with Enter in the command palette ends the client.
    let (_rx, mut conn, mut session) = two_pane_session("q-detach", FakeScript::default());
    session.enter_palette();
    assert!(session.route_stdin_bytes(&mut conn, b"detach\rls"));
}

/// r6-attach-03: the key that leaves resize mode is its whole character.
#[test]
fn a_non_ascii_key_leaving_resize_mode_is_consumed_whole() {
    for (run, sent) in [
        ("\u{e9}yz", &["send-keys -t %1 -H 79 7a"][..]),
        ("\u{e9}", &[]),
        ("\u{65e5}yz", &["send-keys -t %1 -H 79 7a"]),
    ] {
        let (rx, mut conn, mut session) = two_pane_session("resize-utf8", FakeScript::default());
        session.enter_resize();
        session.route_plain(run.as_bytes(), &mut conn);
        settle(&mut session, &mut conn);
        assert!(!session.is_resize(), "{run:?}");
        assert_eq!(drained(&rx), sent, "{run:?}");
    }
}

/// Run the pump's inbound steps until nothing is owed or waiting. Every
/// pass has what the daemon sent arrive between the first drain and the
/// replies, the order in which a push is still unread when its reply runs.
pub(super) fn pump_until_quiet(
    session: &mut WindowSession,
    conn: &mut crate::mux::attach::conn::AttachConn,
) {
    let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
    let mut sink = RecordingSink::default();
    session.pending_cmds.arrive_before_replies = true;
    loop {
        let flow = session.pump_inbound(conn, &mut sink).expect("pump");
        assert!(flow.is_continue(), "the view ended");
        if conn.outstanding() == 0
            && session.pending_cmds.is_empty()
            && session.pending_cmds.input.is_empty()
        {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "never quiet");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// r6-attach-14: a pane swap pressed twice in one run is computed from the
/// order the first one left.
#[test]
fn a_pane_swap_pressed_twice_moves_the_pane_twice() {
    fn layout(a: u32, b: u32, c: u32) -> String {
        format!("0000,80x23,0,0{{26x23,0,0,{a},26x23,27,0,{b},26x23,54,0,{c}}}")
    }
    for (tag, press) in [("swap-brace", "\x02}"), ("swap-arrow", "\x02\x1b[1;2C")] {
        let mut notify = std::collections::HashMap::new();
        let mut delays = std::collections::HashMap::new();
        for (command, after) in [
            ("swap-pane -s %1 -t %2", layout(2, 1, 3)),
            ("swap-pane -s %1 -t %3", layout(2, 3, 1)),
        ] {
            notify.insert(
                command.to_string(),
                format!("%layout-change @0 {after} {after} *"),
            );
            // Long enough that the first drain of the pass cannot see it.
            delays.insert(command.to_string(), std::time::Duration::from_millis(200));
        }
        let (rx, mut conn, mut session) = two_pane_session(
            tag,
            FakeScript {
                notify,
                delays,
                ..FakeScript::default()
            },
        );
        session
            .renderer
            .apply_layout(parse_layout(&layout(1, 2, 3)).expect("parses"));
        session.renderer.focus(1);
        drained(&rx);
        session.route_stdin_bytes(&mut conn, press.repeat(2).as_bytes());
        pump_until_quiet(&mut session, &mut conn);
        let swaps: Vec<String> = drained(&rx)
            .into_iter()
            .filter(|l| l.starts_with("swap-pane"))
            .collect();
        assert_eq!(
            swaps,
            ["swap-pane -s %1 -t %2", "swap-pane -s %1 -t %3"],
            "{tag}"
        );
    }
}

/// r7-attach-06: text in the same run as a click on a tab, a workspace row or
/// an agent row goes to the pane the click lands on. A wheel holds nothing.
#[test]
fn text_behind_a_click_goes_to_the_clicked_pane() {
    for (tag, hit) in [
        ("c-tab", Hit::TabPress(0)),
        (
            "c-ws",
            Hit::SidebarWorkspace {
                id: "+1".to_string(),
                menu: false,
            },
        ),
        ("c-agent", Hit::SidebarPane { pane: 5 }),
    ] {
        let mut script = next_window_script();
        script
            .replies
            .insert("list-sessions".to_string(), "$0: work".to_string());
        script.replies.insert(
            "list-windows -t $0".to_string(),
            "@0 * a\n@1 - b".to_string(),
        );
        script.replies.insert(
            "list-sessions -t +1".to_string(),
            "+1: beta: $0: work".to_string(),
        );
        script
            .replies
            .insert("switch-client".to_string(), "$0".to_string());
        script
            .replies
            .insert("switch-client -t %5".to_string(), "@1".to_string());
        if tag == "c-ws" {
            script.replies.insert(
                "list-windows -t $0".to_string(),
                "@0 - a\n@1 * b".to_string(),
            );
        }
        let (rx, mut conn, mut session) = two_pane_session(tag, script);
        session.status.refresh(&mut conn, "@0", 1).expect("refresh");
        session.draw_tab_strip();
        drained(&rx);
        let hit = match hit {
            Hit::TabPress(_) => Hit::TabPress(
                (0..80)
                    .find(|&x| session.chrome.tab_strip.hit_test(x) == Some(1))
                    .expect("a second tab"),
            ),
            other => other,
        };
        session.apply_hit(&mut conn, &sgr(0, 13, 1, false), hit);
        session.route_stdin_bytes(&mut conn, b"ls");
        settle(&mut session, &mut conn);
        let sent = drained(&rx);
        assert_eq!(
            typed_lines(&sent),
            ["send-keys -t %5 -H 6c 73"],
            "{tag}: {sent:?}"
        );
    }

    let (_rx, mut conn, mut session) = two_pane_session("c-wheel", FakeScript::default());
    session.route_mouse(&mut conn, sgr(64, 10, 6, false));
    assert!(!session.input_held(), "a wheel holds nothing");
}
