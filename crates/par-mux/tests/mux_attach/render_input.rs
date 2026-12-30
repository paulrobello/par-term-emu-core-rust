//! Render mode input: key re-encoding, mouse and wheel routing, scroll
//! and copy mode, and click repaint framing.

use super::*;

/// Frame coalescing (pump step 9): a click's big pane redraw must land
/// as ONE frame. Before the hold, htop's post-click redraw streamed as
/// dozens of %output chunks, the pump framed a partial state mid-burst
/// and re-framed the rest a millisecond later — two whole-screen frames
/// 1 ms apart, the visible flash-and-repaint of the manual-pass report.
/// PAR_MUX_INPUT_TRACE rides the PTY with the frames; within 400 ms of
/// the click's release at most one frame may exceed 500 cells (htop's
/// periodic 1.5 s meter refresh stays outside the window).
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_click_repaint_coalesces_into_one_frame() {
    use portable_pty::CommandBuilder as PtyCommand;

    if !htop_available() {
        eprintln!("htop not found; skipping");
        return;
    }
    let (fixture, _daemon, mut client) = fixture_with_session("coalesce");
    let panes = client.send("list-panes").expect("list-panes");
    let pane = panes.first().cloned().unwrap_or_default();
    client
        .send(&format!("split-window -t {pane} -h"))
        .expect("split");
    client
        .send(&format!("send-keys -t {pane} htop Enter"))
        .expect("start htop");

    std::fs::write(
        fixture.client_config_path(),
        "[client]\nsidebar-on-launch = false\n",
    )
    .expect("client config");
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            ..Default::default()
        })
        .expect("openpty");
    let mut cmd = PtyCommand::new(env!("CARGO_BIN_EXE_par-mux"));
    cmd.arg("attach");
    cmd.arg("--socket");
    cmd.arg(fixture.socket());
    cmd.arg("--mode");
    cmd.arg("render");
    cmd.env("PAR_MUX_CONFIG", fixture.client_config_path());
    cmd.env("PAR_MUX_INPUT_TRACE", "1");
    let mut child = pair.slave.spawn_command(cmd).expect("spawn attach");
    let mut to_child = pair.master.take_writer().expect("writer");
    let mut from_child = pair.master.try_clone_reader().expect("reader");
    let (tx, rx) = channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match from_child.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    tx.send(buf[..n].to_vec()).ok();
                }
            }
        }
    });
    let drain = |budget: Duration| -> Vec<u8> {
        let mut out = Vec::new();
        let end = Instant::now() + budget;
        while Instant::now() < end {
            match rx.recv_timeout(Duration::from_millis(300)) {
                Ok(c) => out.extend_from_slice(&c),
                Err(_) => break,
            }
        }
        out
    };
    let wait_for = |needle: &[u8], budget: Duration| -> Vec<u8> {
        let mut out = Vec::new();
        let end = Instant::now() + budget;
        while Instant::now() < end {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(c) => {
                    out.extend_from_slice(&c);
                    if out.windows(needle.len()).any(|w| w == needle) {
                        break;
                    }
                }
                // Silence is not the needle: a loaded host leaves gaps
                // longer than one receive slice.
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        out
    };

    // Boot: htop's legend names Setup.
    let _ = wait_for(b"Setup", common::CEILING);
    let _ = drain(Duration::from_millis(500));

    // The legend's Setup cell opens the dialog; the Screens category row
    // is the measured click (host 1-based (4,17) in the 80x24 grid).
    for (col, row, settle) in [(14u16, 22u16, 600u64), (4, 17, 0)] {
        to_child
            .write_all(format!("\x1b[<0;{col};{row}M").as_bytes())
            .expect("press");
        to_child.flush().ok();
        std::thread::sleep(Duration::from_millis(150));
        to_child
            .write_all(format!("\x1b[<0;{col};{row}m").as_bytes())
            .expect("release");
        to_child.flush().ok();
        if settle > 0 {
            let _ = wait_for(b"[Setup]", common::CEILING);
            let _ = drain(Duration::from_millis(500));
        }
    }
    // The release's trace line anchors the window; drain 400 ms of it.
    let _ = wait_for(b"release=true", common::CEILING);
    let window = drain(Duration::from_millis(400));

    let text = String::from_utf8_lossy(&window);
    let big = text
        .lines()
        .filter(|l| l.contains("frame flush"))
        .filter_map(|l| {
            let toks: Vec<&str> = l.split_whitespace().collect();
            toks.iter()
                .position(|t| *t == "flush")
                .and_then(|i| toks.get(i + 1))
                .and_then(|n| n.parse::<usize>().ok())
        })
        .filter(|&cells| cells > 500)
        .count();
    assert!(
        big <= 1,
        "the click's repaint must coalesce into one big frame, saw {big}. window: {text:?}"
    );
    child.kill().ok();
    let _ = child.wait();
}

/// ARC-123: render mode (the default) honors `--prefix`: under
/// `--prefix C-a`, the old prefix `C-b d` does NOT detach (it forwards
/// to the pane), and `C-a d` does, with exit 0. Render mode used to
/// seed `C-b` and ignore the flag.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_prefix_flag_rebinds_the_detach_chord() {
    let (fixture, _daemon, mut client) = fixture_with_session("render-prefix");
    let pane = client
        .send("list-panes")
        .expect("list-panes")
        .join("")
        .split_whitespace()
        .next()
        .expect("a pane")
        .to_string();
    let (mut host, stderr) = spawn_attach_render(&fixture, &["-t", &pane, "--prefix", "C-a"]);
    expect_output(
        &host,
        b"\x1b[?1002h",
        Duration::from_secs(10),
        "render client up (mouse reporting enabled)",
    );

    // The old prefix is an ordinary key now: no detach.
    host.to_child.write_all(&[0x02, b'd']).expect("C-b d");
    host.to_child.flush().ok();
    assert_eq!(
        child_exit(&mut host, Duration::from_millis(1500)),
        None,
        "C-b d must not detach under --prefix C-a. stderr: {}",
        stderr.lock().unwrap()
    );

    host.to_child.write_all(&[0x01, b'd']).expect("C-a d");
    host.to_child.flush().ok();
    assert_eq!(
        child_exit(&mut host, common::CEILING),
        Some(0),
        "C-a d must detach with exit 0. stderr: {}",
        stderr.lock().unwrap()
    );
}

