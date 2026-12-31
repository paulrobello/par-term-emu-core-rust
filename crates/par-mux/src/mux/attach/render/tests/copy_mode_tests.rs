//! Copy-mode integration suites (kanban card 01a1a529): entry on every
//! pane kind, the frozen snapshot's yank under continued output, block
//! selection paint, marks, and the search walk.

use super::copy_mode::VisualMode;
use super::*;
use par_term_emu_core::keyboard::TermKey;

fn copy_lines(session: &mut WindowSession, count: usize) {
    for i in 0..count {
        session
            .renderer
            .feed_output(1, format!("line {i:02}\r\n").as_bytes());
    }
    session.renderer.focus(1);
}

/// Enter on a zero-scrollback pane: prefix [ does not refuse, the
/// cursor starts at the host cursor on the live screen, and the frozen
/// snapshot holds the visible rows.
#[test]
fn copy_mode_enters_on_zero_scrollback_pane() {
    let (_rx, mut conn, mut session) = two_pane_session("cm-zero", FakeScript::default());
    session.renderer.focus(1);
    chord(&mut session, &mut conn, b'[');
    assert!(session.is_copy(), "empty pane: roams the live screen");
    let state = session.copy_state();
    let rows = state.rows;
    assert_eq!(state.scrollback_len, 0);
    assert_eq!(
        state.cursor_absolute_line, 0,
        "the host cursor sat at row 0"
    );
    assert_eq!(state.live_rows.len(), rows);
    session.route_plain(b"q", &mut conn);
    assert!(!session.is_copy());
}

/// Enter on an alt-screen pane: the alt grid's visible rows freeze and
/// roam.
#[test]
fn copy_mode_enters_on_alt_screen_pane() {
    let (_rx, mut conn, mut session) = two_pane_session("cm-alt", FakeScript::default());
    session.renderer.focus(1);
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
    assert_eq!(session.copy_state().scrollback_len, 0);
    session.route_plain(b"q", &mut conn);
    assert!(!session.is_copy());
}

/// The frozen snapshot survives continued output: lines that were live
/// at entry (and scrolled into history since) yank the ENTRY text, and
/// the OSC 52 write lands in the outbox.
#[test]
fn yank_reads_frozen_lines_under_continued_output() {
    let (rx, mut conn, mut session) = two_pane_session("cm-frozen", FakeScript::default());
    copy_lines(&mut session, 60);
    chord(&mut session, &mut conn, b'[');
    assert!(session.is_copy());
    session.modals.copy_mode_auto_exit = false;
    // Roam to the top of history and anchor a line selection there.
    session.route_plain(b"g", &mut conn);
    session.route_plain(b"g", &mut conn);
    let top = session.copy_state().cursor_absolute_line;
    assert_eq!(top, 0, "gg is the buffer top");
    session.route_plain(b"V", &mut conn);
    session.route_plain(b"jj", &mut conn);
    // Continued output pushes lines into scrollback under the open mode.
    for i in 60..70 {
        session
            .renderer
            .feed_output(1, format!("line {i:02}\r\n").as_bytes());
    }
    session.route_plain(b"y", &mut conn);
    let osc_at = session
        .notify
        .outbox
        .windows(7)
        .position(|w| w == b"\x1b]52;c;");
    assert!(osc_at.is_some(), "the yank rode the outbox");
    // Decode the payload: the frozen entry lines 0-2, not the pushed
    // screen.
    let outbox = session.notify.outbox.clone();
    let after = &outbox[osc_at.expect("checked") + 7..];
    let end = after
        .windows(2)
        .position(|w| w == b"\x1b\\")
        .expect("OSC 52 terminator");
    let encoded = std::str::from_utf8(&after[..end]).expect("base64 is utf8");
    use base64::Engine as _;
    let text = String::from_utf8(
        base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .expect("decodes"),
    )
    .expect("utf8");
    assert_eq!(
        text, "line 00\nline 01\nline 02\n",
        "the yank took the frozen entry lines"
    );
    assert!(drained(&rx).is_empty(), "nothing reached the pane");
}

/// Block selection: Ctrl+V spans a column range; the painted cells
/// reverse only inside it, and the yank slices the columns.
#[test]
fn block_selection_covers_and_paints() {
    let (_rx, mut conn, mut session) = two_pane_session("cm-block", FakeScript::default());
    copy_lines(&mut session, 60);
    chord(&mut session, &mut conn, b'[');
    assert!(session.is_copy());
    session.modals.copy_mode_auto_exit = false;
    // gg to the top, then a 2x3 block from column 5.
    session.route_plain(b"g", &mut conn);
    session.route_plain(b"g", &mut conn);
    session.route_plain(b"5", &mut conn);
    session.route_plain(b"l", &mut conn);
    session.route_key(
        &mut conn,
        &TermKeyEvent::char_('v', par_term_emu_core::keyboard::modifiers::CTRL),
    );
    assert_eq!(session.copy_state().visual_mode, VisualMode::Block);
    session.route_plain(b"j", &mut conn);
    session.route_plain(b"ll", &mut conn);
    let state = session.copy_state();
    assert_eq!(
        (state.cursor_absolute_line, state.cursor_col),
        (1, 7),
        "the block head"
    );
    session.renderer.render_frame();
    let mut reversed = 0usize;
    for row in 0..session.renderer.frame_height() {
        for col in 0..40u16 {
            if session.renderer.frames.buffer[(col, row)]
                .style()
                .add_modifier
                .contains(ratatui::style::Modifier::REVERSED)
            {
                reversed += 1;
            }
        }
    }
    assert!(reversed > 0, "the block painted reversed");
    session.route_plain(b"y", &mut conn);
    session.route_plain(b"q", &mut conn);
    assert!(!session.is_copy());
}

