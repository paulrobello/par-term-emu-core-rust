//! Render mode across sessions and workspaces: targetless attach,
//! landing, cross-client follow, and pane/session/workspace teardown.

use super::*;

/// The deadline-bounded replacement for a fixed shell-start settle: an
/// executed `echo <tag>-READY` marker proves the target's active pane is
/// taking commands, instead of hoping a fixed 300-500 ms was enough
/// (QA-007; the poll-on-capture-pane pattern from mux_cli.rs).
#[cfg(unix)]
fn wait_shell_ready(
    client: &mut par_mux::mux::MuxClient,
    fixture: &MuxFixture,
    target: &str,
    tag: &str,
) {
    // `capture-pane` takes a pane, not the session or window target the
    // caller names: resolve the target's first pane and poll that.
    let pane = client
        .send(&format!("list-panes -t {target}"))
        .expect("list-panes")
        .join("")
        .split_whitespace()
        .next()
        .expect("the target has a pane")
        .to_string();
    // A pane created lines earlier may still be spawning: keys written
    // before the shell reads are lost, so first wait for the shell's own
    // first output (a prompt) before sending anything into it.
    common::wait_daemon(
        fixture.socket(),
        &format!("capture-pane -t {pane}"),
        |screen: &str| !screen.trim().is_empty(),
        Duration::from_secs(10),
        "the fresh pane's shell prints its first prompt",
    );
    let marker = format!("{tag}-READY");
    echo_marker(client, &pane, &marker);
    common::wait_daemon(
        fixture.socket(),
        &format!("capture-pane -t {pane}"),
        echoed(&marker),
        Duration::from_secs(10),
        "the fresh pane's shell takes commands",
    );
}

/// Regression (render-mode target-less resolution): `par-mux attach
/// --mode render` with no `-t` attaches to the newest session's newest
/// pane — the documented default — and renders it. `list-sessions`
/// replies `$N: name`; a whitespace split kept the colon (`$0:`), the
/// daemon's id parser rejected it, and the client exited 1 with "the
/// session has no windows". One session, one pane: the client must come
/// up (alt-screen enter + the pane's marker in the rendered frame) and
/// keys must still reach the pane — not exit.
/// The target-less render client attaches THE ONLY session: alt-screen
/// up (alt-screen enter + the pane's marker in the rendered frame) and
/// keys must still reach the pane — not exit.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_without_target_attaches_the_only_session() {
    let (fixture, _daemon, mut client) = fixture_with_session("rendernotarget");
    let pane = client
        .send("list-panes")
        .expect("list-panes")
        .join("")
        .split_whitespace()
        .next()
        .expect("a pane")
        .to_string();
    // A distinctive line on the pane's screen: the rendered frame must
    // carry it once the client seeds from the replay.
    client
        .send(&format!("send-keys -t {pane} -l 'echo NO-TARGET-MARKER'"))
        .expect("seed marker");
    client
        .send(&format!("send-keys -t {pane} Enter"))
        .expect("enter");
    common::wait_daemon(
        fixture.socket(),
        &format!("capture-pane -t {pane}"),
        echoed("NO-TARGET-MARKER"),
        Duration::from_secs(10),
        "NO-TARGET-MARKER executed on the pane screen",
    );

    // No -t anywhere: resolution is entirely the client's job.
    let (mut host, stderr) = spawn_attach_render(&fixture, &[]);
    let got = expect_output(
        &host,
        b"NO-TARGET-MARKER",
        Duration::from_secs(15),
        "awaiting NO-TARGET-MARKER",
    );
    assert!(
        !got.is_empty(),
        "the render client with no -t must attach the session's pane and \
         render its content (alt-screen enter + the replayed marker). \
         stderr: {}\nbytes: {:?}",
        stderr.lock().unwrap(),
        String::from_utf8_lossy(&got)
    );
    // Alt-screen enter: the render client took over the screen rather
    // than exiting with an error banner.
    assert!(
        got.windows(8).any(|w| w == b"\x1b[?1049h"),
        "the client must enter the alternate screen (render mode): {:?}",
        String::from_utf8_lossy(&got)
    );

    // It stays up and routes keys: an echo lands on the pane's screen
    // through the client's input router.
    host.to_child
        .write_all(b"echo STILL-UP-MARKER\r")
        .expect("type");
    host.to_child.flush().ok();
    expect_output(
        &host,
        b"STILL-UP-MARKER",
        Duration::from_secs(10),
        "STILL-UP-MARKER on the host screen",
    );
    let capture = client
        .send(&format!("capture-pane -t {pane}"))
        .expect("capture");
    assert!(
        capture.join("\n").contains("STILL-UP-MARKER"),
        "keys must reach the pane through the target-less client: {capture:?}"
    );
    host.killer.kill().ok();
}

/// The target-less render client REFUSES when several sessions exist: it
/// exits non-zero without attaching, and its stderr names every session
/// plus the `-t` hint (Paul, 2026-10-17: the user picks, not the client).
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_without_target_refuses_when_several_sessions_exist() {
    let (fixture, _daemon, mut client) = fixture_with_session("renderoldest");
    client
        .send("new-session -s second")
        .expect("second session");
    // settle: the fresh panes' shells take commands before the client
    // attaches (QA-007: deadline-bounded, not a fixed sleep).
    wait_shell_ready(&mut client, &fixture, "$0", "renderoldest-main");
    wait_shell_ready(&mut client, &fixture, "second", "renderoldest-second");

    let (mut host, stderr) = spawn_attach_render(&fixture, &[]);
    // The PTY harness wires the client's stderr into the slave, so the
    // refusal text rides the OUTPUT stream (the `stderr` buffer is a
    // placeholder the harness never fills).
    // The hint ends the refusal, so the roster is in by then.
    let got = expect_output(
        &host,
        b"<server> -t <session>",
        Duration::from_secs(10),
        "awaiting <server> -t <session>",
    );
    assert_eq!(
        child_exit(&mut host, common::CEILING),
        Some(1),
        "the no-target client must refuse several sessions and exit 1. output: {}",
        String::from_utf8_lossy(&got)
    );
    let text = String::from_utf8_lossy(&got).to_string();
    assert!(
        text.contains("multiple sessions exist")
            && text.contains("att")
            && text.contains("second")
            && text.contains("par-mux attach -t"),
        "the refusal must list the sessions and the hint: {text}"
    );
    let _ = stderr;
}

