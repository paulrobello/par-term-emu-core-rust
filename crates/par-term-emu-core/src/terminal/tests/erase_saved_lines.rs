//! ED 3 erases the saved lines and what belongs to them; the screen stays.

use crate::terminal::Terminal;
use crate::zone::ZoneType;

const ERASES: [&[u8]; 2] = [b"\x1b[3J", b"\x1b[?3J"];

fn cycle(t: &mut Terminal, i: usize) {
    t.process(format!("\x1b]133;A\x07$ \x1b]133;B\x07cmd{i}").as_bytes());
    t.start_command_execution(format!("cmd{i}"));
    t.process(format!("\r\n\x1b]133;C;cmd{i}\x07out{i}\r\n").as_bytes());
    t.process(b"\x1b]133;D;0\x07");
    t.end_command_execution(Some(0));
}

fn zone_texts(t: &Terminal, from: usize) -> Vec<(usize, usize, String)> {
    t.get_zones()
        .iter()
        .filter(|z| z.abs_row_start >= from)
        .map(|z| {
            let text = t.get_zone_text(z.abs_row_start).unwrap_or_default();
            (z.abs_row_start - from, z.abs_row_end - from, text)
        })
        .collect()
}

fn outputs(t: &Terminal) -> Vec<(String, String)> {
    t.get_command_outputs()
        .into_iter()
        .map(|o| (o.command, o.output))
        .collect()
}

#[test]
fn ed3_keeps_the_screen_and_what_points_into_it() {
    for erase in ERASES {
        for history in [1000, 8] {
            let what = format!("{} history {history}", erase.escape_ascii());
            let mut t = Terminal::with_scrollback(40, 6, history);
            for i in 0..10 {
                cycle(&mut t, i);
            }
            let top = t.grid().total_lines_scrolled();
            assert!(top > 0, "{what}");
            let (screen, cursor) = (t.content(), *t.cursor());
            let zones = zone_texts(&t, top);
            assert!(!zones.is_empty(), "{what}");

            t.process(erase);

            assert_eq!(t.content(), screen, "{what}");
            assert_eq!((t.cursor().col, t.cursor().row), (cursor.col, cursor.row));
            assert_eq!(t.grid().scrollback_len(), 0, "{what}");
            assert_eq!(t.grid().total_lines_scrolled(), 0, "{what}");
            assert_eq!(zone_texts(&t, 0), zones, "{what}");
            let kept = outputs(&t);
            assert_eq!(kept[0], ("cmd9".into(), "out9".into()), "{what}");
            for (command, output) in kept {
                let want = command.replace("cmd", "out");
                assert!(output.is_empty() || output == want, "{what}: {command}");
            }

            for i in 10..14 {
                cycle(&mut t, i);
            }
            assert_eq!(outputs(&t)[0].1, "out13", "{what}");
            let last = zone_texts(&t, 0).pop().unwrap();
            assert_eq!(last.2.trim_end(), "out13", "{what}");
        }
    }
}

#[test]
fn ed3_cuts_a_zone_at_the_first_screen_row() {
    let mut t = Terminal::with_scrollback(40, 4, 100);
    t.start_command_execution("seq".to_string());
    t.process(b"\x1b]133;C;seq\x07a\r\nb\r\nc\r\nd\r\ne\r\nf\r\n\x1b]133;D;0\x07");
    t.end_command_execution(Some(0));
    t.process(b"\x1b[3J");
    let zone = t.get_zones()[0].clone();
    assert_eq!((zone.zone_type, zone.abs_row_start), (ZoneType::Output, 0));
    assert_eq!(t.get_zone_text(0).unwrap().trim_end(), "d\ne\nf");
    assert!(
        t.get_command_output(0).is_none(),
        "its first lines are gone"
    );
}

#[test]
fn ed3_keeps_a_command_that_printed_nothing_on_the_screen() {
    let mut t = Terminal::with_scrollback(40, 2, 100);
    t.process(b"a\r\nb\r\n");
    t.start_command_execution("true".to_string());
    t.process(b"\x1b]133;C;true\x07\x1b]133;D;0\x07");
    t.end_command_execution(Some(0));
    t.process(b"\r\n\x1b[3J");
    assert_eq!(t.get_command_output(0).unwrap().output, "");
}

