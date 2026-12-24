//! A replay describes a fresh terminal, so what it is applied to must be
//! one: the render mirror, the passthrough shadow, and the host.

use super::*;
use crate::mux::attach::render::PaneEmulator;
use par_term_emu_core::terminal::Terminal;

const COLS: u16 = 40;
const ROWS: u16 = 6;

/// Every mode a replay names only when it is on, plus history.
const MODES_ON: &[u8] = b"one\r\ntwo\r\nthree\r\nfour\r\nfive\r\nsix\r\nseven\r\neight\r\n\
    \x1b[3g\x1b[5G\x1bH\x1b[2;5r\x1b[?69h\x1b[3;30s\x1b[4h\x1b[20h\x1b[1\"q\x1b(0\x1b)0\x0e\
    \x1b[?7l\x1b[?25l\x1b[?1h\x1b=\x1b[?2004h\x1b[?2032h\x1b[?1004h\x1b[?1003h\x1b[?1006h\x1b[5 q\
    \x1b[1;31m\x1b[?1049h\x1b[?6hqqq";

/// The pane turning all of that off again.
const MODES_OFF: &[u8] = b"\x1b[?6l\x1b[?1049l\x1b[0m\x1b[0 q\x1b[?1006l\x1b[?1003l\x1b[?1004l\
    \x1b[?2032l\x1b[?2004l\x1b>\x1b[?1l\x1b[?25h\x1b[?7h\x0f\x1b(B\x1b)B\x1b[0\"q\x1b[20l\x1b[4l\
    \x1b[?69l\x1b[r\x1b[3g\x1b[9G\x1bH\x1b[17G\x1bH\x1b[25G\x1bH\x1b[33G\x1bH\x1b[6;1H";

/// The pane's terminal before and after it turned the modes off.
fn pane_history() -> (String, Terminal) {
    let mut pane = Terminal::new(COLS.into(), ROWS.into());
    pane.process(MODES_ON);
    let stale = pane.export_screen_restore_sequence();
    pane.process(MODES_OFF);
    pane.process(b"\r\nlast qqq\r\n");
    (stale, pane)
}

fn assert_matches(mirror: &Terminal, pane: &Terminal) {
    assert_eq!(
        mirror.export_screen_restore_sequence(),
        pane.export_screen_restore_sequence()
    );
}

#[test]
fn a_render_mirror_matches_the_pane_after_a_replay() {
    let (stale, pane) = pane_history();
    let mut mirror = PaneEmulator::new(COLS, ROWS);
    mirror.feed(stale.as_bytes());
    mirror.feed(b"\x1b]0;kept title\x07");
    let seed = pane.export_screen_restore_sequence();
    for _ in 0..2 {
        mirror.replay(seed.as_bytes());
        assert_matches(mirror.terminal(), &pane);
        assert_eq!(mirror.terminal().title(), "kept title");
    }
}

#[test]
fn a_passthrough_shadow_matches_the_pane_after_a_resync() {
    let (stale, pane) = pane_history();
    let seed = pane.export_screen_restore_sequence();
    let path = test_socket("pt-replay-reset");
    let _ = std::fs::remove_file(&path);
    let listener = crate::mux::bind_local_listener(&path).expect("bind");
    std::thread::spawn(move || {
        use interprocess::TryClone as _;
        let Ok(stream) = listener.accept() else {
            return;
        };
        let mut writer = stream.try_clone().expect("clone stream");
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        let mut number = 0u32;
        while reader.read_line(&mut line).is_ok_and(|n| n > 0) {
            number += 1;
            let is_replay = line.starts_with("refresh-client -t %0") && !line.contains("-C");
            let body = if is_replay { seed.as_str() } else { "" };
            let _ = writer.write_all(emit_block(number, body, true).as_bytes());
            line.clear();
        }
    });
    let mut session = passthrough_session(
        conn::AttachConn::connect(&path).expect("connect"),
        "@0",
        "%0",
    );
    session.emulator = PaneEmulator::new(COLS, ROWS);
    session.emulator.feed(stale.as_bytes());
    for _ in 0..2 {
        session.resync_at_grid((COLS, ROWS + 1));
        assert_matches(session.emulator.terminal(), &pane);
    }
}

/// History of `lines` numbered lines, as a replay body.
fn numbered(lines: usize) -> String {
    let mut pane = Terminal::new(COLS.into(), ROWS.into());
    for line in 0..lines {
        pane.process(format!("line {line}\r\n").as_bytes());
    }
    pane.export_screen_restore_sequence()
}