/// The target-less render client on a daemon with NO sessions creates the
/// default tree and attaches to it: `new-workspace -n default` builds
/// workspace + session `default`, a window named `1`, one unnamed pane.
/// The tree survives the client's detach (a session, not a client-scoped
/// view), so the daemon stays serving.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_without_target_creates_the_default_session() {
    let fixture = MuxFixture::new("renderdefault");
    let _daemon = common::spawn_daemon_auto_remove(&fixture);
    wait_listening(fixture.socket());
    let mut client = par_mux::mux::MuxClient::connect(fixture.socket()).expect("connect");

    let (mut host, stderr) = spawn_attach_render(&fixture, &[]);
    expect_output(
        &host,
        b"\x1b[?1002h",
        Duration::from_secs(10),
        "render client up — the create path attached",
    );
    // The create lands during the seed, after the mouse-capture byte the
    // expect above waited on: poll rather than assume.
    let deadline = Instant::now() + common::CEILING;
    let sessions = loop {
        let sessions = client.send("list-sessions").expect("list-sessions");
        if sessions.iter().any(|l| l.contains("$0: default")) {
            break sessions;
        }
        assert!(
            Instant::now() < deadline,
            "the default tree must be created by the attach. stderr: {}",
            stderr.lock().unwrap()
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(
        sessions.iter().any(|l| l.contains("default: $0")),
        "the default tree's session must exist in the default workspace: {sessions:?}"
    );
    let windows = client.send("list-windows -t $0").expect("list-windows");
    assert!(
        windows
            .iter()
            .any(|l| l.split_whitespace().next() == Some("@0") && l.contains(" 1")),
        "the default window must be named \"1\": {windows:?}"
    );
    host.killer.kill().ok();
}

/// The tab strip, PTY level: a click on the second tab in the strip row
/// switches the shown window daemon-side — the client sends
/// `select-window` and the daemon's active-window marker moves — and no
/// `send-keys` reaches any pane from a strip click (no forwarding).
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_tab_click_switches_the_active_window() {
    let (fixture, _daemon, mut client) = fixture_with_session("tabstrip");
    // Two windows with deterministic names: the herdr block "  one  " is
    // 7 cols (0-based 0..7), one gap column (7), so the second tab's
    // block "  two  " spans 0-based host cols 8..15 (1-based 9..15).
    client.send("new-window -t $0").expect("new-window");
    client.send("rename-window -t @0 one").expect("rename @0");
    client.send("rename-window -t @1 two").expect("rename @1");
    client.send("select-window -t @0").expect("back to @0");
    // settle: the fresh panes' shells take commands before the client
    // attaches (QA-007: deadline-bounded, not a fixed sleep).
    wait_shell_ready(&mut client, &fixture, "@0", "tabstrip-one");
    wait_shell_ready(&mut client, &fixture, "@1", "tabstrip-two");

    let (mut host, stderr) = spawn_attach_render(&fixture, &["-t", "@0"]);
    expect_output(
        &host,
        b"\x1b[?1002h",
        Duration::from_secs(10),
        "render client enabled host mouse reporting",
    );
    expect_output(
        &host,
        b"one",
        Duration::from_secs(10),
        "tab strip names window one",
    );
    // Drain the settle paint so the post-click reads are click-attributable.
    while host.output_rx.try_recv().is_ok() {}

    // A press on the second tab (host row 1 = the strip).
    host.to_child
        .write_all(b"\x1b[<0;12;1M")
        .expect("click press");
    host.to_child.flush().ok();

    // The authority: the daemon's active-window marker moved to @1.
    let deadline = std::time::Instant::now() + common::CEILING;
    let mut activated = false;
    while std::time::Instant::now() < deadline {
        let windows = client.send("list-windows -t $0").expect("list-windows");
        if windows
            .iter()
            .any(|l| l.split_whitespace().next() == Some("@1") && l.contains('*'))
        {
            activated = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        activated,
        "the click must activate the clicked window daemon-side. stderr: {}",
        stderr.lock().unwrap()
    );
    host.killer.kill().ok();
}

/// prefix W (render mode): the chord sends `select-workspace` and lands
/// the view on the target workspace's session — the daemon's active-
/// workspace marker moves, and the target pane's seeded content re-seeds
/// into the frame (the select+resync contract's redraw half).
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_workspace_chord_selects_and_lands() {
    let (fixture, _daemon, mut client) = fixture_with_session("wschord");
    // A second workspace with its own session; `new-workspace` makes it
    // the daemon's active one. Back to `main` first, so prefix W has one
    // deterministic next: lab.
    client.send("new-workspace -n lab").expect("new-workspace");
    client
        .send("new-session -s work -t lab")
        .expect("session in lab");
    client
        .send("select-workspace -t main")
        .expect("select main");
    // settle: the fresh panes' shells take commands before the client
    // attaches (QA-007: deadline-bounded, not a fixed sleep).
    wait_shell_ready(&mut client, &fixture, "$0", "wschord-main");
    wait_shell_ready(&mut client, &fixture, "work", "wschord-work");

    // The rosters: `list-panes -t` takes a window or pane target, not a
    // session, so each pane is reached through its window. `lab` holds
    // its auto-spawned `$1` and the newer `$2 work` — the session lab
    // resumes as active, so the one the landing must show (card 01a11bd1:
    // the landing follows the resumed session, not the first listed).
    let pane_a = session_first_pane(&mut client, "$0");
    let pane_work = session_first_pane(&mut client, "$2");
    // The landing evidence, seeded before the chord: the lab pane's
    // screen carries the marker, and the post-chord re-seed must bring
    // it into the frame.
    client
        .send(&format!("send-keys -t {pane_work} -l 'echo WS-LAB-MARKER'"))
        .expect("marker");
    client
        .send(&format!("send-keys -t {pane_work} Enter"))
        .expect("Enter");

    let (mut host, stderr) = spawn_attach_render(&fixture, &["-t", &pane_a]);
    expect_output(
        &host,
        b"\x1b[?1002h",
        Duration::from_secs(10),
        "render client enabled host mouse reporting",
    );
    expect_output(
        &host,
        b"main",
        Duration::from_secs(10),
        "status row names the main workspace",
    );
    // Drain the settle paint so the post-chord reads are attributable.
    while host.output_rx.try_recv().is_ok() {}

    // prefix W: next workspace (main -> lab).
    host.to_child.write_all(&[0x02, b'W']).expect("prefix W");
    host.to_child.flush().ok();

    // The authority: the daemon's active-workspace marker moved to lab.
    let deadline = std::time::Instant::now() + common::CEILING;
    let mut selected = false;
    while std::time::Instant::now() < deadline {
        let workspaces = client.send("list-workspaces").expect("list-workspaces");
        if workspaces
            .iter()
            .any(|l| l.starts_with("+1:") && l.contains(" active"))
        {
            selected = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        selected,
        "prefix W must select the next workspace daemon-side. stderr: {}",
        stderr.lock().unwrap()
    );

    // The resync half: the chord-attributable output re-seeds the target
    // pane, whose seeded marker must appear in the reconstructed frame.
    let end = std::time::Instant::now() + common::CEILING;
    let mut all: Vec<u8> = Vec::new();
    while std::time::Instant::now() < end {
        match host.output_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(bytes) => all.extend_from_slice(&bytes),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let (final_grid, _ever) = reconstructed_screen(&all, 24, 80);
    let shown = final_grid.join("\n");
    assert!(
        shown.contains("WS-LAB-MARKER"),
        "the chord must land the view on the new workspace's pane (its \
         seeded marker re-seeds in). screen:\n{shown}\nstderr: {}",
        stderr.lock().unwrap()
    );
    host.killer.kill().ok();
}

/// %workspaces-changed (render mode): a workspace add broadcast marks
/// the status stale, and the throttled re-query pulls the new
/// workspace's name onto the workspaces segment — the same discipline
/// %agent-state-changed follows for the roster chips.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_workspaces_changed_refreshes_the_status_segment() {
    let (fixture, _daemon, mut client) = fixture_with_session("wsstatus");
    let (mut host, stderr) = spawn_attach_render(&fixture, &[]);
    expect_output(
        &host,
        b"\x1b[?1002h",
        Duration::from_secs(10),
        "render client enabled host mouse reporting",
    );
    expect_output(
        &host,
        b"$0:att",
        Duration::from_secs(10),
        "status row names the attached session",
    );
    // Drain the settle paint so the post-broadcast reads are
    // broadcast-attributable.
    while host.output_rx.try_recv().is_ok() {}

    // Workspace churn: a new workspace rides %workspaces-changed.
    client.send("new-workspace -n beta").expect("new-workspace");
    // output settle: collect the trailing redraw burst before draining
    std::thread::sleep(Duration::from_secs(2));
    let mut all = Vec::new();
    while let Ok(bytes) = host.output_rx.try_recv() {
        all.extend_from_slice(&bytes);
    }
    let (_final, ever) = reconstructed_screen(&all, 24, 80);
    let ever_row: String = ever[23].iter().map(|r| format!("{r:?}\n")).collect();
    assert!(
        ever[23].iter().any(|r| r.contains("beta")),
        "the workspaces segment must show the new workspace after \
         %workspaces-changed. snapshots:\n{ever_row}\nstderr: {}",
        stderr.lock().unwrap()
    );
    host.killer.kill().ok();
}

/// Clicking a workspace row in the side panel re-seeds the view (the
/// select+resync contract every switch follows). The re-seed must keep
/// the panel: its width rides the fresh renderer and its rows re-query —
/// the manual-pass report was the re-seed rebuilding the renderer
/// without either, so the panel vanished and the panes painted under
/// where it had been.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_workspace_click_reseeds_with_the_panel() {
    let (fixture, _daemon, mut client) = fixture_with_session("sbsplit");
    let pane_a = client
        .send("list-panes")
        .expect("list-panes")
        .join("")
        .split_whitespace()
        .next()
        .expect("a pane")
        .to_string();
    let pane_b = client
        .send(&format!("split-window -h -t {pane_a}"))
        .expect("split")
        .join("");
    let pane_b = pane_b.trim().to_string();
    print_marker_line(&mut client, &pane_b, "GEO-MARK-42");

    let (mut host, stderr) = spawn_attach_render(&fixture, &["-t", &pane_a]);
    expect_output(
        &host,
        b"GEO-MARK-42",
        Duration::from_secs(10),
        "GEO-MARK-42 on the host screen",
    );

    host.to_child.write_all(&[0x02, b's']).expect("prefix s");
    host.to_child.flush().ok();
    let got = expect_output(
        &host,
        b"sidebar on",
        Duration::from_secs(10),
        "awaiting sidebar on",
    );
    assert!(
        plain_text(&got).contains("workspaces"),
        "panel must paint on open. stderr: {}",
        stderr.lock().unwrap()
    );

    // A press ON the painted workspace row lands on it: 1-based host
    // rows are 1 = the tab strip (its lead carries the panel title),
    // 2 = the FIRST workspace row (the panel opens with its rows — no
    // in-panel header). The select+resync re-seed must
    // re-emit the panel's full frame (a fresh renderer diffs against an
    // empty buffer) with the panes still offset by the panel's width —
    // and REPEATED clicks must not ratchet the layout left: the re-seed
    // used to rebuild the renderer at the REPORTED width (grid less the
    // panel), so each re-seed narrowed the buffer and each report then
    // shrank again (the manual-pass click-shrinks-the-panes report).
    for click in 1..=2 {
        host.to_child
            .write_all(&[0x1b, b'[', b'<', b'0', b';', b'3', b';', b'2', b'M'])
            .expect("panel click");
        host.to_child.flush().ok();
        let mut got = expect_output(
            &host,
            b"workspaces",
            Duration::from_secs(10),
            "awaiting workspaces",
        );
        got.extend(wait_for_output(
            &host,
            b"\x00-never",
            Duration::from_millis(600),
        ));
        assert!(
            plain_text(&got).contains("workspaces"),
            "click {click}: the re-seed must keep the panel painted"
        );
        let col = cup_col_of_text(&got, "GEO-MARK-42");
        assert_eq!(
            col,
            Some(52),
            "click {click}: the right pane must stay put (no ratchet). text: {:?}",
            plain_text(&got)
        );
    }
    host.killer.kill().ok();
}

/// An explicit session target lands on that session's multi-pane window:
/// the seeded markers render, and the background workspace's session does
/// not leak into the frame.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_explicit_target_lands_on_its_sessions_window() {
    let (fixture, _daemon, mut client) = fixture_with_session("dispseed");
    seed_multi_pane(&mut client, "$0");
    client
        .send("new-workspace -n other")
        .expect("new-workspace");
    let other = session_first_pane(&mut client, "$1");
    echo_marker(&mut client, &other, "OTHER-MARK");
    client
        .send("select-workspace -t main")
        .expect("back to main");
    // settle: the fresh panes' shells take commands before the client
    // attaches (QA-007: deadline-bounded, not a fixed sleep).
    wait_shell_ready(&mut client, &fixture, "$0", "dispseed-main");
    wait_shell_ready(&mut client, &fixture, "$1", "dispseed-other");

    // A pinned target: the target-less rule refuses when several sessions
    // exist, and this test's subject is the landing, not the pick.
    let (mut host, stderr) = spawn_attach_render(&fixture, &["-t", "$0"]);
    let mut all = Vec::new();
    let shown = screen_until(&host, &mut all, common::CEILING, shows_multi);
    assert!(
        shows_multi(&shown) && !shown.contains("OTHER-MARK"),
        "a `-t $0` attach must land on that session's multi-pane \
         window. screen:\n{shown}\nstderr: {}",
        stderr.lock().unwrap()
    );
    host.killer.kill().ok();
}

/// Card 01a11bd1 symptom 2: client A lands on the workspace's sibling
/// session (prefix `(`) — that landing moves the daemon's displayed
/// session, so client B follows to it instead of staying on (or, after
/// a later follow, reverting to) the session the pointer still named.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_session_landing_moves_the_display_and_the_other_client_follows() {
    let (fixture, _daemon, mut client) = fixture_two_session_workspace("dispfollow");
    // Both clients pin the solo session: the target-less rule refuses
    // when several sessions exist; the chord landing below moves the
    // display and B follows through the broadcast.
    let (mut a, a_err) = spawn_attach_render(&fixture, &["-t", "$2"]);
    let mut a_all = Vec::new();
    let _ = screen_until(&a, &mut a_all, common::CEILING, |s| s.contains("SOLO-MARK"));
    let (mut b, b_err) = spawn_attach_render(&fixture, &["-t", "$2"]);
    let mut b_all = Vec::new();
    let shown = screen_until(&b, &mut b_all, common::CEILING, |s| s.contains("SOLO-MARK"));
    assert!(
        shown.contains("SOLO-MARK"),
        "B seeds on the displayed solo session:\n{shown}"
    );
    // output settle: collect the trailing redraw burst before draining
    std::thread::sleep(Duration::from_millis(300));
    while b.output_rx.try_recv().is_ok() {}
    b_all.clear();

    // A: prefix ( — the previous session ($2 -> $1).
    a.to_child.write_all(&[0x02, b'(']).expect("prefix (");
    a.to_child.flush().ok();
    let a_shown = screen_until(&a, &mut a_all, common::CEILING, shows_multi);
    assert!(
        shows_multi(&a_shown),
        "A lands on the multi-pane session:\n{a_shown}\nstderr: {}",
        a_err.lock().unwrap()
    );
    let b_shown = screen_until(&b, &mut b_all, common::CEILING, shows_multi);
    assert!(
        shows_multi(&b_shown) && !b_shown.contains("SOLO-MARK"),
        "B must follow A's landing to the multi-pane session. screen:\n{b_shown}\nstderr: {}",
        b_err.lock().unwrap()
    );
    let displayed = client
        .send("switch-client")
        .expect("displayed-session query");
    assert_eq!(
        displayed.join("").trim(),
        "$1",
        "the daemon's displayed session moved"
    );
    a.killer.kill().ok();
    b.killer.kill().ok();
}