/// Marks set and jump, and the search walk lands the cursor on each
/// committed match (n forward, N back).
#[test]
fn marks_and_search_walk() {
    let (_rx, mut conn, mut session) = two_pane_session("cm-walk", FakeScript::default());
    copy_lines(&mut session, 60);
    chord(&mut session, &mut conn, b'[');
    assert!(session.is_copy());
    // gg to the top; set mark a; G to the bottom; 'a jumps back.
    session.route_plain(b"g", &mut conn);
    session.route_plain(b"g", &mut conn);
    session.route_plain(b"m", &mut conn);
    session.route_plain(b"a", &mut conn);
    assert_eq!(session.copy_state().marks.len(), 1, "mark a set");
    session.route_plain(b"G", &mut conn);
    let bottom = session.copy_state().cursor_absolute_line;
    assert!(bottom > 0, "G went down");
    session.route_plain(b"'", &mut conn);
    session.route_plain(b"a", &mut conn);
    assert_eq!(
        session.copy_state().cursor_absolute_line,
        0,
        "'a jumped to the mark"
    );
    // Search forward from the top; n walks; N walks back. `line 1`
    // matches lines 10-19 (10 matches); the commit lands on the first.
    session.route_plain(b"/line 1\r", &mut conn);
    assert!(!session.copy_state().is_searching, "committed");
    let landed = session.copy_state().cursor_absolute_line;
    assert_eq!(landed, 10, "the commit landed on the first match");
    session.route_plain(b"n", &mut conn);
    assert_eq!(session.copy_state().cursor_absolute_line, 11, "n walks");
    session.route_plain(b"N", &mut conn);
    assert_eq!(
        session.copy_state().cursor_absolute_line,
        10,
        "N walks back"
    );
    session.route_plain(b"q", &mut conn);
}

/// Auto-exit on (the default): a yank copies and leaves; auto-exit
/// off: the mode stays up with the visual cleared.
#[test]
fn yank_auto_exit_follows_the_setting() {
    let (_rx, mut conn, mut session) = two_pane_session("cm-exit", FakeScript::default());
    copy_lines(&mut session, 40);
    chord(&mut session, &mut conn, b'[');
    session.route_plain(b"V", &mut conn);
    session.route_plain(b"y", &mut conn);
    assert!(!session.is_copy(), "default on: yank exits");
    // Again with the setting off.
    chord(&mut session, &mut conn, b'[');
    session.modals.copy_mode_auto_exit = false;
    session.route_plain(b"V", &mut conn);
    session.route_plain(b"y", &mut conn);
    assert!(session.is_copy(), "off: the mode stays up");
    assert_eq!(
        session.copy_state().visual_mode,
        VisualMode::None,
        "the visual cleared"
    );
    session.route_plain(b"q", &mut conn);
}

/// The decoded payload of each OSC 52 write waiting in the outbox.
fn yanked(session: &WindowSession) -> Vec<String> {
    use base64::Engine as _;
    String::from_utf8_lossy(&session.notify.outbox)
        .split("\x1b]52;c;")
        .skip(1)
        .map(|chunk| {
            let encoded = chunk.split("\x1b\\").next().expect("terminator");
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .expect("decodes");
            String::from_utf8(bytes).expect("utf8")
        })
        .collect()
}

/// Copy mode, staying up after a yank, over a pane showing `output`.
fn copying(
    tag: &str,
    output: &str,
) -> (
    std::sync::mpsc::Receiver<(String, String)>,
    crate::mux::attach::conn::AttachConn,
    WindowSession,
) {
    let (rx, mut conn, mut session) = two_pane_session(tag, FakeScript::default());
    session.renderer.feed_output(1, output.as_bytes());
    session.renderer.focus(1);
    chord(&mut session, &mut conn, b'[');
    assert!(session.is_copy());
    session.modals.copy_mode_auto_exit = false;
    (rx, conn, session)
}

/// Run `/query` Enter from the buffer top; the column the cursor lands on.
fn search_col(output: &str, query: &str) -> usize {
    let (_rx, mut conn, mut session) = copying("cm-find", output);
    session.route_plain(b"gg", &mut conn);
    session.route_plain(b"/", &mut conn);
    session.route_plain(query.as_bytes(), &mut conn);
    session.route_plain(b"\r", &mut conn);
    session.copy_state().cursor_col
}

/// Non-ASCII searches land on the match's first cell instead of slicing
/// inside a character.
#[test]
fn search_lands_on_the_match_cell_for_non_ascii_text() {
    for (output, query, col) in [
        ("a caf\u{e9} x", "caf\u{e9}", 2),
        ("ab \u{e9} cd", "\u{e9}", 3),
        ("ab \u{6f22} cd", "\u{6f22}", 3),
        ("x \u{6f22}\u{5b57} y", "\u{6f22}\u{5b57}", 2),
        ("\u{6f22}\u{5b57} foo bar", "foo", 5),
        ("gro\u{df} \u{1e9e} z", "\u{1e9e}", 3),
        ("\u{130}x \u{130}y", "\u{130}y", 3),
        ("ab cafe\u{301} cafe\u{301}", "cafe\u{301}", 3),
    ] {
        assert_eq!(search_col(output, query), col, "/{query} in {output:?}");
    }
}

/// The three visual modes yank what they highlight, and no selection
/// yanks the cursor line, each as one OSC 52 write.
#[test]
fn yank_clips_each_visual_mode_like_its_highlight() {
    const PANE: &str = "abcdefghij\r\nABCDEFGHIJ\r\n0123456789";
    for (keys, want) in [
        (&b"v2j2ly"[..], "defghij\nABCDEFGHIJ\n012345"),
        (b"\x162j2ly", "def\nDEF\n345"),
        (b"V2j2ly", "abcdefghij\nABCDEFGHIJ\n0123456789\n"),
        (b"y", "abcdefghij\n"),
    ] {
        let (_rx, mut conn, mut session) = copying("cm-yank", PANE);
        session.route_plain(b"gg03l", &mut conn);
        session.route_plain(keys, &mut conn);
        assert_eq!(yanked(&session), [want], "{keys:?}");
    }
}