#[test]
fn ed3_drops_the_bookmarks_of_saved_lines() {
    let mut t = Terminal::with_scrollback(20, 3, 100);
    t.process(b"a\r\nb\r\nc\r\nd\r\ne");
    t.add_bookmark(-1, None);
    let kept = t.add_bookmark(1, None);
    t.process(b"\x1b[3J");
    let rows: Vec<_> = t.get_bookmarks().iter().map(|b| (b.id, b.row)).collect();
    assert_eq!(rows, [(kept, 1)]);
}

/// A one-cell red Kitty image at the cursor.
fn image(id: u32) -> Vec<u8> {
    format!("\x1b_Ga=T,f=32,s=1,v=1,i={id},q=2,C=1;/wAA/w==\x1b\\").into_bytes()
}

fn ids(t: &Terminal) -> Vec<u32> {
    t.all_graphics()
        .iter()
        .map(|g| g.kitty_image_id.unwrap())
        .collect()
}

#[test]
fn ed3_removes_the_images_of_saved_lines_only() {
    let mut t = Terminal::with_scrollback(20, 4, 100);
    t.process(&image(1));
    t.process(b"\x1b[4;1H\n\n");
    t.process(&image(2));
    assert_eq!(t.scrollback_graphics_count(), 1);
    t.process(b"\x1b[3J");
    assert_eq!(t.scrollback_graphics_count(), 0);
    assert_eq!(ids(&t), [2]);
}

/// An image half in the history stays on screen as it was, and goes when its
/// rows leave: the line it was anchored to is gone.
#[test]
fn ed3_keeps_the_visible_part_of_an_image_cut_by_the_history() {
    let mut t = Terminal::with_scrollback(20, 8, 100);
    // 4 cells high at the 10x20 default.
    let pixels = "A".repeat(427) + "=";
    t.process(format!("\x1b_Ga=T,f=32,s=1,v=80,i=1,q=2,C=1;{pixels}\x1b\\").as_bytes());
    let rows = t.all_graphics()[0].height_in_rows(1, 2);
    t.process(b"\x1b[8;1H\n");
    let before = (
        t.all_graphics()[0].position,
        t.all_graphics()[0].scroll_offset_rows,
    );
    assert_eq!(before.1, 1);
    t.process(b"\x1b[3J");
    let after = (
        t.all_graphics()[0].position,
        t.all_graphics()[0].scroll_offset_rows,
    );
    assert_eq!(after, before);
    t.process("\n".repeat(rows).as_bytes());
    assert_eq!(ids(&t), [0u32; 0]);
    assert_eq!(t.scrollback_graphics_count(), 0);
}

#[test]
fn ed3_on_the_alternate_screen_leaves_the_primary_screen_alone() {
    let mut t = Terminal::with_scrollback(40, 4, 100);
    t.process(&image(1));
    for i in 0..5 {
        cycle(&mut t, i);
    }
    t.add_bookmark(-1, None);
    let state = |t: &Terminal| {
        (
            t.content(),
            t.grid().scrollback_len(),
            t.grid().total_lines_scrolled(),
            zone_texts(t, 0),
            outputs(t),
            t.get_bookmarks().len(),
            t.scrollback_graphics_count(),
        )
    };
    let before = state(&t);
    for erase in ERASES {
        t.process(b"\x1b[?1049hALT");
        t.process(erase);
        assert_eq!(t.content().trim(), "ALT");
        t.process(b"\x1b[?1049l");
        assert_eq!(state(&t), before);
    }
}

#[test]
fn ed3_redraws_and_restores() {
    let mut t = Terminal::with_scrollback(40, 6, 100);
    for i in 0..8 {
        cycle(&mut t, i);
    }
    let gen = t.active_grid().generation();
    t.process(b"\x1b[3J");
    assert_eq!(t.active_grid().damage_indices(gen).count(), 6);
    let mut restored = Terminal::with_scrollback(40, 6, 100);
    restored.restore_from_snapshot(t.capture_snapshot());
    assert_eq!(restored.content(), t.content());
    assert_eq!(zone_texts(&restored, 0), zone_texts(&t, 0));
}