/// The landing is persisted across a daemon restart: the restored
/// daemon's displayed session is the one the client last landed on
/// (`switch-client` names it), and an attach pinned to it lands on the
/// multi-pane window. (The target-less attach now refuses on several
/// sessions — the persistence the pointer carries is queried, not
/// silently attached to.)
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_landing_survives_a_restart_for_the_next_attach() {
    let (fixture, mut daemon, client) = fixture_two_session_workspace("disprestart");
    drop(client);
    let (mut a, a_err) = spawn_attach_render(&fixture, &["-t", "$2"]);
    let mut a_all = Vec::new();
    let _ = screen_until(&a, &mut a_all, common::CEILING, |s| s.contains("SOLO-MARK"));
    a.to_child.write_all(&[0x02, b'(']).expect("prefix (");
    a.to_child.flush().ok();
    let a_shown = screen_until(&a, &mut a_all, common::CEILING, shows_multi);
    assert!(
        shows_multi(&a_shown),
        "A lands on the multi-pane session:\n{a_shown}\nstderr: {}",
        a_err.lock().unwrap()
    );
    a.killer.kill().ok();
    let _ = child_exit(&mut a, common::CEILING);

    common::sigterm_clean(&mut daemon);
    let _restarted = common::spawn_daemon(&fixture);
    wait_listening(fixture.socket());

    let (mut c, c_err) = spawn_attach_render(&fixture, &["-t", "$1"]);
    let mut c_all = Vec::new();
    let shown = screen_until(&c, &mut c_all, common::CEILING, shows_multi);
    assert!(
        shows_multi(&shown) && !shown.contains("SOLO-MARK"),
        "an attach pinned to the persisted landing session shows its \
         multi-pane window. screen:\n{shown}\nstderr: {}",
        c_err.lock().unwrap()
    );
    c.killer.kill().ok();
}