#[test]
fn a_held_view_stays_on_its_lines_across_a_replay() {
    let mut mirror = PaneEmulator::new(COLS, ROWS);
    mirror.feed(numbered(20).as_bytes());
    mirror.scroll_by(4);
    mirror.set_scroll_hold(true);

    assert_eq!(mirror.replay(numbered(20).as_bytes()), 0);
    assert_eq!(mirror.scroll_offset(), 4);

    assert_eq!(mirror.replay(numbered(23).as_bytes()), 3, "copy-mode delta");
    assert_eq!(mirror.scroll_offset(), 7);
}

/// A host terminal as a pane app's passthrough bytes can leave it.
fn borrowed_host() -> Terminal {
    let mut host = Terminal::new(COLS.into(), ROWS.into());
    host.process(MODES_ON);
    host
}

/// The state with both screens' cursors and the save slot at home, which
/// no reset short of RIS can clear.
fn normalized(mut host: Terminal) -> String {
    host.process(b"\x1b[2J\x1b[3J\x1b[?47h\x1b[2J\x1b[H\x1b[?47l\x1b[H\x1b7");
    host.export_screen_restore_sequence()
}

#[test]
fn the_passthrough_reset_returns_the_host_to_defaults() {
    let mut host = borrowed_host();
    host.process(&passthrough_host_reset(COLS, true));
    assert!(!host.is_alt_screen_active());
    host.process(b"\x1b[2J\x1b[H");
    assert_eq!(
        normalized(host),
        normalized(Terminal::new(COLS.into(), ROWS.into()))
    );
}

#[test]
fn the_passthrough_reset_keeps_the_users_tab_stops_unless_a_pane_changed_them() {
    let mut host = Terminal::new(COLS.into(), ROWS.into());
    host.process(b"\x1b[3g\x1b[5G\x1bH");
    host.process(&passthrough_host_reset(COLS, false));
    assert_eq!(host.get_tab_stops(), vec![4]);
}

/// Render mode shares the common reset while on the host's alternate screen
/// with its own mouse and paste modes on.
#[test]
fn the_common_reset_leaves_the_clients_screen_and_input_modes() {
    let mut host = Terminal::new(COLS.into(), ROWS.into());
    host.process(b"\x1b[?1049h\x1b[?1002h\x1b[?1006h\x1b[?2004h\x1b[4h\x1b(0");
    host.process(HOST_TERMINAL_RESET);
    assert!(host.is_alt_screen_active());
    assert!(host.bracketed_paste());
    assert_eq!(
        host.mouse_mode(),
        par_term_emu_core::mouse::MouseMode::ButtonEvent
    );
    host.process(b"\x1b[Hq\rz");
    assert_eq!(host.active_grid().get(0, 0).expect("cell").c(), 'z');
    host.process(b"\x1b[Hq");
    assert_eq!(host.active_grid().get(0, 0).expect("cell").c(), 'q');
    assert_eq!(
        host.active_grid().get(1, 0).expect("cell").c(),
        ' ',
        "insert off"
    );
}

/// Keyboard reporting and the other modes a replay does not carry: only the
/// client's exit may turn them off.
const KEYBOARD_ON: &[u8] = b"\x1b[?1049h\x1b[>5u\x1b[>15u\x1b[>4;2m\x1b[?1016h\x1b[?2048h\
    \x1b[?2031h\x1b[?2026h";

#[test]
fn the_exit_reset_turns_keyboard_reporting_off() {
    let mut host = Terminal::new(COLS.into(), ROWS.into());
    host.process(KEYBOARD_ON);
    host.process(&passthrough_exit_reset(COLS, false));
    assert_eq!(host.keyboard_flags(), 0);
    assert_eq!(host.modify_other_keys_mode(), 0);
    assert!(!host.synchronized_updates());
    assert!(!host.is_alt_screen_active());
    host.process(b"\x1b[<u");
    assert_eq!(host.keyboard_flags(), 0, "nothing left on the stack");
}

#[test]
fn the_replay_reset_leaves_keyboard_reporting_to_the_pane() {
    let mut host = Terminal::new(COLS.into(), ROWS.into());
    host.process(b"\x1b[>5u\x1b[>4;2m");
    host.process(&passthrough_host_reset(COLS, false));
    assert_eq!(host.keyboard_flags(), 5);
    assert_eq!(host.modify_other_keys_mode(), 2);
}