/// Acceptance criterion 1 (render mode, PTY level): the pane's DECCKM
/// state re-encodes arrow keys. The pane's shell enables application
/// cursor keys by emitting DECCKM through `printf`, the render client
/// parses the host arrow key from stdin and re-encodes it against the
/// pane's tracked state, and the pane's `cat -v` prints the received
/// spelling onto its screen — which the daemon's capture-pane verifies.
/// An app reading arrow keys sees `ESC O A` (application) or `ESC [ A`
/// (normal), not whatever the host terminal sent.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_arrow_keys_reencode_per_the_panes_decckm() {
    let (fixture, _daemon, mut client) = fixture_with_session("renderkeys");
    let pane = client
        .send("list-panes")
        .expect("list-panes")
        .join("")
        .split_whitespace()
        .next()
        .expect("a pane")
        .to_string();

    // The pane: enable DECCKM, then echo every received byte visibly.
    // `cat -v` shows ESC as `^[`.
    client
        .send(&format!(
            "send-keys -t {pane} -l 'printf \"\\033[?1hCKM%sON\\n\" -; cat -v'"
        ))
        .expect("start key reader");
    client
        .send(&format!("send-keys -t {pane} Enter"))
        .expect("enter");
    // Wait for the pane to print its DECCKM (the marker printf assembles
    // follows it, so the shell's echo never matches) so the replay
    // carries it before the client mirrors the pane — a fixed sleep raced
    // a slow shell prompt under full-gate load.
    let deadline = Instant::now() + common::CEILING;
    loop {
        let body = client
            .send(&format!("capture-pane -t {pane}"))
            .expect("capture")
            .join("\n");
        if body.contains("CKM-ON") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the pane never ran the DECCKM printf: {body:?}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    let (mut host, stderr) = spawn_attach_render(&fixture, &["-t", &pane]);
    // Settle: the renderer painted the pane's marker, so its emulator
    // consumed the DECCKM before it. Then send an Up arrow (the
    // harness's stdin is the client's host stdin).
    let deadline = Instant::now() + common::CEILING;
    let mut painted: Vec<u8> = Vec::new();
    while !plain_text(&painted).contains("CKM-ON") {
        assert!(
            Instant::now() < deadline,
            "the render client never painted the pane's marker: {:?}\nstderr: {}",
            plain_text(&painted),
            stderr.lock().unwrap()
        );
        painted.extend(wait_for_output(&host, b"", Duration::from_millis(100)));
    }
    host.to_child.write_all(b"\x1b[A").expect("arrow up");
    host.to_child.flush().ok();

    // `ESC O A` prints as `^[OA` under `cat -v`. The authority is the
    // pane itself: poll its capture for the SS3 spelling.
    let deadline = Instant::now() + common::CEILING;
    let body = loop {
        let body = client
            .send(&format!("capture-pane -t {pane}"))
            .expect("capture")
            .join("\n");
        if body.contains("^[OA") || body.contains("^[[A") || Instant::now() >= deadline {
            break body;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(
        body.contains("^[OA"),
        "the pane must receive the application-cursor spelling ESC O A for Up \
         (DECCKM on): {body:?}\nstderr: {}",
        stderr.lock().unwrap()
    );
    assert!(
        !body.contains("0;11;6"),
        "sanity: no stray mouse SGR reached the pane: {body:?}"
    );
    host.killer.kill().ok();
}

/// The report that only Backspace worked for claude panes: forward
/// delete must reach the pane as `ESC [ 3 ~`. The pane's `cat -v`
/// prints the received spelling — the pane is the authority.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_forward_delete_reaches_the_pane() {
    let (fixture, _daemon, mut client) = fixture_with_session("fwdel");
    let pane = client
        .send("list-panes")
        .expect("list-panes")
        .join("")
        .split_whitespace()
        .next()
        .expect("a pane")
        .to_string();

    // The pane: print the marker, then echo every received byte
    // visibly (`cat -v` shows ESC as `^[`).
    client
        .send(&format!(
            "send-keys -t {pane} -l 'printf \"DEL%sREADY\\n\" -; cat -v'"
        ))
        .expect("start key reader");
    client
        .send(&format!("send-keys -t {pane} Enter"))
        .expect("enter");
    let deadline = Instant::now() + common::CEILING;
    loop {
        let body = client
            .send(&format!("capture-pane -t {pane}"))
            .expect("capture")
            .join("\n");
        if body.contains("DEL-READY") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the pane never ran the marker printf: {body:?}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    let (mut host, stderr) = spawn_attach_render(&fixture, &["-t", &pane]);
    let deadline = Instant::now() + common::CEILING;
    let mut painted: Vec<u8> = Vec::new();
    while !plain_text(&painted).contains("DEL-READY") {
        assert!(
            Instant::now() < deadline,
            "the render client never painted the pane's marker: {:?}\nstderr: {}",
            plain_text(&painted),
            stderr.lock().unwrap()
        );
        painted.extend(wait_for_output(&host, b"", Duration::from_millis(100)));
    }
    // The two spellings a host terminal sends for forward delete: the
    // xterm tilde form and the kitty-protocol CSI-u form.
    host.to_child.write_all(b"\x1b[3~").expect("tilde delete");
    host.to_child
        .write_all(b"\x1b[57426u")
        .expect("csi-u delete");
    host.to_child.flush().ok();

    let deadline = Instant::now() + common::CEILING;
    let body = loop {
        let body = client
            .send(&format!("capture-pane -t {pane}"))
            .expect("capture")
            .join("\n");
        if body.contains("^[[3~") || Instant::now() >= deadline {
            break body;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(
        body.contains("^[[3~"),
        "the pane must receive forward delete as ESC [ 3 ~: {body:?}\nstderr: {}",
        stderr.lock().unwrap()
    );

    // The claude scenario: the pane app pushes the kitty keyboard
    // flags (disambiguate). The spec's functional-key table keeps the
    // tilde spelling in kitty mode too (57414..57427 are keypad
    // codes, and a real Claude Code pane ignores them), so the
    // pane must still receive `ESC [ 3 ~`. The printf first clears the
    // screen so stage 1's output cannot satisfy the later capture, making
    // the assertion non-vacuous. `cat -v` owns the pane's stdin, so
    // interrupt it first to get the shell back before typing the printf.
    client
        .send(&format!("send-keys -t {pane} C-c"))
        .expect("stop cat");
    // Input sent before the shell has the terminal back can be lost. Its
    // prompt, whatever it says, follows the echoed ^C.
    common::wait_daemon(
        fixture.socket(),
        &format!("capture-pane -t {pane}"),
        |screen: &str| {
            // The reply's `%end` line is framing, not pane output.
            screen.rsplit_once("^C").is_some_and(|(_, after)| {
                after
                    .lines()
                    .any(|line| !line.starts_with("%end ") && !line.trim().is_empty())
            })
        },
        Duration::from_secs(10),
        "the shell prompts again after ^C",
    );
    client
        .send(&format!(
            "send-keys -t {pane} -l 'printf \"\\033[2J\\033[H\\033[>1uKITTY%sON\\n\" -; cat -v'"
        ))
        .expect("push kitty flags");
    client
        .send(&format!("send-keys -t {pane} Enter"))
        .expect("enter");
    let deadline = Instant::now() + common::CEILING;
    loop {
        let body = client
            .send(&format!("capture-pane -t {pane}"))
            .expect("capture")
            .join("\n");
        if body.contains("KITTY-ON") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the pane never pushed the kitty flags: {body:?}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    host.to_child.write_all(b"\x1b[3~").expect("delete again");
    host.to_child.flush().ok();
    let deadline = Instant::now() + common::CEILING;
    let body = loop {
        let body = client
            .send(&format!("capture-pane -t {pane}"))
            .expect("capture")
            .join("\n");
        if body.contains("^[[3~") || Instant::now() >= deadline {
            break body;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(
        body.contains("^[[3~"),
        "under pushed kitty flags the pane must still receive the tilde delete \
         per the spec's functional-key table: {body:?}\nstderr: {}",
        stderr.lock().unwrap()
    );
    assert!(
        !body.contains("57426"),
        "the PUA spelling CSI 57426u (KP_DELETE) must never reach the pane: \
         real Claude Code ignores it: {body:?}\nstderr: {}",
        stderr.lock().unwrap()
    );
    host.killer.kill().ok();
}

/// Acceptance criterion 3 (render mode, PTY level): the wheel scrolls the
/// CLIENT's scrollback when the pane does not own mouse mode — the
/// renderer repaints the pane rect from its scrollback, and the pane
/// itself receives nothing.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_wheel_scrolls_client_scrollback_without_mouse_mode() {
    let (fixture, _daemon, mut client) = fixture_with_session("wheelscroll");
    let pane = client
        .send("list-panes")
        .expect("list-panes")
        .join("")
        .split_whitespace()
        .next()
        .expect("a pane")
        .to_string();
    // Fill the pane's history: 40 numbered lines through the 24-row pane.
    client
        .send(&format!(
            "send-keys -t {pane} -l 'for i in $(seq 1 40); do echo HISTLINE-$i; done'"
        ))
        .expect("fill");
    client
        .send(&format!("send-keys -t {pane} Enter"))
        .expect("enter");
    common::wait_daemon(
        fixture.socket(),
        &format!("capture-pane -t {pane}"),
        |s| s.contains("HISTLINE-40"),
        Duration::from_secs(10),
        "the HISTLINE loop ran to its last line",
    );

    let (mut host, _stderr) = spawn_attach_render(&fixture, &["-t", &pane]);
    // Settle on the live paint.
    let mut all = expect_output(
        &host,
        b"\x1b[?1002h",
        common::CEILING,
        "render client enabled host mouse reporting",
    );
    // The oldest history line the host screen shows: a scroll lowers it.
    let oldest = |screen: &str| {
        screen
            .split("HISTLINE-")
            .skip(1)
            .filter_map(|rest| {
                let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
                digits.parse::<u32>().ok()
            })
            .min()
    };
    let live = screen_until(&host, &mut all, common::CEILING, |s| {
        s.contains("HISTLINE-40")
    });
    let live_oldest = oldest(&live).expect("history on the live screen");
    screen_stable(&host, &mut all, Duration::from_millis(500), common::CEILING);
    // Wheel up over the pane: SGR wheel-up at (10, 5), 1-based. The view
    // shifts up 3 lines, so the pane rect's TOP view row repaints with
    // scrollback-only content. (Which history line lands there depends on
    // the pane's prompt/echo lines, so the exact number is pinned by the
    // renderer's unit suite, not asserted here — the routing behavior is.)
    // The live pane's daemon-side view must not move: scrolling is
    // client-side only, so the capture is identical before and after the
    // wheel. (Render mode's size report carries content height — grid
    // minus the status row — so the visible line count is one fewer than
    // the host grid; never pin a specific history line here.)
    // The shell's next prompt lands AFTER the loop's last line: baselining
    // `before` while the prompt was still arriving made the post-wheel
    // `after` capture differ spuriously (card 01a13c1f0c). Baseline only
    // once the daemon grid holds still — two identical captures 300ms
    // apart — so `after` can only differ by a real wheel effect.
    let settle_deadline = Instant::now() + common::CEILING;
    let before = loop {
        let a = client
            .send(&format!("capture-pane -t {pane}"))
            .expect("capture")
            .join("\n");
        std::thread::sleep(Duration::from_millis(300));
        let b = client
            .send(&format!("capture-pane -t {pane}"))
            .expect("capture")
            .join("\n");
        if a == b {
            break a;
        }
        assert!(
            Instant::now() < settle_deadline,
            "the pane never settled on a prompt: {a:?} vs {b:?}"
        );
    };
    assert!(!before.is_empty(), "the pane settled with a live view");
    host.to_child
        .write_all(b"\x1b[<64;10;5M")
        .expect("wheel up");
    host.to_child.flush().ok();
    let scrolled = screen_until(&host, &mut all, common::CEILING, |s| {
        oldest(s).is_some_and(|line| line < live_oldest)
    });
    assert!(
        oldest(&scrolled).is_some_and(|line| line < live_oldest),
        "the wheel must repaint the pane rect's top rows from scrollback: {scrolled}"
    );
    let after = client
        .send(&format!("capture-pane -t {pane}"))
        .expect("capture")
        .join("\n");
    assert_eq!(after, before, "the pane's live view is intact");
    assert!(
        !after.contains("\x1b[<64"),
        "no wheel SGR was forwarded to the pane: {after:?}"
    );
    host.killer.kill().ok();
}

/// Acceptance criterion 2+3 (forward side): a pane that owns mouse mode
/// receives pane-relative SGR mouse reports through the render client, and
/// a click on a rendered pane issues the daemon-side select-pane. The pane
/// enables SGR mouse mode (DECSET 1000 + 1006) via its own output; the
/// harness sends a left press at window (10, 5); the pane's `cat -v`
/// prints the re-encoded report.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_mouse_forwards_pane_relative_when_pane_owns_mouse() {
    let (fixture, _daemon, mut client) = fixture_with_session("mousefwd");
    let pane = client
        .send("list-panes")
        .expect("list-panes")
        .join("")
        .split_whitespace()
        .next()
        .expect("a pane")
        .to_string();
    // The DECSET is followed by a marker printf assembles (`MOUSE%sON`
    // with `-`), so the shell's echo of the typed line never matches it.
    client
        .send(&format!(
            "send-keys -t {pane} -l 'printf \"\\033[?1000h\\033[?1006hMOUSE%sON\\n\" -; cat -v'"
        ))
        .expect("enable mouse + reader");
    client
        .send(&format!("send-keys -t {pane} Enter"))
        .expect("enter");
    // A fixed sleep raced the shell under full-gate load: the click
    // landed before the pane owned the mouse and was only a focus click.
    // Wait for the daemon's pane to show the marker (the DECSET precedes
    // it), then for the render client to paint it (its emulator consumed
    // the DECSET too) before clicking.
    let deadline = Instant::now() + common::CEILING;
    loop {
        let body = client
            .send(&format!("capture-pane -t {pane}"))
            .expect("capture")
            .join("\n");
        if body.contains("MOUSE-ON") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the pane never ran the mouse-enable printf: {body:?}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    let (mut host, stderr) = spawn_attach_render(&fixture, &["-t", &pane]);
    let deadline = Instant::now() + common::CEILING;
    let mut painted: Vec<u8> = Vec::new();
    while !plain_text(&painted).contains("MOUSE-ON") {
        assert!(
            Instant::now() < deadline,
            "the render client never painted the pane's marker: {:?}\nstderr: {}",
            plain_text(&painted),
            stderr.lock().unwrap()
        );
        painted.extend(wait_for_output(&host, b"", Duration::from_millis(100)));
    }

    // Left press at host col 10 row 5 (1-based): the tab strip shifts the
    // content down one row and the pane-border ring (the default config)
    // insets it one more, so the single pane's rect (0,0) maps the click
    // to pane-relative (8, 2) 0-based and the wire spelling is
    // ESC[<0;9;3M.
    host.to_child.write_all(b"\x1b[<0;10;5M").expect("click");
    host.to_child.flush().ok();
    // Poll the daemon's view of the pane: the client forwards the report,
    // `cat -v` echoes it, and the pane emulator records it.
    let deadline = Instant::now() + common::CEILING;
    let body = loop {
        let body = client
            .send(&format!("capture-pane -t {pane}"))
            .expect("capture")
            .join("\n");
        if body.contains("^[[<0;9;3M") || Instant::now() >= deadline {
            break body;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(
        body.contains("^[[<0;9;3M"),
        "the owning pane must receive the pane-relative SGR click: {body:?}\n\
         stderr: {}",
        stderr.lock().unwrap()
    );

    // The click also focused the pane daemon-side (the single-pane window's
    // marked pane is this pane either way; the select-pane command itself
    // was issued — a two-pane focus assertion lives in the unit suite, and
    // pane-relative re-encoding during scroll mode is a non-goal (the
    // viewport is a modal view).
    host.killer.kill().ok();
}

/// omp's fullscreen TUI (pi-mono) enables `?1000 ?1002 ?1004 ?1006` and
/// scrolls on SGR wheel reports — the same enable shape as this repro.
/// The wheel must forward to a mouse-owning pane exactly like a press
/// does, re-encoded SGR pane-relative (wheel-up is button code 64).
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_wheel_forwards_to_a_pane_that_owns_mouse() {
    let (fixture, _daemon, mut client) = fixture_with_session("wheelfwd");
    let pane = client
        .send("list-panes")
        .expect("list-panes")
        .join("")
        .split_whitespace()
        .next()
        .expect("a pane")
        .to_string();
    client
        .send(&format!(
            "send-keys -t {pane} -l 'printf \"\\033[?1000h\\033[?1002h\\033[?1004h\\033[?1006hMOUSE%sON\\n\" -; cat -v'"
        ))
        .expect("enable mouse + reader");
    client
        .send(&format!("send-keys -t {pane} Enter"))
        .expect("enter");
    let deadline = Instant::now() + common::CEILING;
    loop {
        let body = client
            .send(&format!("capture-pane -t {pane}"))
            .expect("capture")
            .join("\n");
        if body.contains("MOUSE-ON") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the pane never ran the mouse-enable printf: {body:?}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    let (mut host, stderr) = spawn_attach_render(&fixture, &["-t", &pane]);
    let deadline = Instant::now() + common::CEILING;
    let mut painted: Vec<u8> = Vec::new();
    while !plain_text(&painted).contains("MOUSE-ON") {
        assert!(
            Instant::now() < deadline,
            "the render client never painted the pane's marker: {:?}\nstderr: {}",
            plain_text(&painted),
            stderr.lock().unwrap()
        );
        painted.extend(wait_for_output(&host, b"", Duration::from_millis(100)));
    }

    // Wheel-up at host col 10 row 5, the same geometry the click test
    // maps to pane-relative (8, 2) 0-based: the pane must receive
    // ESC[<64;9;3M.
    host.to_child.write_all(b"\x1b[<64;10;5M").expect("wheel");
    host.to_child.flush().ok();
    let deadline = Instant::now() + common::CEILING;
    let body = loop {
        let body = client
            .send(&format!("capture-pane -t {pane}"))
            .expect("capture")
            .join("\n");
        if body.contains("^[[<64;9;3M") || Instant::now() >= deadline {
            break body;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(
        body.contains("^[[<64;9;3M"),
        "the owning pane must receive the pane-relative SGR wheel: {body:?}\n\
         stderr: {}",
        stderr.lock().unwrap()
    );
    host.killer.kill().ok();
}

/// A scrolling gesture must deliver ONLY the forwarded reports to the
/// pane: a burst of wheel-ups plus a pointer motion (what a trackpad
/// gesture produces in iTerm2), then nothing else for a settle window.
/// Filed from a report that omp under par-mux attach scrolls up and
/// immediately snaps back to the bottom — if anything else is written
/// to the pane after the gesture (a synthesized wheel-down, a focus
/// report, a repaint), this prints the pane's full received bytes.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_scroll_gesture_sends_nothing_but_the_reports() {
    let (fixture, _daemon, mut client) = fixture_with_session("gesture");
    let pane = client
        .send("list-panes")
        .expect("list-panes")
        .join("")
        .split_whitespace()
        .next()
        .expect("a pane")
        .to_string();
    // cat -n -v prefixes every line, so an injected bare sequence that
    // arrives without a newline is still visible in the capture.
    client
        .send(&format!(
            "send-keys -t {pane} -l 'printf \"\\033[?1000h\\033[?1002h\\033[?1003h\\033[?1004h\\033[?1006hMOUSE%sON\\n\" -; cat -n -v'"
        ))
        .expect("enable mouse + reader");
    client
        .send(&format!("send-keys -t {pane} Enter"))
        .expect("enter");
    let deadline = Instant::now() + common::CEILING;
    loop {
        let body = client
            .send(&format!("capture-pane -t {pane}"))
            .expect("capture")
            .join("\n");
        if body.contains("MOUSE-ON") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the pane never ran the mouse-enable printf: {body:?}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    let (mut host, stderr) = spawn_attach_render(&fixture, &["-t", &pane]);
    let deadline = Instant::now() + common::CEILING;
    let mut painted: Vec<u8> = Vec::new();
    while !plain_text(&painted).contains("MOUSE-ON") {
        assert!(
            Instant::now() < deadline,
            "the render client never painted the marker: {:?}\nstderr: {}",
            plain_text(&painted),
            stderr.lock().unwrap()
        );
        painted.extend(wait_for_output(&host, b"", Duration::from_millis(100)));
    }

    // The gesture: three wheel-ups, one no-button hover motion (cb 35,
    // what 1003 all-event tracking produces as the pointer drifts), one
    // more wheel-up.
    for seq in [
        "\x1b[<64;10;5M",
        "\x1b[<64;10;5M",
        "\x1b[<64;10;5M",
        "\x1b[<35;12;6M",
        "\x1b[<64;10;5M",
    ] {
        host.to_child.write_all(seq.as_bytes()).expect("gesture");
        host.to_child.flush().ok();
        std::thread::sleep(Duration::from_millis(30));
    }
    // Let any follow-on writer fire (heartbeats, sweeps), then read the
    // pane's full received stream.
    std::thread::sleep(Duration::from_millis(1500));
    let body = client
        .send(&format!("capture-pane -t {pane} -S -80"))
        .expect("capture")
        .join("\n");
    host.killer.kill().ok();
    let expected = [
        "^[[<64;9;3M",
        "^[[<64;9;3M",
        "^[[<64;9;3M",
        "^[[<35;11;4M",
        "^[[<64;9;3M",
    ];
    for want in expected {
        assert!(
            body.contains(want),
            "the pane missed forwarded report {want}: {body:?}\n\
             stderr: {}",
            stderr.lock().unwrap()
        );
    }
    // The exact input the pane received, minus what it echoed to itself:
    // every SGR report cat -n -v shows after the marker is input WE
    // caused — count REPORTS, not lines (cat buffers a burst onto one
    // line). The five reports must be the whole of it.
    let reports: usize = body
        .lines()
        .filter(|l| l.contains("^[[<"))
        .map(|l| l.matches("M").count())
        .sum();
    assert_eq!(
        reports, 5,
        "extra input reached the pane after the gesture (omp snaps to \
         its bottom on unexpected input): {body:?}"
    );
}

/// Acceptance criterion 2 (render mode, PTY level): prefix-[ enters the
/// scroll viewport — the pane rect's top rows repaint from scrollback —
/// and q exits cleanly (live view restored, keys reach the pane again).
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_prefix_bracket_enters_scroll_mode_and_q_exits() {
    let (fixture, _daemon, mut client) = fixture_with_session("scrollmode");
    let pane = client
        .send("list-panes")
        .expect("list-panes")
        .join("")
        .split_whitespace()
        .next()
        .expect("a pane")
        .to_string();
    // Fill history: 40 numbered lines through the 24-row pane.
    client
        .send(&format!(
            "send-keys -t {pane} -l 'for i in $(seq 1 40); do echo HISTLINE-$i; done'"
        ))
        .expect("fill");
    client
        .send(&format!("send-keys -t {pane} Enter"))
        .expect("enter");
    common::wait_daemon(
        fixture.socket(),
        &format!("capture-pane -t {pane}"),
        |s| s.contains("HISTLINE-40"),
        Duration::from_secs(10),
        "the HISTLINE loop ran to its last line",
    );

    let (mut host, stderr) = spawn_attach_render(&fixture, &["-t", &pane]);
    let mut all = expect_output(
        &host,
        b"\x1b[?1002h",
        common::CEILING,
        "render client enabled host mouse reporting",
    );
    let live = |s: &str| s.contains("HISTLINE-40") && !s.contains("-- COPY --");
    let shown = screen_until(&host, &mut all, common::CEILING, live);
    assert!(live(&shown), "HISTLINE-40 on the host screen: {shown}");

    // prefix [ (C-b then '['). The viewport jumps one viewport up and the
    // pane rect's top rows repaint from scrollback.
    host.to_child.write_all(&[0x02, b'[']).expect("prefix [");
    host.to_child.flush().ok();
    let copying = |s: &str| s.contains("-- COPY --");
    let shown = screen_until(&host, &mut all, common::CEILING, copying);
    assert!(
        copying(&shown),
        "prefix [ must enter copy mode. stderr: {}\nscreen: {shown}",
        stderr.lock().unwrap()
    );

    // q exits: the live view returns (HISTLINE-40 repaints) and keys reach
    // the pane again.
    host.to_child.write_all(b"q").expect("q");
    host.to_child.flush().ok();
    let restored = screen_until(&host, &mut all, common::CEILING, live);
    assert!(
        live(&restored),
        "q must snap the view back to live: {restored}"
    );

    // Keys reach the pane again: an `echo` runs, the marker lands.
    host.to_child
        .write_all(b"echo POST-SCROLL-MARKER\r")
        .expect("type after exit");
    host.to_child.flush().ok();
    expect_output(
        &host,
        b"POST-SCROLL-MARKER",
        Duration::from_secs(10),
        "POST-SCROLL-MARKER on the host screen",
    );
    let capture = client
        .send(&format!("capture-pane -t {pane}"))
        .expect("capture");
    let body = capture.join("\n");
    assert!(
        body.contains("POST-SCROLL-MARKER"),
        "keys must reach the pane after exiting scroll mode: {body:?}"
    );
    host.killer.kill().ok();
}

/// The scrollback editor against a live daemon (herdr's `edit_scrollback`):
/// the fixed prefix-e chord (the vi table owns `e` inside copy mode as
/// word-end) writes the pane's text to a private temp file and runs
/// `$VISUAL` on it in a zoomed pane split off the focused one. The
/// "editor" is a script that copies the file it was handed out; the
/// launcher removes the temp files when the editor exits.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_copy_mode_e_opens_the_scrollback_in_the_editor() {
    use std::os::unix::fs::PermissionsExt as _;
    let (fixture, _daemon, mut client) = fixture_with_session("editsb");
    let pane = client
        .send("list-panes")
        .expect("list-panes")
        .join("")
        .split_whitespace()
        .next()
        .expect("a pane")
        .to_string();
    client
        .send(&format!(
            "send-keys -t {pane} -l 'for i in $(seq 1 40); do echo EDITLINE-$i; done'"
        ))
        .expect("fill");
    client
        .send(&format!("send-keys -t {pane} Enter"))
        .expect("enter");
    common::wait_daemon(
        fixture.socket(),
        &format!("capture-pane -t {pane}"),
        |s| s.contains("EDITLINE-40"),
        Duration::from_secs(10),
        "the EDITLINE loop ran",
    );

    let work = tempfile::tempdir().expect("work dir");
    let tmp = work.path().join("tmp");
    std::fs::create_dir(&tmp).expect("tmp dir");
    let copy = work.path().join("edited.txt");
    let editor = work.path().join("editor.sh");
    std::fs::write(
        &editor,
        format!("#!/bin/sh\ncp \"$1\" '{}'\n", copy.display()),
    )
    .expect("editor script");
    std::fs::set_permissions(&editor, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    let (mut host, stderr) = spawn_attach_with_env(
        &fixture,
        &["-t", &pane],
        "render",
        DEFAULT_CLIENT_CONFIG,
        &[
            ("VISUAL", editor.to_str().expect("utf-8 path")),
            ("TMPDIR", tmp.to_str().expect("utf-8 path")),
        ],
    );
    expect_output(
        &host,
        b"EDITLINE-40",
        Duration::from_secs(10),
        "EDITLINE-40 on the host screen",
    );
    host.to_child.write_all(&[0x02, b'e']).expect("prefix e");
    host.to_child.flush().ok();

    let deadline = Instant::now() + common::CEILING;
    while !copy.exists() {
        assert!(
            Instant::now() < deadline,
            "the editor never ran on the scrollback. panes: {:?} tmp: {:?} stderr: {}",
            client.send("list-panes"),
            std::fs::read_dir(&tmp)
                .map(|d| d.flatten().map(|e| e.file_name()).collect::<Vec<_>>())
                .ok(),
            stderr.lock().unwrap()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    // cp may still be writing when the file first appears.
    std::thread::sleep(Duration::from_millis(200));
    let edited = std::fs::read_to_string(&copy).expect("editor copy");
    assert!(
        edited.contains("EDITLINE-1\n") && edited.contains("EDITLINE-40\n"),
        "the editor saw the scrollback + screen: {edited:?}"
    );
    let cleanup = Instant::now() + Duration::from_secs(5);
    loop {
        let left: Vec<_> = std::fs::read_dir(&tmp)
            .expect("tmp")
            .flatten()
            .map(|e| e.file_name())
            .filter(|n| n.to_string_lossy().starts_with("par-mux-scrollback-"))
            .collect();
        if left.is_empty() {
            break;
        }
        assert!(Instant::now() < cleanup, "temp files left behind: {left:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
    host.killer.kill().ok();
}

/// The render client's own emulator holds an unclosed synchronized update
/// too: the daemon's release reaches it.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn an_unclosed_synchronized_update_reaches_the_screen() {
    let (fixture, _daemon, mut client) = fixture_with_session("rendersync");
    let go = fixture.dir().join("go");
    let script = fixture.dir().join("hold.sh");
    std::fs::write(
        &script,
        format!(
            "printf 'BEFORE\\n'\nwhile [ ! -e {} ]; do sleep 0.02; done\n\
             printf '\\033[?2026h%sHELD' SYNC-\nsleep 60\n",
            go.display()
        ),
    )
    .expect("write the pane script");
    common::send(
        &mut client,
        &format!("new-window -t $0 -- sh {}", script.display()),
    )
    .expect("new-window");
    let (host, _stderr) = spawn_attach_render(&fixture, &["-t", "@1"]);
    let mut all = Vec::new();
    let shows = |text: &'static str| move |screen: &[String]| screen.join("\n").contains(text);
    expect_screen(&host, &mut all, shows("BEFORE"), "the pane");
    std::fs::write(&go, b"").expect("go");
    let started = Instant::now();
    expect_screen(&host, &mut all, shows("SYNC-HELD"), "the held text");
    println!(
        "render client showed the text after {:?}",
        started.elapsed()
    );
}

/// `clear-history` empties the attached client's own history, not only the
/// daemon's: nothing is left to scroll back to.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn clear_history_leaves_the_render_client_nothing_to_scroll_to() {
    let (fixture, _daemon, mut client) = fixture_with_session("clearhist");
    let pane = client
        .send("list-panes")
        .expect("list-panes")
        .join("")
        .split_whitespace()
        .next()
        .expect("a pane")
        .to_string();
    wait_pane_output(&mut client, &pane);
    client
        .send(&format!(
            "send-keys -t {pane} -l 'for i in $(seq 1 60); do echo HIST\"\"LINE-$i-; done'"
        ))
        .expect("fill");
    client
        .send(&format!("send-keys -t {pane} Enter"))
        .expect("enter");
    common::wait_daemon(
        fixture.socket(),
        &format!("capture-pane -t {pane}"),
        |s| s.contains("HISTLINE-60-"),
        common::CEILING,
        "the fill ran to its last line",
    );

    let (mut host, _stderr) = spawn_attach_render(&fixture, &["-t", &pane]);
    let mut all = Vec::new();
    screen_until(&host, &mut all, common::CEILING, |s| {
        s.contains("HISTLINE-60-")
    });
    let wheel = |host: &mut AttachHost, button: u8| {
        for _ in 0..40 {
            write!(host.to_child, "\x1b[<{button};10;5M").expect("wheel");
        }
        host.to_child.flush().ok();
    };
    wheel(&mut host, 64);
    let shown = screen_until(&host, &mut all, common::CEILING, |s| {
        s.contains("HISTLINE-1-")
    });
    assert!(
        shown.contains("HISTLINE-1-"),
        "no history to clear: {shown}"
    );
    wheel(&mut host, 65);
    screen_until(&host, &mut all, common::CEILING, |s| {
        s.contains("HISTLINE-60-")
    });

    common::send(&mut client, &format!("clear-history -t {pane}")).expect("clear-history");
    // Printed after the clear: once it shows, the client has had the clear.
    print_marker_line(&mut client, &pane, "AFTERCLEAR");
    screen_until(&host, &mut all, common::CEILING, |s| {
        s.contains("AFTERCLEAR")
    });
    wheel(&mut host, 64);
    let shown = screen_until(&host, &mut all, Duration::from_secs(2), |s| {
        s.contains("HISTLINE-1-")
    });
    assert!(
        !shown.contains("HISTLINE-1-"),
        "the client kept the cleared history: {shown}"
    );
}

/// A passthrough host's history is the user's own: `clear-history` leaves it
/// alone, and the program's own ED 3 still reaches it.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn clear_history_leaves_the_passthrough_host_its_history() {
    let (fixture, _daemon, mut client) = fixture_with_session("clearhost");
    let pane = client
        .send("list-panes")
        .expect("list-panes")
        .join("")
        .split_whitespace()
        .next()
        .expect("a pane")
        .to_string();
    wait_pane_output(&mut client, &pane);
    let (host, _stderr) = spawn_attach(&fixture, &["-t", &pane]);
    print_marker_line(&mut client, &pane, "BEFORECLEAR");
    expect_output(&host, b"BEFORECLEAR", common::CEILING, "live output");

    common::send(&mut client, &format!("clear-history -t {pane}")).expect("clear-history");
    print_marker_line(&mut client, &pane, "AFTERCLEAR");
    let seen = expect_output(&host, b"AFTERCLEAR", common::CEILING, "output after");
    for clear in [&b"\x1b[3J"[..], b"7773J"] {
        assert!(!output_contains(&seen, clear), "the host was cleared");
    }

    common::send(
        &mut client,
        &format!("send-keys -t {pane} -l \"printf '\\033[3J'\""),
    )
    .expect("type");
    common::send(&mut client, &format!("send-keys -t {pane} Enter")).expect("Enter");
    expect_output(
        &host,
        b"\x1b[3J",
        common::CEILING,
        "the program's own clear",
    );
}

/// Wait until `got` holds `tail` at its end, past the first `from` bytes.
#[cfg(unix)]
fn wait_for_tail(got: &std::path::Path, from: usize, tail: &[u8], what: &str) {
    let end = Instant::now() + common::CEILING;
    loop {
        let bytes = std::fs::read(got).unwrap_or_default();
        if bytes.get(from..).is_some_and(|new| new.ends_with(tail)) {
            return;
        }
        assert!(Instant::now() < end, "{what}: {bytes:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// After a reconnect the focused program, having set mode 1004, is told
/// that it has the focus: the report the host lost while the client was
/// away is not lost with the connection.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_mode_reports_the_focus_again_after_a_reconnect() {
    let (fixture, _daemon, mut client) = fixture_with_session("refocus");
    let pane = session_first_pane(&mut client, "$0");
    let got = fixture.dir().join("got");
    wait_pane_output(&mut client, &pane);
    common::send(&mut client, &format!(
            "send-keys -t {pane} \"stty raw -echo; printf '\\033[?1004hREA%s' DY; cat >> {}\" Enter",
            got.display()
        ))
        .expect("reader");
    let end = Instant::now() + common::CEILING;
    while !common::send(&mut client, &format!("capture-pane -t {pane}"))
        .expect("capture")
        .join("\n")
        .contains("READY")
    {
        assert!(Instant::now() < end, "the reader never started");
        std::thread::sleep(Duration::from_millis(50));
    }
    let (mut host, _) = spawn_attach_render(&fixture, &["-t", &pane]);
    expect_output(&host, b"READY", common::CEILING, "attached");
    let mut type_host = |bytes: &[u8]| {
        host.to_child.write_all(bytes).expect("host input");
        host.to_child.flush().expect("host input");
    };
    type_host(b"a");
    wait_for_tail(&got, 0, b"a", "typing reaches the reader");
    type_host(b"\x1b[O");
    wait_for_tail(&got, 0, b"\x1b[O", "the focus loss is reported");

    let pid = host.child.process_id().expect("pid") as libc::pid_t;
    // SAFETY: signals the child this test spawned and still owns.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGSTOP) }, 0);
    let resume = render_stalled::Resume(pid);
    // Three times the daemon's per-client budget, in a second window. A
    // file marks the flood's end.
    let done = fixture.dir().join("flooded");
    common::send(&mut client, "new-window -t $0").expect("window");
    let flood = common::send(&mut client, "list-panes -a")
        .expect("list-panes")
        .iter()
        .filter_map(|line| line.split_whitespace().find(|word| word.starts_with('%')))
        .map(|word| word.trim_end_matches(':').to_string())
        .find(|id| *id != pane)
        .expect("the second window's pane");
    wait_pane_output(&mut client, &flood);
    let line = "A".repeat(64);
    common::send(
        &mut client,
        &format!(
            "send-keys -t {flood} \"yes {line} | head -n 400000; touch {}\" Enter",
            done.display()
        ),
    )
    .expect("flood");
    let end = Instant::now() + common::CEILING;
    while !done.exists() {
        assert!(Instant::now() < end, "the flood never finished");
        std::thread::sleep(Duration::from_millis(100));
    }
    // The flood evicted this control client too.
    let mut client = par_mux::mux::MuxClient::connect(fixture.socket()).expect("connect");
    common::send(&mut client, "select-window -t @0").expect("back");
    let before = std::fs::read(&got).expect("got").len();
    drop(resume);
    expect_output(
        &host,
        b"reconnected to the daemon",
        common::CEILING,
        "reconnect",
    );
    host.to_child.write_all(b"\x1b[I").expect("focus");
    host.to_child.flush().expect("focus");
    wait_for_tail(&got, before, b"\x1b[I", "the focus is reported again");
    assert_eq!(child_exit(&mut host, Duration::from_millis(500)), None);
    let _ = host.killer.kill();
}