/// Card 01a11bd1 symptom 3, the landing half: client A's prefix `c` in
/// a sibling session it landed on moves the display there too, so B —
/// on the session the pointer used to name — follows to A's new tab.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_new_window_in_another_client_reaches_this_client() {
    let (fixture, _daemon, _client) = fixture_two_session_workspace("newwinfollow");
    // Both clients pin the solo session: the target-less rule refuses
    // when several sessions exist; the landing chord below drives the
    // display moves the follow machinery tests.
    let (mut a, a_err) = spawn_attach_render(&fixture, &["-t", "$2"]);
    let mut a_all = Vec::new();
    let _ = screen_until(&a, &mut a_all, common::CEILING, |s| s.contains("SOLO-MARK"));
    let (mut b, b_err) = spawn_attach_render(&fixture, &["-t", "$2"]);
    let mut b_all = Vec::new();
    let _ = screen_until(&b, &mut b_all, common::CEILING, |s| s.contains("SOLO-MARK"));
    // A lands on the multi-pane sibling first (prefix `(`), then opens
    // a tab there.
    a.to_child.write_all(&[0x02, b'(']).expect("prefix (");
    a.to_child.flush().ok();
    let _ = screen_until(&a, &mut a_all, common::CEILING, shows_multi);
    // output settle: collect the trailing redraw burst before draining
    std::thread::sleep(Duration::from_millis(500));
    while b.output_rx.try_recv().is_ok() {}
    b_all.clear();
    a.to_child.write_all(&[0x02, b'c']).expect("prefix c");
    a.to_child.flush().ok();
    // The chord opens the same seeded new-tab prompt the tab strip's
    // ` + ` opens (the seed is one past the highest window id — "@1"
    // here, so "2"); committing the seed is what creates the tab B
    // follows.
    let _ = expect_output(
        &a,
        b" new tab ",
        Duration::from_secs(10),
        "awaiting new tab",
    );
    a.to_child.write_all(b"\r").expect("enter commits the seed");
    // B's strip names A's session's two tabs (`1` and the seeded `2`)
    // and its screen leaves the multi-pane view for the fresh window.
    let end = std::time::Instant::now() + common::CEILING;
    let mut followed = false;
    while std::time::Instant::now() < end && !followed {
        if let Ok(bytes) = b.output_rx.recv_timeout(Duration::from_millis(100)) {
            b_all.extend_from_slice(&bytes);
        }
        let (grid, _) = reconstructed_screen(&b_all, 24, 80);
        // The session strip owns row 0 in a multi-session workspace and the
        // tab strip sits one row down (row 0 again when the strip
        // auto-hides at one session) — so the tabs are located by row, not
        // pinned to row 0.
        followed = grid
            .iter()
            .take(2)
            .any(|r| r.contains(" 1 ") && r.contains(" 2 "))
            && !shows_multi(&grid.join("\n"));
    }
    let (grid, _) = reconstructed_screen(&b_all, 24, 80);
    assert!(
        followed,
        "B must follow A's new tab. screen:\n{}\nA stderr: {}\nB stderr: {}",
        grid.join("\n"),
        a_err.lock().unwrap(),
        b_err.lock().unwrap()
    );
    a.killer.kill().ok();
    b.killer.kill().ok();
}

/// Card 01a11bd1 symptom 3: a window added by another client (here the
/// CLI) reaches this render client's tab strip — `%window-add` marks the
/// status stale like every other roster cue.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_window_add_elsewhere_refreshes_the_tab_strip() {
    let (fixture, _daemon, mut client) = fixture_with_session("tabadd");
    let (mut host, stderr) = spawn_attach_render(&fixture, &[]);
    expect_output(
        &host,
        b"\x1b[?1002h",
        Duration::from_secs(10),
        "render client enabled host mouse reporting",
    );
    expect_output(
        &host,
        b"$0:att",
        Duration::from_secs(10),
        "status row names the attached session",
    );
    // output settle: collect the trailing redraw burst before draining
    std::thread::sleep(Duration::from_millis(300));
    while host.output_rx.try_recv().is_ok() {}

    client
        .send("new-window -t $0 -n cliwin")
        .expect("new-window elsewhere");
    let end = std::time::Instant::now() + common::CEILING;
    let mut all = Vec::new();
    let mut seen = false;
    while std::time::Instant::now() < end && !seen {
        if let Ok(bytes) = host.output_rx.recv_timeout(Duration::from_millis(100)) {
            all.extend_from_slice(&bytes);
        }
        let (_final, ever) = reconstructed_screen(&all, 24, 80);
        seen = ever[0].iter().any(|r| r.contains("cliwin"));
    }
    assert!(
        seen,
        "the tab strip must gain the window another client added. stderr: {}",
        stderr.lock().unwrap()
    );
    host.killer.kill().ok();
}

/// Card 01a11c3a (Phase B manual pass): Ctrl+D exits the focused pane's
/// shell under the product default (`remain-on-exit = false`, the pane is
/// auto-removed). The window keeps its other panes, so BOTH render
/// clients must stay attached and repaint the survivors — the pane's
/// death is not the session's.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_ctrl_d_in_a_pane_keeps_both_clients_on_the_survivors() {
    let fixture = MuxFixture::new("ctrldpane");
    let _daemon = common::spawn_daemon_auto_remove(&fixture);
    wait_listening(fixture.socket());
    let mut client = par_mux::mux::MuxClient::connect(fixture.socket()).expect("connect");
    client.send("new-session -s att").expect("new-session");
    seed_multi_pane(&mut client, "$0");
    let window = client.send("list-windows -t $0").expect("list-windows")[0]
        .split_whitespace()
        .next()
        .expect("a window")
        .to_string();
    // settle: the fresh panes' shells take commands before the client
    // attaches (QA-007: deadline-bounded, not a fixed sleep).
    wait_shell_ready(&mut client, &fixture, "$0", "multiseed-main");

    let (mut a, a_err) = spawn_attach_render(&fixture, &[]);
    let mut a_all = Vec::new();
    let _ = screen_until(&a, &mut a_all, common::CEILING, shows_multi);
    let (mut b, b_err) = spawn_attach_render(&fixture, &[]);
    let mut b_all = Vec::new();
    let _ = screen_until(&b, &mut b_all, common::CEILING, shows_multi);
    // output settle: collect the trailing redraw burst before draining
    std::thread::sleep(Duration::from_millis(500));
    while client.notifications().try_recv().is_ok() {}

    // Ctrl+D through client A reaches its focused pane's shell at an
    // empty prompt: the shell exits, the daemon reaps and removes it.
    a.to_child.write_all(&[0x04]).expect("Ctrl+D");
    a.to_child.flush().ok();
    assert!(
        saw_pane_exited(&client, common::CEILING),
        "the shell's exit must reach observers as %pane-exited"
    );
    let end = Instant::now() + common::CEILING;
    while pane_count(&mut client, &window) != 2 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        pane_count(&mut client, &window),
        2,
        "the dead pane is removed"
    );

    // Both clients must survive the removal (give the status refresh and
    // reseed time to run their course).
    // negative check: nothing positive to wait on, so the window is fixed
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(
        child_exit(&mut a, Duration::from_millis(200)),
        None,
        "client A must stay attached after its pane's shell exited. stderr: {}",
        a_err.lock().unwrap()
    );
    assert_eq!(
        child_exit(&mut b, Duration::from_millis(200)),
        None,
        "client B must stay attached after a pane's shell exited. stderr: {}",
        b_err.lock().unwrap()
    );
    // The survivors keep painting: a marker typed into a surviving pane
    // reaches both clients' screens.
    let survivor = client
        .send(&format!("list-panes -t {window}"))
        .expect("list-panes")
        .iter()
        .filter_map(|l| l.split_whitespace().next().map(str::to_string))
        .find(|p| p.starts_with('%'))
        .expect("a survivor");
    echo_marker(&mut client, &survivor, "AFTER-EXIT");
    for (host, all, name) in [(&a, &mut a_all, "A"), (&b, &mut b_all, "B")] {
        let shown = screen_until(host, all, common::CEILING, |s| s.contains("AFTER-EXIT"));
        assert!(
            shown.contains("AFTER-EXIT"),
            "client {name} must keep rendering the surviving panes:\n{shown}"
        );
    }
    a.killer.kill().ok();
    b.killer.kill().ok();
}