/// The host is a row taller than the pane: the replay must still leave it
/// showing the pane's screen, with nothing of the history left above.
#[test]
fn a_passthrough_replay_draws_the_pane_on_a_taller_host() {
    let mut pane = Terminal::new(COLS.into(), ROWS.into());
    for line in 0..20 {
        pane.process(format!("history line number {line}\r\n").as_bytes());
    }
    pane.process(b"\x1b[2J\x1b[Htop\x1b[6;1Hprompt$ ");
    let mut host = Terminal::new(COLS.into(), usize::from(ROWS) + 1);
    let body: Vec<String> = pane
        .export_screen_restore_sequence()
        .split('\n')
        .map(str::to_string)
        .collect();
    host.process(&passthrough_replay(&body, COLS, ROWS, false));
    let row = |term: &Terminal, row: usize| -> String {
        (0..usize::from(COLS))
            .map(|col| term.active_grid().get(col, row).expect("cell").c())
            .collect::<String>()
            .trim_end()
            .to_string()
    };
    for line in 0..usize::from(ROWS) {
        assert_eq!(row(&host, line), row(&pane, line), "row {line}");
    }
    assert_eq!(row(&host, ROWS.into()), "");
    assert!(
        host.export_screen_restore_sequence()
            .contains("history line number 0"),
        "the history is in the host's scrollback"
    );
}

/// `replay` with its hyperlink ids removed: a terminal numbers links in the
/// order it receives them, so one that never saw the history numbers them
/// differently.
fn unnumbered(replay: &str) -> String {
    let mut parts = replay.split("id=l");
    let mut out = parts.next().unwrap_or_default().to_string();
    for part in parts {
        out.push_str(part.trim_start_matches(|c: char| c.is_ascii_digit()));
    }
    out
}

/// The history a later show leaves out is the only thing it leaves out: the
/// screen and modes land as with the whole replay, and nothing scrolls into
/// the host's scrollback.
#[test]
fn a_replay_without_history_draws_the_same_screen() {
    for alternate in [false, true] {
        let mut pane = Terminal::new(COLS.into(), ROWS.into());
        for line in 0..20 {
            pane.process(
                format!(
                    "\x1b[31;4mrow {line}\x1b]8;;http://x/{line};1H\x07link\x1b]8;;\x07\x1b[0m\r\n"
                )
                .as_bytes(),
            );
        }
        if alternate {
            pane.process(b"\x1b[?1049h\x1b[2;3Hfull screen");
        }
        pane.process(b"\x1b[?2004h\x1b[3;4H");
        let whole = pane.export_screen_restore_sequence();
        let screen = without_history(&whole);
        assert!(screen.len() < whole.len(), "history was recognised");

        let shown = |replay: &str| {
            let mut host = Terminal::new(COLS.into(), ROWS.into());
            let body: Vec<String> = replay.split('\n').map(str::to_string).collect();
            host.process(&passthrough_replay(&body, COLS, ROWS, false));
            host
        };
        let (full, short) = (shown(&whole), shown(screen));
        assert_eq!(
            unnumbered(&short.export_screen_restore_sequence()),
            unnumbered(without_history(&full.export_screen_restore_sequence()))
        );
        assert_eq!(short.grid().scrollback_len(), 0, "alternate: {alternate}");
        assert_eq!(without_history(screen), screen);
    }
}

/// Reply lines arrive with a trailing CR stripped, which leaves a blank
/// oldest line as a bare LF behind the home.
#[test]
fn a_blank_oldest_line_does_not_hide_the_history() {
    let mut pane = Terminal::new(COLS.into(), ROWS.into());
    pane.process(b"\r\n");
    for line in 0..20 {
        pane.process(format!("row {line}\r\n").as_bytes());
    }
    let received = pane
        .export_screen_restore_sequence()
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(received.starts_with("\x1b[H\n"), "{received:?}");
    assert!(!without_history(&received).contains("row 0"));
}

#[test]
fn the_dead_process_reset_clears_both_keyboard_stacks_and_keeps_the_screen() {
    let mut host = Terminal::new(COLS.into(), ROWS.into());
    host.process(b"\x1b[>5u\x1b[?1049h\x1b[>15u\x1b[>4;2mfull screen");
    host.process(&dead_process_reset(true));
    assert!(host.is_alt_screen_active());
    assert_eq!(host.keyboard_flags(), 0);
    assert_eq!(host.modify_other_keys_mode(), 0);
    let shown: String = (0..11)
        .map(|col| host.active_grid().get(col, 0).expect("cell").c())
        .collect();
    assert_eq!(shown, "full screen");
    host.process(b"\x1b[?1049l");
    assert_eq!(host.keyboard_flags(), 0, "the main screen's flags");
}