/// A copied word carries no newline, whole lines end with one, and the flash
/// counts what was copied.
#[test]
fn a_copied_word_ends_without_a_newline() {
    for (keys, want, flash) in [
        (&b"ve"[..], "beta", "4 chars yanked"),
        (b"V", "alpha beta gamma\n", "17 chars yanked"),
    ] {
        let (_rx, mut conn, mut session) = copying("cm-word", "alpha beta gamma");
        session.modals.copy_mode_auto_exit = true;
        session.route_plain(b"gg06l", &mut conn);
        session.route_plain(keys, &mut conn);
        session.route_plain(b"y", &mut conn);
        assert_eq!(yanked(&session), [want], "{keys:?}");
        assert_eq!(session.chrome.flash_text(), Some(flash), "{keys:?}");
    }
    let (_rx, _conn, mut session) = copying("cm-drag", "alpha beta gamma");
    session.renderer.set_selection(Some(Selection::Chars {
        pane: 1,
        anchor: (0, 6),
        head: (0, 9),
    }));
    session.copy_selection();
    assert_eq!(yanked(&session), ["beta"]);
}

/// A selection over blank cells leaves the clipboard alone, and still ends
/// the highlight and copy mode.
#[test]
fn a_blank_selection_sends_no_clipboard_write() {
    let (_rx, mut conn, mut session) = copying("cm-blank", "x");
    session.modals.copy_mode_auto_exit = true;
    session.route_plain(b"gg05lv3ly", &mut conn);
    assert!(yanked(&session).is_empty(), "{:?}", yanked(&session));
    assert!(!session.is_copy(), "copy mode is left");
    assert!(session.renderer.selection.is_none());

    session.renderer.set_selection(Some(Selection::Chars {
        pane: 1,
        anchor: (0, 3),
        head: (0, 9),
    }));
    session.copy_selection();
    assert!(yanked(&session).is_empty(), "{:?}", yanked(&session));
    assert!(session.renderer.selection.is_none());
}

/// A soft-wrapped line copies as one line by drag, `v` and `V`; a block over
/// it keeps its rows.
#[test]
fn a_soft_wrapped_line_copies_as_one_line() {
    let (cols, rows) = {
        let (_rx, _conn, session) = two_pane_session("cm-size", FakeScript::default());
        let grid = session
            .renderer
            .pane_terminal(1)
            .expect("pane")
            .active_grid();
        (grid.cols(), grid.rows())
    };
    let url = format!("https://{}", "a".repeat(cols));
    let spaced = format!("{} tail", "x".repeat(cols - 1));
    let wide = format!("{}\u{6f22}\u{5b57}", "a".repeat(cols - 1));
    for (text, scrolled) in [
        (&url, false),
        (&spaced, false),
        (&wide, false),
        (&url, true),
    ] {
        let mut output = text.clone();
        if scrolled {
            // Leaves the first row in scrollback and the rest on screen.
            output.push_str(&"\r\n".repeat(rows - 1));
        }
        for (keys, end) in [(&b"gg0vj$y"[..], ""), (b"gg0Vjy", "\n")] {
            let (_rx, mut conn, mut session) = copying("cm-wrap", &output);
            let scrollback = session.renderer.pane_terminal(1).expect("pane");
            assert_eq!(
                scrollback.active_grid().scrollback_len(),
                usize::from(scrolled)
            );
            session.route_plain(keys, &mut conn);
            assert_eq!(yanked(&session), [format!("{text}{end}")], "{keys:?}");
            let chars = text.chars().count() + end.len();
            assert_eq!(
                session.chrome.flash_text(),
                Some(format!("{chars} chars yanked").as_str()),
                "a wrapped line is one line"
            );
        }
        let (_rx, _conn, mut session) = copying("cm-wrap-drag", &output);
        session.renderer.set_selection(Some(Selection::Chars {
            pane: 1,
            anchor: (0, 0),
            head: (1, cols - 1),
        }));
        assert_eq!(
            session.renderer.selection_text().as_deref(),
            Some(text.as_str())
        );
        session.copy_selection();
        assert_eq!(session.chrome.flash_text(), Some("copied 1 lines"));
        session.renderer.set_selection(Some(Selection::Block {
            pane: 1,
            top: 0,
            bottom: 1,
            left: 0,
            right: cols - 1,
        }));
        let block = session.renderer.selection_text().expect("block");
        assert_eq!(block.lines().count(), 2, "{block:?}");
    }
}

/// The plain control bytes a legacy terminal sends run their motions.
#[test]
fn control_bytes_run_the_copy_mode_chords() {
    let (_rx, mut conn, mut session) = copying("cm-ctrl", &"x\r\n".repeat(100));
    let line = |s: &WindowSession| s.copy_state().cursor_absolute_line;
    let rows = session.copy_state().rows;
    let start = line(&session);
    session.route_plain(b"\x15", &mut conn);
    assert_eq!(line(&session), start - rows / 2, "Ctrl+U");
    session.route_plain(b"\x04", &mut conn);
    assert_eq!(line(&session), start, "Ctrl+D");
    session.route_plain(b"gg\x06", &mut conn);
    assert_eq!(line(&session), rows, "Ctrl+F");
    session.route_plain(b"\x16", &mut conn);
    assert_eq!(session.copy_state().visual_mode, VisualMode::Block);
}