#[test]
fn ed3_reports_cleared_history_only_on_the_primary_screen() {
    let cleared = |t: &mut Terminal| {
        t.poll_events().iter().any(|event| {
            matches!(
                event,
                crate::terminal::TerminalEvent::ScreenCleared {
                    include_scrollback: true,
                    ..
                }
            )
        })
    };
    let mut t = Terminal::with_scrollback(40, 6, 100);
    for erase in [&b"\x1b[3J"[..], b"\x1b[?3J"] {
        t.process(erase);
        assert!(cleared(&mut t), "{erase:?} on the primary screen");
        t.process(b"\x1b[?1049h");
        t.process(erase);
        assert!(!cleared(&mut t), "{erase:?} on the alternate screen");
        t.process(b"\x1b[?1049l");
    }
}

/// r7-graphics-01: ED 2 keeps the history lines, so it keeps their images.
#[test]
fn ed2_keeps_the_images_in_the_history() {
    const SIXEL: &[u8] = b"\x1bPq#1;2;100;0;0#1~~~~~~\x1b\\";
    for seq in [b"\x1b[2J".as_slice(), b"\x1b[?2J"] {
        let what = seq.escape_ascii().to_string();
        let mut t = Terminal::with_scrollback(20, 5, 100);
        t.process(SIXEL);
        t.process(&b"line\r\n".repeat(8));
        t.process(SIXEL);
        let counts = |t: &Terminal| (t.graphics_count(), t.all_scrollback_graphics().len());
        assert_eq!(counts(&t), (1, 1), "{what}");
        t.process(seq);
        assert_eq!(counts(&t), (0, 1), "{what}");
        t.process(b"\x1b[3J");
        assert_eq!(counts(&t), (0, 0), "{what}");
    }
}

fn clears(t: &mut Terminal) -> Vec<(bool, usize, usize)> {
    t.poll_screen_clears()
        .iter()
        .map(|c| (c.include_scrollback, c.lines_dropped, c.screen_top_row))
        .collect()
}

/// `n` lines, each ending in a line feed: on a 4 row screen `n - 3` leave it.
fn lines(n: usize) -> Vec<u8> {
    b"line\r\n".repeat(n)
}

#[test]
fn ed3_counts_the_lines_of_output_in_the_same_call() {
    for erase in ERASES {
        let mut t = Terminal::with_scrollback(20, 4, 100);
        t.process(&[&lines(10), erase].concat());
        assert_eq!(clears(&mut t), [(true, 7, 7)]);
    }
}

#[test]
fn each_ed3_of_one_call_has_its_own_counts() {
    let mut t = Terminal::with_scrollback(20, 4, 100);
    t.process(&[&lines(10)[..], b"\x1b[3J", &lines(5), b"\x1b[3J\x1b[3J"].concat());
    assert_eq!(clears(&mut t), [(true, 7, 7), (true, 5, 5), (true, 0, 0)]);
}

#[test]
fn ed3_counts_differ_once_the_history_is_capped() {
    let mut t = Terminal::with_scrollback(20, 4, 5);
    t.process(&[&lines(20)[..], b"\x1b[3J"].concat());
    assert_eq!(clears(&mut t), [(true, 5, 17)]);
    let mut t = Terminal::with_scrollback(20, 4, 0);
    t.process(&[&lines(20)[..], b"\x1b[3J"].concat());
    assert_eq!(clears(&mut t), [(true, 0, 17)]);
}

#[test]
fn full_reset_counts_the_primary_history() {
    for before in [&b""[..], b"\x1b[?1049h\n\n\n\n\n\n"] {
        let mut t = Terminal::with_scrollback(20, 4, 5);
        t.process(&[&lines(20)[..], before, b"\x1bc"].concat());
        assert_eq!(clears(&mut t), [(true, 5, 17)], "{}", before.escape_ascii());
    }
}

#[test]
fn clears_that_keep_the_history_count_nothing() {
    let mut t = Terminal::with_scrollback(20, 4, 100);
    t.process(&[&lines(10)[..], b"\x1b[2J\x1b[?2J"].concat());
    assert_eq!(clears(&mut t), [(false, 0, 0), (false, 0, 0)]);
}

#[test]
fn both_screen_clear_polls_drain_one_queue() {
    let mut t = Terminal::with_scrollback(20, 4, 100);
    t.process(b"\x1b[3J");
    assert_eq!(t.poll_screen_cleared_events(), [true]);
    assert_eq!(t.poll_screen_clears(), []);
    t.process(b"\x1b[2J");
    assert_eq!(clears(&mut t), [(false, 0, 0)]);
    assert!(t.poll_screen_cleared_events().is_empty());
}