/// The pane replayed over itself, as after a host resize.
fn redraw(host: &mut Terminal, pane: &Terminal) {
    let export = pane.export_screen_restore_sequence();
    let body: Vec<String> = export.split('\n').map(str::to_string).collect();
    host.process(&passthrough_replay(&body, COLS, ROWS, false));
}

/// Two terminals fed the same pane bytes, as the host and the daemon are.
fn host_and_pane(bytes: &[u8]) -> (Terminal, Terminal) {
    let mut host = Terminal::new(COLS.into(), ROWS.into());
    let mut pane = Terminal::new(COLS.into(), ROWS.into());
    host.process(bytes);
    pane.process(bytes);
    (host, pane)
}

#[test]
fn a_redraw_draws_each_screen_on_its_own() {
    // The main screens differ, as after output the client never wrote.
    let (mut host, mut pane) = host_and_pane(b"");
    host.process(b"stale text\x1b[?1049h\x1b[3;1Halt");
    pane.process(b"main text\x1b[?1049h\x1b[3;1Halt");
    redraw(&mut host, &pane);
    assert!(host.is_alt_screen_active());
    assert_eq!(host.content(), pane.content(), "the alternate screen");
    host.process(b"\x1b[?1049l");
    pane.process(b"\x1b[?1049l");
    assert_eq!(host.content(), pane.content(), "the main screen");
}

#[test]
fn a_redraw_turns_off_what_the_pane_turned_off() {
    let (mut host, mut pane) = host_and_pane(b"shell\x1b[?1049h\x1b[?1000h");
    pane.process(b"\x1b[?1000l\x1b[?1049l");
    redraw(&mut host, &pane);
    assert!(!host.is_alt_screen_active());
    assert_eq!(host.mouse_mode(), par_term_emu_core::mouse::MouseMode::Off);
}

/// Colors, the pointer shape and an open hyperlink a pane set do not outlive
/// the client or a switch to another pane, and the title is restored once.
#[test]
fn leaving_a_pane_takes_back_its_colors_pointer_and_link() {
    // What a host that was never changed shows after the same resets.
    let mut fresh = Terminal::new(COLS.into(), ROWS.into());
    fresh.process(b"\x1b]104\x07\x1b]110\x07\x1b]111\x07\x1b]112\x07");
    let set = b"\x1b]4;1;#00ff00\x07\x1b]10;#112233\x07\x1b]11;#400000\x07\x1b]12;#445566\x07\
        \x1b]22;pointer\x1b\\\x1b]8;;https://example.com\x1b\\";
    for (name, reset) in [
        ("exit", passthrough_exit_reset(COLS, false)),
        ("switch", dead_process_reset(false)),
    ] {
        let mut host = Terminal::new(COLS.into(), ROWS.into());
        host.process(set);
        host.process(&reset);
        assert_eq!(host.get_ansi_color(1), fresh.get_ansi_color(1), "{name}");
        assert_eq!(host.default_fg(), fresh.default_fg(), "{name}");
        assert_eq!(host.default_bg(), fresh.default_bg(), "{name}");
        assert_eq!(host.cursor_color(), fresh.cursor_color(), "{name}");
        host.process(b"\x1b[Hx");
        let cell = host.active_grid().get(0, 0).expect("cell");
        assert_eq!(cell.flags().hyperlink_id, None, "{name}");
        let text = String::from_utf8_lossy(&reset);
        assert!(text.contains("\x1b]22;text\x1b\\"), "{name}: {text:?}");
    }
    // A redraw of the same pane keeps them: a replay does not carry them.
    let redraw = passthrough_replay(&[String::new()], COLS, ROWS, false);
    assert!(!redraw.windows(2).any(|w| w == b"\x1b]"));

    let count = |bytes: Vec<u8>| {
        String::from_utf8_lossy(&bytes)
            .matches("\x1b[23;0t")
            .count()
    };
    assert_eq!(count(host_exit_bytes(COLS, true, false, true)), 1);
    assert_eq!(count(host_exit_bytes(COLS, true, false, false)), 0);
    assert_eq!(count(passthrough_exit_reset(COLS, false)), 0);
}