/// A wide, combined line reads the same from scrollback as from the
/// screen, for the yank, the mouse sweep and the word motions.
#[test]
fn scrollback_copies_wide_and_combined_text_intact() {
    const TEXT: &str =
        "\u{6f22}\u{5b57} x e\u{301} \u{1f469}\u{200d}\u{1f4bb} \u{1f1fa}\u{1f1f8} z";
    let output = format!("{TEXT}\r\n").repeat(60);
    let (_rx, mut conn, mut session) = copying("cm-wide", &output);
    session.route_plain(b"ggVy", &mut conn);
    assert_eq!(yanked(&session), [format!("{TEXT}\n")]);

    session.renderer.set_selection(Some(Selection::Chars {
        pane: 1,
        anchor: (0, 0),
        head: (0, 3),
    }));
    assert_eq!(
        session.renderer.selection_text().as_deref(),
        Some("\u{6f22}\u{5b57}")
    );
    session.renderer.set_selection(None);

    session.route_plain(b"V0w", &mut conn);
    assert_eq!(session.copy_state().cursor_col, 5, "w lands on x's cell");
    session.route_plain(b"b", &mut conn);
    assert_eq!(session.copy_state().cursor_col, 0, "b returns");
    session.route_plain(b"e", &mut conn);
    assert_eq!(session.copy_state().cursor_col, 3, "e ends the CJK word");
}

/// ED 3 under an open copy mode: the saved lines go, and what pointed at the
/// screen keeps its text.
#[test]
fn a_cleared_history_leaves_copy_mode_on_the_screen() {
    let (rx, mut conn, mut session) = two_pane_session("cm-ed3", FakeScript::default());
    copy_lines(&mut session, 60);
    chord(&mut session, &mut conn, b'[');
    session.modals.copy_mode_auto_exit = false;
    session.route_plain(b"k", &mut conn);
    session.route_plain(b"V", &mut conn);
    let before = session.copy_state();
    let row = before.cursor_absolute_line - before.scrollback_len;
    let want = before.live_rows[row].text().trim_end().to_string();

    session.feed_pane("%1", crate::mux::host_stream::CLEAR_HISTORY, None);

    let state = session.copy_state();
    assert_eq!(state.scrollback_len, 0);
    assert_eq!(state.cursor_absolute_line, row);
    session.route_plain(b"y", &mut conn);
    assert_eq!(yanked(&session), [format!("{want}\n")]);
    drop(rx);
}

/// A selection begun in the saved lines has nothing left to hold.
#[test]
fn a_cleared_history_drops_a_selection_of_saved_lines() {
    let (_rx, mut conn, mut session) = two_pane_session("cm-ed3-old", FakeScript::default());
    copy_lines(&mut session, 60);
    chord(&mut session, &mut conn, b'[');
    session.route_plain(b"g", &mut conn);
    session.route_plain(b"g", &mut conn);
    session.route_plain(b"V", &mut conn);

    session.feed_pane("%1", b"\x1b[3J", None);

    let state = session.copy_state();
    assert_eq!(state.cursor_absolute_line, 0);
    assert!(state.selection_anchor.is_none());
    assert_eq!(session.renderer.scroll_offset_of(1), 0);
}

/// New lines in the same read as the ED 3 hide it from a length comparison.
#[test]
fn a_cleared_history_is_seen_behind_new_output() {
    let (_rx, mut conn, mut session) = two_pane_session("cm-ed3-new", FakeScript::default());
    copy_lines(&mut session, 60);
    chord(&mut session, &mut conn, b'[');
    session.modals.copy_mode_auto_exit = false;
    session.route_plain(b"k", &mut conn);
    session.route_plain(b"y", &mut conn);
    let want = yanked(&session);
    session.notify.outbox.clear();

    session.feed_pane("%1", b"\x1b[3Ja\r\nb\r\n", None);

    assert_eq!(session.copy_state().scrollback_len, 0);
    session.route_plain(b"y", &mut conn);
    assert_eq!(yanked(&session), want);
}

/// A wheel-scrolled view holds its place in the history. With the history
/// gone it follows live output again.
#[test]
fn a_cleared_history_releases_a_scrolled_view() {
    let (_rx, _conn, mut session) = two_pane_session("cm-ed3-wheel", FakeScript::default());
    copy_lines(&mut session, 60);
    session.renderer.scroll_viewport(1, 5);
    session
        .renderer
        .emulators
        .get_mut(&1)
        .expect("pane")
        .set_scroll_hold(true);

    session.feed_pane("%1", b"\x1b[3J", None);
    for i in 0..5 {
        session.feed_pane("%1", format!("new {i}\r\n").as_bytes(), None);
    }

    assert_eq!(session.renderer.scroll_offset_of(1), 0);
}

/// Output in pane 1, through the session's own feed path.
fn print(session: &mut WindowSession, lines: std::ops::Range<usize>) {
    let text: String = lines.map(|i| format!("new {i}\r\n")).collect();
    session.feed_pane("%1", text.as_bytes(), None);
}

/// Pane 1's rows as the next frame paints them.
fn painted(session: &mut WindowSession) -> Vec<String> {
    session.renderer.render_frame();
    let rect = session.renderer.pane_rect(1).expect("pane 1");
    (rect.y..(rect.y + rect.height).min(session.renderer.frame_height()))
        .map(|y| {
            (rect.x..rect.x + rect.width)
                .map(|x| session.renderer.frames.buffer[(x, y)].symbol().to_string())
                .collect::<String>()
                .trim_end_matches(['│', ' '])
                .to_string()
        })
        .collect()
}

/// Copy mode over 60 numbered lines, line N on absolute line N.
fn copying_numbered(tag: &str) -> (crate::mux::attach::conn::AttachConn, WindowSession) {
    let (_rx, mut conn, mut session) = two_pane_session(tag, FakeScript::default());
    copy_lines(&mut session, 60);
    chord(&mut session, &mut conn, b'[');
    session.modals.copy_mode_auto_exit = false;
    (conn, session)
}

fn lines(range: std::ops::RangeInclusive<usize>) -> String {
    range.map(|i| format!("line {i:02}\n")).collect()
}