/// Card 01a13d03, the exit cascade lands up the tree: when the exiting
/// shell is its session's LAST pane, the cascade removes the session, but
/// the workspace keeps a sibling session — so both render clients land on
/// the sibling's active window and repaint it instead of ending.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_ctrl_d_on_a_sessions_last_pane_lands_on_the_sibling_session() {
    let fixture = MuxFixture::new("ctrldlast");
    let _daemon = common::spawn_daemon_auto_remove(&fixture);
    wait_listening(fixture.socket());
    let mut client = par_mux::mux::MuxClient::connect(fixture.socket()).expect("connect");
    client.send("new-session -s att").expect("new-session");
    // A second session in the same workspace: the landing site once the
    // shown session cascades away.
    let pane = session_first_pane(&mut client, "$0");
    client.send("new-session -s other").expect("second session");
    let sibling = session_first_pane(&mut client, "$1");
    // settle: the fresh panes' shells take commands before the client
    // attaches (QA-007: deadline-bounded, not a fixed sleep).
    wait_shell_ready(&mut client, &fixture, "$0", "cascade-main");
    wait_shell_ready(&mut client, &fixture, "$1", "cascade-other");

    let (mut a, a_err) = spawn_attach_render(&fixture, &["-t", &pane]);
    expect_output(
        &a,
        b"\x1b[?1002h",
        Duration::from_secs(10),
        "render client enabled host mouse reporting",
    );
    let (mut b, b_err) = spawn_attach_render(&fixture, &["-t", &pane]);
    expect_output(
        &b,
        b"\x1b[?1002h",
        Duration::from_secs(10),
        "render client enabled host mouse reporting",
    );
    // output settle: collect the trailing redraw burst before draining
    std::thread::sleep(Duration::from_millis(800));
    while client.notifications().try_recv().is_ok() {}

    a.to_child.write_all(&[0x04]).expect("Ctrl+D");
    a.to_child.flush().ok();
    assert!(
        saw_pane_exited(&client, common::CEILING),
        "the shell's exit must reach observers as %pane-exited"
    );
    let end = Instant::now() + common::CEILING;
    while client
        .send("list-sessions")
        .expect("list-sessions")
        .iter()
        .any(|l| l.contains("$0:"))
    {
        assert!(
            Instant::now() < end,
            "the emptied session must cascade away"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    // negative check: nothing positive to wait on, so the window is fixed
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(
        child_exit(&mut a, Duration::from_millis(200)),
        None,
        "client A must land on the sibling session, not end. stderr: {}",
        a_err.lock().unwrap()
    );
    assert_eq!(
        child_exit(&mut b, Duration::from_millis(200)),
        None,
        "client B must land on the sibling session, not end. stderr: {}",
        b_err.lock().unwrap()
    );
    // Both repaint the sibling session's window.
    echo_marker(&mut client, &sibling, "LANDED-SIBLING");
    for (host, name) in [(&a, "A"), (&b, "B")] {
        let mut all = Vec::new();
        let shown = screen_until(host, &mut all, common::CEILING, |s| {
            s.contains("LANDED-SIBLING")
        });
        assert!(
            shown.contains("LANDED-SIBLING"),
            "client {name} must land on the sibling session's window:\n{shown}"
        );
    }
    a.killer.kill().ok();
    b.killer.kill().ok();
}

/// Paul's rule at the client rung (2026-10-18): Ctrl+D exits the ONLY
/// pane of the only workspace under auto-remove, the full cascade takes
/// the pane, its session, and its workspace, and with nothing left to
/// show the daemon exits after its exit-when-empty grace — so the render
/// client ends instead of holding a dead pane. The keep-one-tab hold is
/// the `set-workspace-respawn` opt-in now.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_ctrl_d_on_the_workspaces_last_pane_cascades_and_ends() {
    let fixture = MuxFixture::new("ctrldkeep");
    let _daemon = common::spawn_daemon_auto_remove(&fixture);
    wait_listening(fixture.socket());
    let mut client = par_mux::mux::MuxClient::connect(fixture.socket()).expect("connect");
    client.send("new-session -s att").expect("new-session");
    // settle: the fresh pane's shell takes commands before the client
    // attaches (QA-007: deadline-bounded, not a fixed sleep).
    wait_shell_ready(&mut client, &fixture, "$0", "ctrldkeep-att");

    let (mut a, a_err) = spawn_attach_render(&fixture, &[]);
    expect_output(
        &a,
        b"\x1b[?1002h",
        Duration::from_secs(10),
        "render client enabled host mouse reporting",
    );
    // output settle: collect the trailing redraw burst before draining
    std::thread::sleep(Duration::from_millis(800));
    while client.notifications().try_recv().is_ok() {}

    a.to_child.write_all(&[0x04]).expect("Ctrl+D");
    a.to_child.flush().ok();
    assert!(
        saw_pane_exited(&client, common::CEILING),
        "the shell's exit must reach observers as %pane-exited"
    );
    // The cascade empties the tree; the daemon exits after its
    // exit-when-empty grace (connected client or not) and the client ends
    // with it.
    child_exit(&mut a, common::CEILING).unwrap_or_else(|| {
        panic!(
            "the client ends when the emptied daemon exits. stderr: {}",
            a_err.lock().unwrap()
        )
    });
    let deadline = std::time::Instant::now() + common::CEILING;
    loop {
        if par_mux::mux::MuxClient::connect(fixture.socket()).is_err() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the daemon is gone after the grace"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    a.killer.kill().ok();
}

/// Card 01a13d03, the workspace rung of the landing walk: an external
/// `kill-workspace` of the SHOWN workspace leaves another workspace, so the
/// render client lands on the daemon's active workspace's window and
/// repaints it instead of ending (the cached workspace is gone, so the walk
/// falls through to the daemon's active one).
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_kill_of_the_shown_workspace_lands_on_the_surviving_one() {
    let fixture = MuxFixture::new("killshownws");
    let _daemon = common::spawn_daemon_auto_remove(&fixture);
    wait_listening(fixture.socket());
    let mut client = par_mux::mux::MuxClient::connect(fixture.socket()).expect("connect");
    client.send("new-session -s att").expect("new-session");
    let shown_pane = session_first_pane(&mut client, "$0");
    let shown_ws = client
        .send("list-workspaces")
        .expect("list-workspaces")
        .first()
        .and_then(|l| l.split(':').next())
        .expect("the first workspace")
        .to_string();
    // A second workspace (with its own first session), then select the
    // first again so the client attaches to it.
    let other_ws = client
        .send("new-workspace -n other")
        .expect("new-workspace")
        .first()
        .expect("workspace id")
        .trim()
        .to_string();
    let other_session = client
        .send(&format!("list-sessions -t {other_ws}"))
        .expect("list-sessions")
        .iter()
        .find_map(|l| {
            l.rfind('$')
                .map(|i| l[i..].split(':').next().unwrap_or("").to_string())
        })
        .expect("the other workspace's session");
    let survivor = session_first_pane(&mut client, &other_session);
    client
        .send(&format!("select-workspace -t {shown_ws}"))
        .expect("select-workspace");
    echo_marker(&mut client, &shown_pane, "SHOWN-WORKSPACE");
    common::wait_daemon(
        fixture.socket(),
        &format!("capture-pane -t {shown_pane}"),
        |s| s.contains("SHOWN-WORKSPACE"),
        Duration::from_secs(10),
        "the shown pane printed its marker",
    );

    let (mut a, _a_err) = spawn_attach_render(&fixture, &["-t", &shown_pane]);
    // Paint barrier: the kill must hit the workspace the client SHOWS.
    // The mouse-mode enable is written before the seed even resolves
    // the target, and a kill that beats the resolution is an unknown
    // explicit target — an attach error by contract, not a landing.
    let mut all = Vec::new();
    let painted = screen_until(&a, &mut all, common::CEILING, |s| {
        s.contains("SHOWN-WORKSPACE")
    });
    assert!(
        painted.contains("SHOWN-WORKSPACE"),
        "the client painted the shown workspace before the kill:\n{painted}"
    );
    // output settle: collect the trailing redraw burst before draining
    std::thread::sleep(Duration::from_millis(800));
    while a.output_rx.try_recv().is_ok() {}

    let killed = client
        .send_checked(&format!("kill-workspace -t {shown_ws}"))
        .expect("kill-workspace");
    assert!(killed.ok, "kill-workspace succeeds: {:?}", killed.body);

    // negative check: nothing positive to wait on, so the window is fixed
    std::thread::sleep(Duration::from_secs(2));
    if let Some(code) = child_exit(&mut a, Duration::from_millis(200)) {
        // The client's own error line rides the pty stream, not stderr.
        let mut tail = Vec::new();
        while let Ok(bytes) = a.output_rx.recv_timeout(Duration::from_millis(300)) {
            tail.extend_from_slice(&bytes);
        }
        panic!(
            "the client must land on the surviving workspace, not end (exit {code}): {:?}",
            String::from_utf8_lossy(&tail)
        );
    }
    echo_marker(&mut client, &survivor, "LANDED-WORKSPACE");
    let mut all = Vec::new();
    let shown = screen_until(&a, &mut all, common::CEILING, |s| {
        s.contains("LANDED-WORKSPACE")
    });
    assert!(
        shown.contains("LANDED-WORKSPACE"),
        "the client must repaint the surviving workspace's window:\n{shown}"
    );
    a.killer.kill().ok();
}

/// Card 01a13d03, the all-gone boundary: an explicit `kill-workspace` of
/// the daemon's only workspace leaves nothing to land on, so the render
/// client ends cleanly. It must end well inside the daemon's 5 s
/// exit-when-empty grace — the daemon still serving proves the end came
/// from the client's own landing walk, not the broadcast `%exit`.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_kill_workspace_of_the_only_workspace_ends_the_client() {
    let fixture = MuxFixture::new("killallws");
    let _daemon = common::spawn_daemon_auto_remove(&fixture);
    wait_listening(fixture.socket());
    let mut client = par_mux::mux::MuxClient::connect(fixture.socket()).expect("connect");
    client.send("new-session -s att").expect("new-session");
    // settle: the fresh pane's shell takes commands before the client
    // attaches (QA-007: deadline-bounded, not a fixed sleep).
    wait_shell_ready(&mut client, &fixture, "$0", "killallws-att");

    let (mut a, a_err) = spawn_attach_render(&fixture, &[]);
    expect_output(
        &a,
        b"\x1b[?1002h",
        Duration::from_secs(10),
        "render client enabled host mouse reporting",
    );
    // output settle: collect the trailing redraw burst
    std::thread::sleep(Duration::from_millis(800));

    let workspace = client
        .send("list-workspaces")
        .expect("list-workspaces")
        .first()
        .and_then(|l| l.split(':').next())
        .expect("one workspace")
        .to_string();
    let killed = client
        .send_checked(&format!("kill-workspace -t {workspace}"))
        .expect("kill-workspace");
    assert!(killed.ok, "kill-workspace succeeds: {:?}", killed.body);
    assert_eq!(
        child_exit(&mut a, common::CEILING),
        Some(0),
        "the client must end cleanly when nothing is left to show. stderr: {}",
        a_err.lock().unwrap()
    );
    assert!(
        client.send("list-workspaces").is_ok(),
        "the daemon still serves: the client ended on its own landing walk"
    );
}

