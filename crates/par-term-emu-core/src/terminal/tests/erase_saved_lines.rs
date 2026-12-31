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
                    include_scrollback: true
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