/// r2-attach-01: the cursor, a selection, a mark and a search match stay on
/// their text while the pane prints, in the history, on the frozen screen
/// and across the two.
#[test]
fn copy_positions_stay_on_their_text_while_the_pane_prints() {
    let boundary = copying_numbered("cm-pin-size")
        .1
        .copy_state()
        .scrollback_len;
    for pushes in [1, 7, 30] {
        for (before, after, want) in [
            (&b"gg10jVjj"[..], &b""[..], lines(10..=12)),
            (b"gg10jmaG", b"'a", lines(10..=10)),
            (b"/line 10\r", b"n", lines(10..=10)),
            (b"Gk", b"", lines(59..=59)),
            (b"gg59jma0gg", b"'a", lines(59..=59)),
        ] {
            let (mut conn, mut session) = copying_numbered("cm-pin");
            session.route_plain(before, &mut conn);
            print(&mut session, 0..pushes);
            session.route_plain(after, &mut conn);
            session.route_plain(b"y", &mut conn);
            assert_eq!(yanked(&session), [want], "{before:?}, {pushes} pushed");
        }
        let (mut conn, mut session) = copying_numbered("cm-pin-across");
        let keys = format!("gg{}jV3j", boundary - 2);
        session.route_plain(keys.as_bytes(), &mut conn);
        print(&mut session, 0..pushes);
        session.route_plain(b"y", &mut conn);
        assert_eq!(yanked(&session), [lines(boundary - 2..=boundary + 1)]);
    }
}

/// r2-attach-13: copy mode paints the screen it copies from, and every way
/// out paints the live one.
#[test]
fn copy_mode_paints_the_frozen_screen() {
    for output in [
        &b"\x1b[2J\x1b[Hredrawn"[..],
        b"a\r\nb\r\nc\r\n",
        b"\x1b[?1049h\x1b[Hredrawn",
    ] {
        for leave in ["q", "y", "focus"] {
            let (mut conn, mut session) = copying_numbered("cm-paint");
            session.modals.copy_mode_auto_exit = true;
            let entry = painted(&mut session);
            session.feed_pane("%1", output, None);
            assert_eq!(painted(&mut session), entry, "{output:?}");
            match leave {
                "focus" => {
                    let x = session.renderer.pane_rect(2).expect("pane 2").x;
                    let press = format!("\x1b[<0;{};3M", x + 3);
                    session.route_stdin_bytes(&mut conn, press.as_bytes());
                }
                key => drop(session.route_plain(key.as_bytes(), &mut conn)),
            }
            assert!(!session.is_copy(), "{leave}");
            assert_ne!(painted(&mut session), entry, "{leave}: live again");
        }
    }
}

/// Pane 1 shows its live screen and follows its output again.
fn assert_live(session: &mut WindowSession) {
    session.feed_pane("%1", b"\x1b[2J\x1b[Hlive again", None);
    assert_eq!(session.renderer.scroll_offset_of(1), 0);
    assert_eq!(painted(session)[0], "live again");
}

/// r2-attach-07: copy mode stays on its pane when the focus is moved from
/// outside, and ends when the user moves it or the pane goes.
#[test]
fn copy_mode_belongs_to_its_pane() {
    let other = |session: &mut WindowSession| {
        session.feed_pane("%2", b"\x1b[2J\x1b[Hother pane\r\n", None);
    };
    let (mut conn, mut session) = copying_numbered("cm-pane-push");
    other(&mut session);
    session.route_plain(b"gg10j", &mut conn);
    session.renderer.focus(2);
    print(&mut session, 0..7);
    session.route_plain(b"y", &mut conn);
    assert_eq!(yanked(&session), [lines(10..=10)]);
    session.route_plain(b"q", &mut conn);
    assert_live(&mut session);

    for way in ["click", "o", "gone"] {
        let (mut conn, mut session) = copying_numbered("cm-pane-user");
        other(&mut session);
        session.route_plain(b"gg", &mut conn);
        match way {
            "click" => {
                let x = session.renderer.pane_rect(2).expect("pane 2").x;
                let press = format!("\x1b[<0;{};3M", x + 3);
                session.route_stdin_bytes(&mut conn, press.as_bytes());
            }
            "o" => drop(chord(&mut session, &mut conn, b'o')),
            _ => {
                session.install_layout(parse_layout("80x24,0,0,2").expect("parses"), &[]);
            }
        }
        assert!(!session.is_copy(), "{way}");
        session.route_plain(b"y", &mut conn);
        assert!(yanked(&session).is_empty(), "{way}: {:?}", yanked(&session));
        if way != "gone" {
            assert_live(&mut session);
        }
    }
}

/// Pane 1 with a full history.
fn fill_history(session: &mut WindowSession) {
    print(session, 0..10_100);
    session.renderer.focus(1);
}

/// r2-attach-02: with a full history, a scrolled view, a copy-mode selection
/// and a mouse selection stay on their text while lines are evicted.
#[test]
fn a_full_history_keeps_views_and_selections_on_their_text() {
    let (_rx, mut conn, mut session) = two_pane_session("cm-full", FakeScript::default());
    fill_history(&mut session);
    let rect = session.renderer.pane_rect(1).expect("pane 1");
    assert!(session.renderer.wheel_scroll(rect.x + 1, rect.y + 1, 60));
    let view = painted(&mut session);
    print(&mut session, 20_000..20_032);
    assert_eq!(painted(&mut session), view, "the wheel view");
    session.renderer.exit_scroll_mode(1);

    let len = session.renderer.pane_terminal(1).expect("pane");
    let line = len.active_grid().scrollback_len() - 50;
    session.renderer.set_selection(Some(Selection::Chars {
        pane: 1,
        anchor: (line, 0),
        head: (line, 20),
    }));
    let dragged = session.renderer.selection_text().expect("selected");
    print(&mut session, 30_000..30_032);
    assert_eq!(session.renderer.selection_text(), Some(dragged));
    session.renderer.set_selection(None);

    chord(&mut session, &mut conn, b'[');
    session.modals.copy_mode_auto_exit = false;
    session.route_plain(b"50kV", &mut conn);
    session.route_plain(b"y", &mut conn);
    let want = yanked(&session);
    session.notify.outbox.clear();
    session.route_plain(b"V", &mut conn);
    print(&mut session, 40_000..40_032);
    session.route_plain(b"y", &mut conn);
    assert_eq!(yanked(&session), want, "the copy-mode selection");
}