/// Card 01a11c3a, the multi-tab shape: Ctrl+D exits the ONLY pane of the
/// shown window, so the daemon closes that window — but the session keeps
/// its other window. tmux semantics: both clients stay attached and land
/// on the session's surviving window instead of ending the view.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_ctrl_d_closing_a_tab_keeps_both_clients_in_the_session() {
    let fixture = MuxFixture::new("ctrldtab");
    let _daemon = common::spawn_daemon_auto_remove(&fixture);
    wait_listening(fixture.socket());
    let mut client = par_mux::mux::MuxClient::connect(fixture.socket()).expect("connect");
    client.send("new-session -s att").expect("new-session");
    let first = session_first_pane(&mut client, "$0");
    echo_marker(&mut client, &first, "KEEP-TAB");
    // A second, single-pane window — selected, so both clients show it.
    let doomed_window = client
        .send("new-window -t $0")
        .expect("new-window")
        .first()
        .expect("window id")
        .trim()
        .to_string();
    client
        .send(&format!("select-window -t {doomed_window}"))
        .expect("select-window");
    // settle: the fresh panes' shells take commands before the client
    // attaches (QA-007: deadline-bounded, not a fixed sleep).
    wait_shell_ready(&mut client, &fixture, &doomed_window, "killwin-doomed");

    let (mut a, a_err) = spawn_attach_render(&fixture, &[]);
    expect_output(
        &a,
        b"\x1b[?1002h",
        Duration::from_secs(10),
        "render client enabled host mouse reporting",
    );
    let (mut b, b_err) = spawn_attach_render(&fixture, &[]);
    expect_output(
        &b,
        b"\x1b[?1002h",
        Duration::from_secs(10),
        "render client enabled host mouse reporting",
    );
    // output settle: collect the trailing redraw burst before draining
    std::thread::sleep(Duration::from_millis(800));
    while a.output_rx.try_recv().is_ok() {}
    while b.output_rx.try_recv().is_ok() {}
    while client.notifications().try_recv().is_ok() {}

    a.to_child.write_all(&[0x04]).expect("Ctrl+D");
    a.to_child.flush().ok();
    assert!(
        saw_pane_exited(&client, common::CEILING),
        "the shell's exit must reach observers as %pane-exited"
    );
    let end = Instant::now() + common::CEILING;
    loop {
        let windows = client.send("list-windows -t $0").expect("list-windows");
        if !windows.iter().any(|l| l.starts_with(&doomed_window)) {
            assert_eq!(
                windows.len(),
                1,
                "the session keeps one window: {windows:?}"
            );
            break;
        }
        assert!(Instant::now() < end, "the emptied window must close");
        std::thread::sleep(Duration::from_millis(50));
    }

    // negative check: nothing positive to wait on, so the window is fixed
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(
        child_exit(&mut a, Duration::from_millis(200)),
        None,
        "client A must stay attached when its tab closed but the session lives. stderr: {}",
        a_err.lock().unwrap()
    );
    assert_eq!(
        child_exit(&mut b, Duration::from_millis(200)),
        None,
        "client B must stay attached when the shown tab closed but the session lives. stderr: {}",
        b_err.lock().unwrap()
    );
    // Both land on the surviving window and repaint it.
    echo_marker(&mut client, &first, "LANDED-TAB");
    for (host, name) in [(&a, "A"), (&b, "B")] {
        let mut all = Vec::new();
        let shown = screen_until(host, &mut all, common::CEILING, |s| {
            s.contains("LANDED-TAB")
        });
        assert!(
            shown.contains("LANDED-TAB"),
            "client {name} must land on the session's surviving window:\n{shown}"
        );
    }
    a.killer.kill().ok();
    b.killer.kill().ok();
}

/// The live pane-clipboard bridge: a pane program's OSC 52 write that
/// arrives WHILE a render client is attached and viewing the pane must
/// reach the host stdout as the same wire form the yank writes. Card
/// 01a1938df1 diagnosis: the composed stack (par-term tab -> attach TUI
/// -> daemon pane) reported selections and pane copies dying silently,
/// so the attach's own leg gets a live pin — a break in the composed
/// stack is then attributable to the outer hops.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_live_pane_osc52_write_reaches_the_host_stdout() {
    let fixture = MuxFixture::new("clipbridge");
    let probe_path = fixture.dir().join("clip-probe.bin");
    std::fs::write(&probe_path, b"\x1b]52;c;cGFyLW11eC1wcm9iZQ==\x1b\\").expect("write probe");
    let _daemon = common::spawn_daemon(&fixture);
    wait_listening(fixture.socket());
    let mut client = par_mux::mux::MuxClient::connect(fixture.socket()).expect("connect");
    common::send(
        &mut client,
        &format!(
            "new-session -s clip 'sh -c \"sleep 3; cat {}; exec sleep 300\"'",
            probe_path.display()
        ),
    )
    .expect("session");
    std::thread::sleep(Duration::from_millis(600));

    let (mut host, _stderr) = spawn_attach_render(&fixture, &[]);
    let got = expect_output(
        &host,
        b"cGFyLW11eC1wcm9iZQ==",
        Duration::from_secs(20),
        "awaiting cGFyLW11eC1wcm9iZQ",
    );
    host.killer.kill().ok();
    assert!(
        got.windows(20).any(|w| w == b"cGFyLW11eC1wcm9iZQ=="),
        "the live pane copy must bridge to the host stdout: {:?}",
        String::from_utf8_lossy(&got)
    );
}

/// Every byte the client wrote so far, draining the reader channel.
#[cfg(unix)]
fn drain_host(host: &AttachHost) -> Vec<u8> {
    let mut all = Vec::new();
    while let Ok(bytes) = host.output_rx.try_recv() {
        all.extend_from_slice(&bytes);
    }
    all
}