/// A 20x4 primary screen with zones, commands, bookmarks and an image both on
/// the screen and in the history.
fn primary_with_history() -> Terminal {
    let mut t = Terminal::with_scrollback(20, 4, 100);
    t.process(&image(1));
    for i in 0..6 {
        cycle(&mut t, i);
    }
    t.process(&image(2));
    t.add_bookmark(-1, None);
    t.add_bookmark(1, None);
    assert_eq!(t.scrollback_graphics_count(), 1);
    t
}

fn placements(t: &Terminal) -> Vec<(u32, (usize, usize))> {
    t.all_graphics()
        .iter()
        .map(|g| (g.kitty_image_id.unwrap(), g.position))
        .collect()
}

/// Everything of the primary screen a clear of its history may touch or must
/// keep.
fn primary_state(t: &Terminal) -> impl PartialEq + std::fmt::Debug {
    (
        (t.content(), t.cursor().col, t.cursor().row),
        (t.grid().scrollback_len(), t.scrollback_graphics_count()),
        placements(t),
        zone_texts(t, 0),
        outputs(t),
        t.get_bookmarks().iter().map(|b| b.row).collect::<Vec<_>>(),
    )
}

#[test]
fn host_clear_on_the_primary_screen_is_ed3() {
    let (mut by_program, mut by_host) = (primary_with_history(), primary_with_history());
    by_program.poll_events();
    by_host.poll_events();
    by_program.process(b"\x1b[3J");
    by_host.clear_primary_scrollback();
    assert_eq!(primary_state(&by_host), primary_state(&by_program));
    assert_eq!(by_host.poll_events(), by_program.poll_events());
}

#[test]
fn host_clear_reaches_the_primary_behind_the_alternate_screen() {
    let mut t = primary_with_history();
    let mut want = primary_with_history();
    want.process(b"\x1b[3J");
    let counts = (
        true,
        t.grid().scrollback_len(),
        t.grid().total_lines_scrolled(),
    );
    assert!(counts.1 > 0);

    t.process(b"\x1b[?1049h\x1b[HALT\r\n");
    t.process(&image(3));
    let alternate = |t: &Terminal| (t.content(), t.cursor().col, t.cursor().row, placements(t));
    let shown = alternate(&t);
    t.poll_events();
    let generation = t.damage_generation();

    t.clear_primary_scrollback();

    assert_eq!(alternate(&t), shown);
    assert_eq!(t.dirty_rows_since(generation).count(), 0);
    let events = t.poll_events();
    assert!(events
        .iter()
        .any(|e| matches!(e, crate::terminal::TerminalEvent::ZoneScrolledOut { .. })));
    let cleared: Vec<_> = events
        .iter()
        .filter_map(|e| match *e {
            crate::terminal::TerminalEvent::ScreenCleared {
                include_scrollback,
                lines_dropped,
                screen_top_row,
                ..
            } => Some((include_scrollback, lines_dropped, screen_top_row)),
            _ => None,
        })
        .collect();
    assert_eq!(cleared, [counts]);

    t.process(b"\x1b[?1049l");
    assert_eq!(primary_state(&t), primary_state(&want));
}

#[test]
fn host_clear_without_history_still_reports() {
    for enter in [&b""[..], b"\x1b[?1049h"] {
        let mut t = Terminal::with_scrollback(20, 4, 100);
        t.process(enter);
        t.poll_events();
        t.clear_primary_scrollback();
        assert_eq!(clears(&mut t), [(true, 0, 0)], "{}", enter.escape_ascii());
    }
}

/// An alternate screen image placed relative to one in the primary history,
/// cleared with either screen shown. Mode 47 keeps the alternate screen.
#[test]
fn host_clear_keeps_an_alternate_image_hung_from_the_history() {
    for leave in [&b""[..], b"\x1b[?47l"] {
        let what = leave.escape_ascii().to_string();
        let mut t = Terminal::with_scrollback(20, 4, 100);
        t.process(&image(1));
        t.process(b"\x1b[4;1H\n\n\x1b[?47h\x1b[2;3H");
        t.process(b"\x1b_Ga=T,f=32,s=1,v=1,i=2,P=1,q=2,C=1;/wAA/w==\x1b\\");
        assert_eq!(t.scrollback_graphics_count(), 1, "{what}");
        let shown = placements(&t);
        assert_eq!(shown.len(), 1, "{what}");
        t.process(leave);
        t.clear_primary_scrollback();
        t.process(b"\x1b[?47h");
        assert_eq!(placements(&t), shown, "{what}");
        assert_eq!(t.scrollback_graphics_count(), 0, "{what}");
    }
}