/// r2-attach-10: a visit to the alternate screen, with or without ED 3 there,
/// leaves a scrolled view of the main screen and a copy-mode position alone.
#[test]
fn the_alternate_screen_leaves_a_scrolled_view_alone() {
    const ENTER: &[u8] = b"\x1b[?1049h";
    for writes in [
        &[ENTER, b"\x1b[?1049l"][..],
        &[b"\x1b[?1049h\x1b[?1049l"],
        &[ENTER, b"\x1b[3J", b"\x1b[?1049l"],
        &[b"\x1b[?1049h\x1b[3J\x1b[?1049l"],
    ] {
        let (_rx, mut conn, mut session) = two_pane_session("cm-alt-view", FakeScript::default());
        copy_lines(&mut session, 200);
        let rect = session.renderer.pane_rect(1).expect("pane 1");
        assert!(session.renderer.wheel_scroll(rect.x + 1, rect.y + 1, 60));
        let view = painted(&mut session);
        for &write in writes {
            session.feed_pane("%1", write, None);
        }
        assert_eq!(painted(&mut session), view, "{writes:?}");

        chord(&mut session, &mut conn, b'[');
        session.modals.copy_mode_auto_exit = false;
        session.route_plain(b"gg10j", &mut conn);
        for &write in writes {
            session.feed_pane("%1", write, None);
        }
        session.route_plain(b"y", &mut conn);
        assert_eq!(yanked(&session), [lines(10..=10)], "{writes:?}");
    }
}

const SHORT_LAYOUT: &str = "0000,80x12,0,0{40x12,0,0,1,40x12,40,0,2}";

/// Whether pane 1 paints a reversed cell: copy mode's cursor, with no selection.
fn cursor_painted(session: &mut WindowSession) -> bool {
    session.renderer.render_frame();
    let rect = session.renderer.pane_rect(1).expect("pane 1");
    (rect.y..rect.y + rect.height).any(|y| {
        (rect.x..rect.x + rect.width).any(|x| {
            session.renderer.frames.buffer[(x, y)]
                .style()
                .add_modifier
                .contains(ratatui::style::Modifier::REVERSED)
        })
    })
}

/// r3-attach-02: a pane that gets shorter under copy mode still shows the
/// whole frozen screen: the view follows the cursor at once and on every
/// motion, and `y` copies a row that is painted.
#[test]
fn copy_mode_follows_the_cursor_in_a_shorter_pane() {
    for (alt, count, last) in [(false, 60, 59), (false, 23, 22), (true, 23, 22)] {
        let case = format!("alt {alt}, {count} lines");
        let mut script = FakeScript::default();
        // A refused replay keeps the history this mirror holds.
        script.failing.insert("refresh-client -t %1".to_string());
        let (_rx, mut conn, mut session) = two_pane_session("cm-short", script);
        if alt {
            session.renderer.feed_output(1, b"\x1b[?1049h");
        }
        for i in 0..count {
            let end = if i + 1 < count { "\r\n" } else { "\r\n\x1b[K" };
            session
                .renderer
                .feed_output(1, format!("line {i:02}{end}").as_bytes());
        }
        session.renderer.focus(1);
        chord(&mut session, &mut conn, b'[');
        session.modals.copy_mode_auto_exit = false;
        session.install_layout(parse_layout(SHORT_LAYOUT).expect("parses"), &[]);
        session.replay_panes(&mut conn, &[1]);
        assert!(cursor_painted(&mut session), "after the resize: {case}");
        for keys in [&b"gg"[..], b"G"] {
            session.route_plain(keys, &mut conn);
            assert!(cursor_painted(&mut session), "{keys:?}: {case}");
        }
        session.route_plain(b"ky", &mut conn);
        let want = format!("line {last:02}");
        assert_eq!(yanked(&session), [format!("{want}\n")], "{case}");
        assert!(painted(&mut session).contains(&want), "{case}");
    }
}

/// A pane that grows under copy mode shows the frozen rows and then blanks,
/// and output does not move the view, in a shorter pane either.
#[test]
fn the_frozen_view_stays_put_after_a_resize() {
    let (_rx, mut conn, mut session) = two_pane_session("cm-resized", FakeScript::default());
    session.install_layout(parse_layout(SHORT_LAYOUT).expect("parses"), &[]);
    copy_lines(&mut session, 60);
    chord(&mut session, &mut conn, b'[');
    let view = painted(&mut session);
    print(&mut session, 0..5);
    assert_eq!(painted(&mut session), view, "output");
    session.install_layout(parse_layout(TWO_PANE_LAYOUT).expect("parses"), &[]);
    let rows = painted(&mut session);
    assert_eq!(rows[0], "line 49");
    assert_eq!(rows[10], "line 59");
    assert!(rows[11..].iter().all(String::is_empty), "{rows:?}");
}

/// Copy mode at the buffer top, `keys` typed: the cursor and the status flash.
fn after_search(keys: &[u8]) -> (usize, String) {
    let (mut conn, mut session) = copying_numbered("cm-miss");
    session.route_plain(b"gg", &mut conn);
    session.route_plain(keys, &mut conn);
    let flash = session.chrome.flash_text().unwrap_or_default().to_string();
    (session.copy_state().cursor_absolute_line, flash)
}

