//! Copy-mode integration suites (kanban card 01a1a529): entry on every
//! pane kind, the frozen snapshot's yank under continued output, block
//! selection paint, marks, and the search walk.

use super::copy_mode::VisualMode;
use super::*;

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
    session.copy_mode_input(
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
    let before = session.copy_state();
    let row = before.cursor_absolute_line - before.scrollback_len;

    session.feed_pane("%1", b"\x1b[3Ja\r\nb\r\n", None);

    let state = session.copy_state();
    assert_eq!(state.scrollback_len, 2);
    assert_eq!(state.cursor_absolute_line, row + 2);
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