#[test]
fn host_clear_calls_observers_before_it_returns() {
    #[derive(Default)]
    struct Clears(std::sync::atomic::AtomicUsize);
    impl crate::observer::TerminalObserver for Clears {
        fn on_event(&self, event: &crate::terminal::TerminalEvent) {
            if matches!(event, crate::terminal::TerminalEvent::ScreenCleared { .. }) {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }
    }
    let seen = std::sync::Arc::new(Clears::default());
    let mut t = Terminal::with_scrollback(20, 4, 100);
    t.add_observer(seen.clone());
    t.clear_primary_scrollback();
    assert_eq!(seen.0.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// An alternate screen not written since the switch has the older generation
/// counter, which the clear of the primary grid must not pass.
#[test]
fn host_clear_leaves_later_alternate_writes_as_damage() {
    let mut t = Terminal::with_scrollback(20, 4, 100);
    t.process(b"\x1b[?1049h");
    t.clear_primary_scrollback();
    let generation = t.damage_generation();
    t.process(b"x");
    assert_eq!(t.dirty_rows_since(generation).count(), 1);
}

/// `(include_scrollback, alternate)` of each pending `ScreenCleared`.
fn cleared_screens(t: &mut Terminal) -> Vec<(bool, bool)> {
    t.poll_screen_clears()
        .iter()
        .map(|c| (c.include_scrollback, c.alternate))
        .collect()
}

/// The sequences that show the main and the alternate screen first.
const SCREENS: [(&[u8], bool); 2] = [(b"", false), (b"\x1b[?1049h", true)];

#[test]
fn a_screen_erase_names_the_screen_in_use() {
    for (enter, alternate) in SCREENS {
        for erase in [&b"\x1b[2J"[..], b"\x1b[?2J"] {
            let mut t = Terminal::with_scrollback(20, 4, 100);
            t.process(enter);
            t.process(erase);
            let what = [enter, erase].concat().escape_ascii().to_string();
            assert_eq!(cleared_screens(&mut t), [(false, alternate)], "{what}");
        }
    }
}

/// ED 3 on the alternate screen raises nothing; the other clears of the saved
/// lines are the main screen's whichever screen is shown.
#[test]
fn a_scrollback_clear_names_the_main_screen() {
    for (enter, alternate) in SCREENS {
        let what = enter.escape_ascii().to_string();
        let terminal = || {
            let mut t = Terminal::with_scrollback(20, 4, 100);
            t.process(&[&lines(10)[..], enter].concat());
            t
        };
        for erase in ERASES {
            let mut t = terminal();
            t.process(erase);
            let want: &[(bool, bool)] = if alternate { &[] } else { &[(true, false)] };
            assert_eq!(cleared_screens(&mut t), want, "{what}");
        }
        let mut t = terminal();
        t.clear_primary_scrollback();
        assert_eq!(cleared_screens(&mut t), [(true, false)], "{what}");
        let mut t = terminal();
        t.process(b"\x1bc");
        assert_eq!(cleared_screens(&mut t), [(true, false)], "{what}");
    }
}

#[test]
fn one_call_orders_the_clears_around_entering_the_alternate_screen() {
    let mut t = Terminal::with_scrollback(20, 4, 100);
    t.process(b"\x1b[2J\x1b[?1049h\x1b[2J");
    assert_eq!(cleared_screens(&mut t), [(false, false), (false, true)]);
}

#[test]
fn one_call_orders_the_clears_around_leaving_the_alternate_screen() {
    let mut t = Terminal::with_scrollback(20, 4, 100);
    t.process(b"\x1b[?1049h");
    t.process(b"\x1b[2J\x1b[?1049l\x1b[2J");
    assert_eq!(cleared_screens(&mut t), [(false, true), (false, false)]);
}

#[test]
fn switching_screens_raises_no_screen_clear() {
    for mode in [47, 1047, 1049] {
        let mut t = Terminal::with_scrollback(20, 4, 100);
        t.process(format!("x\x1b[?{mode}hy\x1b[?{mode}h\x1b[?{mode}l").as_bytes());
        assert_eq!(cleared_screens(&mut t), [], "{mode}");
    }
}