/// r3-attach-06: a search that finds nothing leaves no matches of an earlier
/// one to walk, and a cancelled one leaves the earlier search as it was.
#[test]
fn a_missed_or_cancelled_search_keeps_no_other_searchs_matches() {
    for walk in ["n", "N"] {
        let got = after_search(format!("/line 1\r/nothing\r{walk}").as_bytes());
        assert_eq!(got, (10, "no matches: nothing".to_string()), "{walk}");
    }
    for cancel in [&b"?\x1b"[..], b"?x\x1b", b"?\r"] {
        let keys = [&b"/line 1\r"[..], cancel, b"n"].concat();
        assert_eq!(after_search(&keys), (11, "match 2 of 10".to_string()));
    }
    assert_eq!(after_search(b"/x\x1bn").1, "no search");
}

/// The status row as the host holds it, after the diffs so far.
fn status_after(row: &mut [String], session: &mut WindowSession) -> String {
    for (x, _, cell) in session.chrome.status_row.diff() {
        row[usize::from(x)] = cell.symbol().to_string();
    }
    row.concat()
}

/// r4-new-code-05: the COPY badge goes with copy mode, however it is left.
#[test]
fn leaving_copy_mode_redraws_the_status_row() {
    for leave in ["q", "esc", "modal"] {
        let (_rx, mut conn, mut session) = two_pane_session("cm-badge", FakeScript::default());
        let mut row = vec![" ".to_string(); 80];
        chord(&mut session, &mut conn, b'[');
        assert!(status_after(&mut row, &mut session).contains("COPY"));
        match leave {
            "q" => drop(session.route_plain(b"q", &mut conn)),
            "esc" => session.leave_copy_mode(),
            _ => session.enter_resize(),
        }
        let after = status_after(&mut row, &mut session);
        assert!(!after.contains("COPY"), "{leave}: {after:?}");
    }
}

/// r4-new-code-05: a V-LINE selection the cleared history took goes from
/// the status row too.
#[test]
fn a_cleared_history_redraws_the_copy_badge() {
    let (_rx, mut conn, mut session) = two_pane_session("cm-badge-ed3", FakeScript::default());
    copy_lines(&mut session, 60);
    chord(&mut session, &mut conn, b'[');
    session.route_plain(b"g", &mut conn);
    session.route_plain(b"g", &mut conn);
    session.route_plain(b"V", &mut conn);
    let mut row = vec![" ".to_string(); 80];
    assert!(status_after(&mut row, &mut session).contains("V-LINE"));

    session.feed_pane("%1", b"\x1b[3J", None);

    let after = status_after(&mut row, &mut session);
    assert!(!after.contains("V-LINE"), "{after:?}");
}

/// A count too large for the arithmetic ends at the edge the motion heads
/// for, not somewhere else.
#[test]
fn a_huge_count_stops_at_the_edge() {
    use super::copy_mode::CopyModeState;
    let mut state = CopyModeState::new();
    state.enter(5, 3, 40, 10, 100);
    let (last_line, last_col) = (state.max_line(), 39);
    for _ in 0..40 {
        state.push_count_digit(9);
    }
    assert_eq!(state.count, Some(usize::MAX), "the typed count saturates");

    type Motion = fn(&mut CopyModeState);
    let motions: [(&str, Motion, usize, usize); 7] = [
        ("j", CopyModeState::move_down, last_line, 5),
        ("l", CopyModeState::move_right, 103, last_col),
        ("ctrl-d", CopyModeState::half_page_down, last_line, 5),
        ("ctrl-f", CopyModeState::page_down, last_line, 5),
        ("ctrl-u", CopyModeState::half_page_up, 0, 5),
        ("ctrl-b", CopyModeState::page_up, 0, 5),
        ("k", CopyModeState::move_up, 0, 5),
    ];
    for (name, motion, line, col) in motions {
        state.cursor_absolute_line = 103;
        state.cursor_col = 5;
        state.count = Some(usize::MAX);
        motion(&mut state);
        assert_eq!(
            (state.cursor_absolute_line, state.cursor_col),
            (line, col),
            "{name}"
        );
    }
    state.goto_line(usize::MAX);
    assert_eq!(state.cursor_absolute_line, last_line, "G");
}

/// Feed pane 1 the lines `range`, every `every`th one ending in `HIT`.
fn print_hits(session: &mut WindowSession, range: std::ops::Range<usize>, every: usize) {
    for i in range {
        let hit = if i % every == 1 { " HIT" } else { "" };
        let line = format!("\r\nN{i:05}{hit}");
        session.feed_pane("%1", line.as_bytes(), None);
    }
}

/// `n` once per match: each stop is on a line that holds `HIT`.
fn assert_walk_reads_hits(
    session: &mut WindowSession,
    conn: &mut crate::mux::attach::conn::AttachConn,
) {
    let count = session.modals.scroll_matches.len();
    assert!(count > 0, "matches are left");
    for _ in 0..=count {
        session.route_plain(b"n", conn);
        let line = session.copy_state().cursor_absolute_line;
        let text = session.copy_line_text(line);
        let flash = session.chrome.flash_text().unwrap_or_default().to_string();
        assert!(text.contains("HIT"), "{flash}: line {line} is {text:?}");
    }
}

/// r6-attach-17: a match the full history dropped leaves the list.
#[test]
fn an_evicted_match_leaves_the_search() {
    let (_rx, mut conn, mut session) = two_pane_session("cm-evicted", FakeScript::default());
    print_hits(&mut session, 0..12_000, 2000);
    session.renderer.focus(1);
    chord(&mut session, &mut conn, b'[');
    session.route_plain(b"/HIT\r", &mut conn);
    let before = session.modals.scroll_matches.len();
    assert_walk_reads_hits(&mut session, &mut conn);
    // Walk to the last match, so that the index outlives the list.
    session.route_plain(b"GN", &mut conn);
    print_hits(&mut session, 12_000..15_000, usize::MAX);
    assert!(session.modals.scroll_matches.len() < before, "some dropped");
    assert!(session.modals.scroll_match_ix < session.modals.scroll_matches.len());
    assert_walk_reads_hits(&mut session, &mut conn);
}