/// Poll the daemon until `query`'s reply satisfies `met`, or the deadline
/// passes (then the last reply is returned for the assertion message).
#[cfg(unix)]
fn poll_reply(
    client: &mut par_mux::mux::MuxClient,
    query: &str,
    met: impl Fn(&[String]) -> bool,
) -> Vec<String> {
    let end = Instant::now() + common::CEILING;
    loop {
        let reply = client.send(query).unwrap_or_default();
        if met(&reply) || Instant::now() > end {
            return reply;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Promote (prefix `!`) in render mode, through the real daemon: a pane
/// carrying a user title becomes a new tab named after it with no prompt
/// (the view lands on the tab), and a pane with no title opens the
/// `promote to tab` prompt — nothing breaks before the commit — whose
/// commit names the tab. The `#{pane_user_title}` lookup and
/// `break-pane -n` ride the real wire grammar here, where the scripted
/// render suites pin the client's own sequencing. The first pane is the
/// named one and is also the daemon-active pane the `-t %0` target names.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_promote_names_the_tab_after_the_pane_or_asks() {
    let (fixture, _daemon, mut client) = fixture_with_session("promote");
    wait_shell_ready(&mut client, &fixture, "$0", "promote");
    common::send(&mut client, "split-window -t %0").expect("split");
    common::send(&mut client, "select-pane -t %0 -T 'build tool'").expect("name the pane");
    let (mut host, stderr) = spawn_attach_render(&fixture, &["-t", "%0"]);
    expect_output(
        &host,
        b"\x1b[?1002h",
        Duration::from_secs(10),
        "render client up (mouse reporting enabled)",
    );
    // The pane's own border label proves the window is seeded; the
    // settle collects the seed's trailing repaint burst.
    let mut got = expect_output(
        &host,
        b"build tool",
        Duration::from_secs(10),
        "awaiting build tool",
    );
    screen_stable(
        &host,
        &mut got,
        Duration::from_millis(500),
        Duration::from_secs(10),
    );
    let _ = drain_host(&host);

    // A named pane: no prompt — the tab takes the pane's title, and the
    // landing selects it daemon-side.
    host.to_child.write_all(&[0x02, b'!']).expect("prefix !");
    host.to_child.flush().ok();
    let windows = poll_reply(&mut client, "list-windows -t $0", |rows| {
        rows.iter().any(|row| row.contains("* build tool"))
    });
    let promoted = windows
        .iter()
        .find(|row| row.contains("* build tool"))
        .and_then(|row| row.split_whitespace().next())
        .map(str::to_string);
    if promoted.is_none() {
        let shown = drain_host(&host);
        let (grid, _) = reconstructed_screen(&shown, 24, 80);
        panic!(
            "a named pane promotes to a tab named after it, landed on. windows: {windows:?}\n{}\nstderr: {}",
            grid.join("\n"),
            stderr.lock().unwrap()
        );
    }
    let promoted = promoted.expect("checked above");
    let panes = common::send(&mut client, &format!("list-panes -t {promoted}"))
        .expect("list-panes")
        .join("\n");
    assert!(
        panes.starts_with("%0 ") && panes.lines().count() == 1,
        "the promoted tab holds the named pane alone: {panes:?}"
    );
    std::thread::sleep(Duration::from_millis(400));
    let shown = drain_host(&host);
    assert!(
        !shown.windows(15).any(|w| w == b" promote to tab "),
        "a named pane promotes without the prompt: {:?}",
        String::from_utf8_lossy(&shown)
    );
    let (grid, _) = reconstructed_screen(&shown, 24, 80);
    assert!(
        grid.iter().take(2).any(|row| row.contains("build tool")),
        "the tab strip names the promoted tab:\n{}\nstderr: {}",
        grid.join("\n"),
        stderr.lock().unwrap()
    );

    // An unnamed pane: a split of the promoted tab (its fresh pane has no
    // title) opens the prompt, and only the commit breaks the pane out.
    host.to_child.write_all(&[0x02, b'"']).expect("split down");
    host.to_child.flush().ok();
    let split = poll_reply(&mut client, &format!("list-panes -t {promoted}"), |rows| {
        rows.iter().filter(|row| row.starts_with('%')).count() == 2
    });
    assert_eq!(
        split.iter().filter(|row| row.starts_with('%')).count(),
        2,
        "the split lands in the promoted tab: {split:?}"
    );
    std::thread::sleep(Duration::from_millis(400));
    let _ = drain_host(&host);
    host.to_child.write_all(&[0x02, b'!']).expect("prefix !");
    host.to_child.flush().ok();
    expect_output(
        &host,
        b" promote to tab ",
        Duration::from_secs(10),
        "awaiting promote to tab",
    );
    let before = common::send(&mut client, "list-windows -t $0")
        .expect("list-windows")
        .join("\n");
    assert_eq!(
        before.lines().count(),
        2,
        "nothing breaks before the commit: {before:?}"
    );
    // ^C clears the seed, the name replaces it, Enter commits.
    host.to_child
        .write_all(b"\x03solo\r")
        .expect("type the tab name");
    host.to_child.flush().ok();
    let windows = poll_reply(&mut client, "list-windows -t $0", |rows| {
        rows.iter().any(|row| row.contains("* solo"))
    });
    let solo = windows
        .iter()
        .find(|row| row.contains("* solo"))
        .and_then(|row| row.split_whitespace().next())
        .map(str::to_string);
    assert!(
        solo.is_some(),
        "the commit promotes the pane under the typed name, landed on. windows: {windows:?} stderr: {}",
        stderr.lock().unwrap()
    );
    let panes = common::send(
        &mut client,
        &format!("list-panes -t {}", solo.expect("checked")),
    )
    .expect("list-panes")
    .join("\n");
    assert!(
        panes.starts_with("%2 ") && panes.lines().count() == 1,
        "the typed tab holds the unnamed pane alone: {panes:?}"
    );
    host.killer.kill().ok();
}

/// A fresh render attach with `-t %N` shows THAT pane focused, through the
/// real daemon: the second pane is the named one while the daemon's active
/// pane is the first, so promote names the tab after `%1` without a prompt
/// only when the renderer's focus is the targeted pane (an unnamed `%0`
/// would open the `promote to tab` prompt instead).
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_fresh_attach_focuses_the_targeted_pane() {
    let (fixture, _daemon, mut client) = fixture_with_session("freshfocus");
    wait_shell_ready(&mut client, &fixture, "$0", "freshfocus");
    common::send(&mut client, "split-window -t %0").expect("split");
    common::send(&mut client, "select-pane -t %1 -T 'second tool'").expect("name the pane");
    common::send(&mut client, "select-pane -t %0").expect("daemon-active pane is the first");
    let (mut host, stderr) = spawn_attach_render(&fixture, &["-t", "%1"]);
    expect_output(
        &host,
        b"\x1b[?1002h",
        Duration::from_secs(10),
        "render client up (mouse reporting enabled)",
    );
    let mut got = expect_output(
        &host,
        b"second tool",
        Duration::from_secs(10),
        "awaiting second tool",
    );
    screen_stable(
        &host,
        &mut got,
        Duration::from_millis(500),
        Duration::from_secs(10),
    );
    let _ = drain_host(&host);

    host.to_child.write_all(&[0x02, b'!']).expect("prefix !");
    host.to_child.flush().ok();
    let windows = poll_reply(&mut client, "list-windows -t $0", |rows| {
        rows.iter().any(|row| row.contains("* second tool"))
    });
    let promoted = windows
        .iter()
        .find(|row| row.contains("* second tool"))
        .and_then(|row| row.split_whitespace().next())
        .map(str::to_string);
    assert!(
        promoted.is_some(),
        "promote acted on the targeted pane %1. windows: {windows:?} stderr: {}",
        stderr.lock().unwrap()
    );
    let panes = common::send(
        &mut client,
        &format!("list-panes -t {}", promoted.expect("checked")),
    )
    .expect("list-panes")
    .join("\n");
    assert!(
        panes.starts_with("%1 ") && panes.lines().count() == 1,
        "the promoted tab holds the targeted pane alone: {panes:?}"
    );
    host.killer.kill().ok();
}

/// The taken-name rule through the real daemon: a tab of the shown
/// session already shows the focused pane's name, so promote opens the
/// `promote to tab` prompt prefilled with it instead of a second tab with
/// one label. Enter on the prefilled name is refused — the flash names
/// the collision and the tree is unchanged — and a different name
/// commits. The first pane is the promoted one because a fresh attach
/// focuses the window's first pane.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_promote_asks_when_a_tab_already_shows_the_panes_name() {
    let (fixture, _daemon, mut client) = fixture_with_session("promotetaken");
    wait_shell_ready(&mut client, &fixture, "$0", "promotetaken");
    common::send(&mut client, "rename-window -t @0 -n main").expect("name the first tab");
    common::send(&mut client, "select-pane -t %0 -T build").expect("title its pane");
    common::send(&mut client, "new-window -t @0 -n build").expect("a tab named build");
    let (mut host, stderr) = spawn_attach_render(&fixture, &["-t", "%0"]);
    expect_output(
        &host,
        b"\x1b[?1002h",
        Duration::from_secs(10),
        "render client up (mouse reporting enabled)",
    );
    // The strip shows both tabs once the seed and its trailing repaint
    // burst have settled.
    let mut got = expect_output(&host, b"main", Duration::from_secs(10), "awaiting main");
    screen_stable(
        &host,
        &mut got,
        Duration::from_millis(500),
        Duration::from_secs(10),
    );
    let (grid, _) = reconstructed_screen(&got, 24, 80);
    assert!(
        grid.iter()
            .take(3)
            .any(|row| row.contains("main") && row.contains("build")),
        "the strip shows both tabs:\n{}\nstderr: {}",
        grid.join("\n"),
        stderr.lock().unwrap()
    );
    let _ = drain_host(&host);

    // The chord asks instead of making a twin: the prompt opens with the
    // pane's name, and nothing breaks.
    host.to_child.write_all(&[0x02, b'!']).expect("prefix !");
    host.to_child.flush().ok();
    // The prefill is painted after the prompt's title.
    let shown = expect_output(
        &host,
        b"> build",
        Duration::from_secs(10),
        "awaiting > build",
    );
    let (grid, _) = reconstructed_screen(&shown, 24, 80);
    assert!(
        grid.iter().any(|row| row.contains("> build")),
        "the prompt opens prefilled with the pane's name:\n{}\nstderr: {}",
        grid.join("\n"),
        stderr.lock().unwrap()
    );
    let before = common::send(&mut client, "list-windows -t $0")
        .expect("list-windows")
        .join("\n");
    assert_eq!(
        before.lines().count(),
        2,
        "nothing breaks before a name is committed: {before:?}"
    );

    // Enter on the prefilled name: refused. The flash lasts a second, so
    // it is read from the status row's snapshots.
    host.to_child
        .write_all(b"\r")
        .expect("Enter on the prefilled name");
    host.to_child.flush().ok();
    let refused = expect_output(
        &host,
        b"tab name already in use: build",
        Duration::from_secs(10),
        "awaiting tab name already in use: build",
    );
    let (_, ever) = reconstructed_screen(&refused, 24, 80);
    assert!(
        ever.iter().any(|snaps| snaps
            .iter()
            .any(|row| row.contains("tab name already in use: build"))),
        "the refusal flashes the collision:\n{}\nstderr: {}",
        String::from_utf8_lossy(&refused),
        stderr.lock().unwrap()
    );
    std::thread::sleep(Duration::from_millis(400));
    let after = common::send(&mut client, "list-windows -t $0")
        .expect("list-windows")
        .join("\n");
    assert_eq!(after, before, "a refused commit changes nothing: {after:?}");

    // ^C clears the refused name, a different one replaces it, Enter
    // commits — the prompt was still up.
    host.to_child
        .write_all(b"\x03build 2\r")
        .expect("type a free name");
    host.to_child.flush().ok();
    let windows = poll_reply(&mut client, "list-windows -t $0", |rows| {
        rows.iter().any(|row| row.contains("* build 2"))
    });
    let promoted = windows
        .iter()
        .find(|row| row.contains("* build 2"))
        .and_then(|row| row.split_whitespace().next())
        .map(str::to_string);
    assert!(
        promoted.is_some(),
        "the commit promotes the pane under the free name, landed on. windows: {windows:?} stderr: {}",
        stderr.lock().unwrap()
    );
    let panes = common::send(
        &mut client,
        &format!("list-panes -t {}", promoted.expect("checked")),
    )
    .expect("list-panes")
    .join("\n");
    assert!(
        panes.starts_with("%0 ") && panes.lines().count() == 1,
        "the committed tab holds the pane alone: {panes:?}"
    );
    assert_eq!(
        windows
            .iter()
            // The row is `@N <marker> <name>`: the name is the remainder.
            .filter(|row| row.splitn(3, ' ').nth(2) == Some("build"))
            .count(),
        1,
        "exactly one tab is named build: {windows:?}"
    );
    host.killer.kill().ok();
}

/// `attach -t <window name>` in render mode, through the real daemon: the
/// client resolves the name to its window id — the token the seed matches
/// `%layout-change` against — and shows that tab alone. The name used to
/// ride through as the window token, so every attach by window name
/// exited 1 with "no %layout-change for <name> — the daemon predates
/// layout broadcast".
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_attach_by_window_name_shows_that_tab() {
    let (fixture, _daemon, mut client) = fixture_with_session("windownamed");
    wait_shell_ready(&mut client, &fixture, "$0", "windownamed-base");
    common::send(&mut client, "new-window -t $0 -n solo").expect("the tab to attach to by name");
    wait_shell_ready(&mut client, &fixture, "solo", "windownamed-solo");

    let (mut host, _stderr) = spawn_attach_render(&fixture, &["-t", "solo"]);
    expect_output(
        &host,
        b"\x1b[?1002h",
        Duration::from_secs(10),
        "render client up (mouse reporting enabled)",
    );
    let mut got = expect_output(
        &host,
        b"windownamed-solo-READY",
        Duration::from_secs(10),
        "awaiting windownamed-solo-READY",
    );
    let (grid, _) = reconstructed_screen(&got, 24, 80);
    assert!(
        grid.iter()
            .any(|row| row.contains("windownamed-solo-READY")),
        "the named tab's pane is shown:\n{}\noutput: {}",
        grid.join("\n"),
        String::from_utf8_lossy(&got)
    );
    screen_stable(
        &host,
        &mut got,
        Duration::from_millis(500),
        Duration::from_secs(10),
    );
    let (grid, _) = reconstructed_screen(&got, 24, 80);
    assert!(
        grid.iter()
            .all(|row| !row.contains("windownamed-base-READY")),
        "only the named tab is shown:\n{}",
        grid.join("\n")
    );
    host.killer.kill().ok();
}

/// A window name two tabs hold refuses the render attach and names both
/// tabs — never a silent pick. The refusal rides the output stream (the
/// harness wires the client's stderr into the PTY).
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_attach_by_a_name_two_tabs_hold_refuses_with_both() {
    let (fixture, _daemon, mut client) = fixture_with_session("windowtwin");
    wait_shell_ready(&mut client, &fixture, "$0", "windowtwin");
    common::send(&mut client, "new-window -t $0 -n twin").expect("the first twin");
    common::send(&mut client, "new-window -t $0 -n twin").expect("the second twin");
    // The row is `@N <marker> <name>`: the name is the remainder.
    let twins: Vec<String> = common::send(&mut client, "list-windows -t $0")
        .expect("list-windows")
        .iter()
        .filter(|row| row.splitn(3, ' ').nth(2) == Some("twin"))
        .filter_map(|row| row.split_whitespace().next())
        .map(str::to_string)
        .collect();
    assert_eq!(twins.len(), 2, "two tabs hold the name: {twins:?}");

    let (mut host, _stderr) = spawn_attach_render(&fixture, &["-t", "twin"]);
    let expected = format!(
        "ambiguous window target: twin (matching: {}, {})",
        twins[0], twins[1]
    );
    let got = expect_output(
        &host,
        expected.as_bytes(),
        Duration::from_secs(10),
        "awaiting expected",
    );
    assert_eq!(
        child_exit(&mut host, common::CEILING),
        Some(1),
        "a name two tabs hold refuses the attach; output: {}",
        String::from_utf8_lossy(&got)
    );
    let text = String::from_utf8_lossy(&got);
    assert!(
        text.contains(&expected),
        "the refusal names both tabs: {text}"
    );
}