/// r6-attach-17: a cleared history takes only the matches that stood in it.
#[test]
fn a_cleared_history_keeps_the_matches_on_the_screen() {
    let (_rx, mut conn, mut session) = two_pane_session("cm-ed3-hits", FakeScript::default());
    print_hits(&mut session, 0..60, 4);
    session.renderer.focus(1);
    chord(&mut session, &mut conn, b'[');
    session.route_plain(b"?HIT\r", &mut conn);
    let before = session.modals.scroll_matches.len();
    session.feed_pane("%1", b"\x1b[3J", None);
    let left = session.modals.scroll_matches.len();
    assert!(left > 0 && left < before, "{left} of {before}");
    assert!(session.modals.scroll_match_ix < left);
    assert_walk_reads_hits(&mut session, &mut conn);
}

/// r6-attach-01: every command that is not a count digit, or the first key
/// of a two-key sequence, ends the count typed before it.
#[test]
fn a_command_that_takes_no_count_ends_it() {
    use par_term_emu_core::keyboard::modifiers::CTRL;
    let bytes: [&[u8]; 17] = [
        b"$", b"^", b"gg", b"H", b"M", b"L", b"v", b"V", b"y", b"n", b"N", b"ma", b"'a", b"gx",
        b"z", b"/x\r", b"\x16",
    ];
    let keys = [
        TermKeyEvent::functional(TermKey::Home, 0),
        TermKeyEvent::functional(TermKey::End, 0),
        TermKeyEvent::char_('v', CTRL),
        TermKeyEvent::functional(TermKey::Escape, 0),
    ];
    let (_rx, mut conn, mut session) = two_pane_session("cm-count", FakeScript::default());
    copy_lines(&mut session, 60);
    chord(&mut session, &mut conn, b'[');
    session.modals.copy_mode_auto_exit = false;
    let mut kept = Vec::new();
    for command in bytes {
        session.route_plain(b"3", &mut conn);
        assert_eq!(session.copy_state().count, Some(3));
        session.route_plain(command, &mut conn);
        if session.copy_state().count.is_some() {
            kept.push(format!("{:?}", String::from_utf8_lossy(command)));
        }
        session.modals.with_copy_state(|s| s.count = None);
    }
    for key in keys {
        // Escape ends a visual mode and stays in copy mode.
        session.route_plain(b"v3", &mut conn);
        session.route_key(&mut conn, &key);
        if session.copy_state().count.is_some() {
            kept.push(format!("key {:?} {}", key.key(), key.modifiers));
        }
        session.modals.with_copy_state(|s| {
            s.count = None;
            s.clear_visual();
        });
    }
    assert_eq!(kept, Vec::<String>::new());
}

/// r7-attach-03: every key that is not the second one of `g`, `m` or `'`
/// ends the sequence.
#[test]
fn a_functional_or_control_key_ends_a_two_key_sequence() {
    use par_term_emu_core::keyboard::modifiers::CTRL;
    let mut keys: Vec<TermKeyEvent> = [
        TermKey::Up,
        TermKey::Down,
        TermKey::Left,
        TermKey::Right,
        TermKey::PageUp,
        TermKey::PageDown,
        TermKey::Home,
        TermKey::End,
        TermKey::Escape,
    ]
    .into_iter()
    .map(|key| TermKeyEvent::functional(key, 0))
    .collect();
    keys.extend(['d', 'u', 'f', 'v'].map(|c| TermKeyEvent::char_(c, CTRL)));
    let (_rx, mut conn, mut session) = two_pane_session("cm-pending", FakeScript::default());
    copy_lines(&mut session, 60);
    chord(&mut session, &mut conn, b'[');
    session.modals.copy_mode_auto_exit = false;
    let mut kept = Vec::new();
    for first in [b"g", b"m", b"'"] {
        let pending = |session: &mut WindowSession| {
            let s = session.copy_state();
            s.pending_g || s.pending_mark_set || s.pending_mark_goto
        };
        for byte in (0u8..0x20).chain([0x7f]) {
            session.route_plain(first, &mut conn);
            assert!(pending(&mut session));
            session.copy_mode_byte(byte);
            if pending(&mut session) {
                kept.push(format!("{first:?} byte {byte:#x}"));
            }
            session.modals.with_copy_state(|s| s.clear_visual());
        }
        for key in &keys {
            // Escape ends a visual mode and stays in copy mode.
            if key.key() == TermKey::Escape {
                session.route_plain(b"v", &mut conn);
            }
            session.route_plain(first, &mut conn);
            assert!(pending(&mut session));
            session.route_key(&mut conn, key);
            if pending(&mut session) {
                kept.push(format!("{first:?} key {:?}", key.key()));
            }
            session.modals.with_copy_state(|s| s.clear_visual());
        }
    }
    assert_eq!(kept, Vec::<String>::new());
}

/// r7-attach-03: after `m` or `'`, `q` names the mark and does not leave.
#[test]
fn q_is_a_mark_name() {
    let (_rx, mut conn, mut session) = two_pane_session("cm-mark-q", FakeScript::default());
    copy_lines(&mut session, 60);
    chord(&mut session, &mut conn, b'[');
    session.route_plain(b"mq", &mut conn);
    let marked = session.copy_state().cursor_absolute_line;
    session.route_plain(b"kk'q", &mut conn);
    assert!(session.is_copy());
    assert_eq!(session.copy_state().cursor_absolute_line, marked);
    session.route_plain(b"q", &mut conn);
    assert!(!session.is_copy());
}
