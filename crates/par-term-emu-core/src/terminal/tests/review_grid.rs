//! Kitty animation data, erases, rectangle copies, reflow and exports
//! (CORE-05, 07, 08, 09, 14, 22).

use crate::terminal::Terminal;

/// A one-pixel Kitty command for image 1.
fn kitty(control: &str, pixel: &str) -> Vec<u8> {
    format!("\x1b_G{control},q=2;{pixel}\x1b\\").into_bytes()
}

const RED: &str = "/wAA/w==";
const GREEN: &str = "AP8A/w==";

#[test]
fn deleting_an_image_frees_its_animation() {
    let mut term = Terminal::new(20, 4);
    term.process(&kitty("a=T,f=32,s=1,v=1,i=1", RED));
    term.process(&kitty("a=f,f=32,s=1,v=1,i=1", GREEN));
    assert!(term.graphics_store().get_animation(1).is_some());
    term.process(b"\x1b_Ga=d,d=I,i=1\x1b\\");
    assert!(term.graphics_store().get_animation(1).is_none());
    assert_eq!(term.graphics_store().retained_bytes(), 0);
}

#[test]
fn animation_frames_are_charged_to_the_shared_budget() {
    let mut term = Terminal::new(20, 4);
    let charged = |term: &Terminal| {
        (
            term.output_budget.budget.graphics_bytes(),
            term.graphics_store().retained_bytes(),
        )
    };
    term.process(&kitty("a=T,f=32,s=1,v=1,i=1", RED));
    term.process(&kitty("a=f,f=32,s=1,v=1,i=1", GREEN));
    let (budget, retained) = charged(&term);
    assert_eq!(budget, retained);
    term.graphics_store_mut().remove_animation(1);
    let (budget, retained) = charged(&term);
    assert_eq!(budget, retained);
}

#[test]
fn an_erase_below_or_above_ends_the_soft_wrap_of_what_it_erased() {
    for erase in ["\x1b[H\x1b[J", "\x1b[H\x1b[?J"] {
        let mut term = Terminal::new(10, 3);
        term.process(format!("0123456789ABC{erase}a\r\nb").as_bytes());
        assert!(term.content().starts_with("a\nb"), "{erase:?}");
    }
    // ED 1 from the end of the wrapped-into row erases both rows whole.
    for erase in ["\x1b[2;10H\x1b[1J", "\x1b[2;10H\x1b[?1J"] {
        let mut term = Terminal::new(10, 3);
        term.process(format!("0123456789ABC{erase}\x1b[Ha\r\nb").as_bytes());
        assert!(term.content().starts_with("a\nb"), "{erase:?}");
        assert!(!term.grid().is_line_wrapped(1), "{erase:?}");
    }
    // An ED 1 ending inside a wrapped row leaves it joined to the next.
    let mut term = Terminal::new(10, 3);
    term.process(b"0123456789ABC\x1b[1;5H\x1b[1J");
    assert!(term.grid().is_line_wrapped(0));
}

#[test]
fn a_rectangle_copy_cut_at_the_edge_keeps_its_rows_aligned() {
    let mut term = Terminal::new(8, 5);
    term.process(b"abcdefgh\r\nABCDEFGH\x1b[1;1;2;8;1;4;3;1$v");
    let row = |n: usize| {
        let line: String = term.grid().row(n).unwrap().iter().map(|c| c.c).collect();
        line
    };
    assert_eq!(row(3), "  abcdef");
    assert_eq!(row(4), "  ABCDEF");
}

#[test]
fn a_saved_full_line_cursor_stays_after_its_text_across_a_widening() {
    for (save, restore) in [("\x1b7", "\x1b8"), ("\x1b[?1049h", "\x1b[?1049l")] {
        for (before, after) in [(10, 20), (10, 11)] {
            let mut term = Terminal::with_scrollback(before, 4, 20);
            term.process(format!("0123456789{save}").as_bytes());
            term.resize(after, 4);
            term.process(format!("{restore}X").as_bytes());
            let first = term.content().lines().next().unwrap().to_string();
            assert_eq!(first, "0123456789X", "{save:?} {before}->{after}");
        }
    }
}

/// Narrowed to a width the line fills, the save waits to wrap again.
#[test]
fn a_saved_full_line_cursor_keeps_its_wrap_at_a_new_full_width() {
    let mut term = Terminal::with_scrollback(10, 4, 20);
    term.process(b"0123456789\x1b7");
    term.resize(5, 4);
    term.process(b"\x1b8X");
    let row = |n: usize| {
        let line: String = term.grid().row(n).unwrap().iter().map(|c| c.c).collect();
        line
    };
    assert_eq!([row(0), row(1), row(2)], ["01234", "56789", "X    "]);
}

#[test]
fn cell_underline_colours_survive_the_restore_sequence() {
    let mut live = Terminal::new(20, 3);
    live.process(b"\x1b[4;58;2;1;2;3mred\x1b[58;5;9mnine\x1b[59mnone\x1b[58;5;7;31mz\x1b[0m.");
    let mut replay = Terminal::new(20, 3);
    replay.process(live.export_screen_restore_sequence().as_bytes());
    let colours = |term: &Terminal| {
        let row = term.grid().row(0).unwrap();
        row.iter().map(|c| c.underline_color()).collect::<Vec<_>>()
    };
    assert_eq!(colours(&replay), colours(&live));
}

#[test]
fn wide_text_is_unchanged_after_narrow_and_back() {
    let texts = [
        "a見出し日本語テキスト",
        "見出し日本語テキスト",
        "abcd世界",
        "0123456789abcdefghij",
        "ab 世界 cd 漢字 efg",
        "x世y界z漢w字v",
        "🎉🎊ok🎉🎊ok🎉",
    ];
    for text in texts {
        let mut term = Terminal::with_scrollback(24, 20, 100);
        term.process(text.as_bytes());
        for width in [9, 24, 8, 24, 10, 24, 5, 7, 24] {
            term.resize(width, 20);
            assert_eq!(term.grid().scrollback_len(), 0);
            assert_eq!(term.export_text().trim_end(), text, "width {width}");
        }
    }
}

/// Printing leaves the same free cell a reflow does.
#[test]
fn a_wide_character_wrapping_while_printed_adds_no_space() {
    let mut term = Terminal::new(5, 4);
    term.process("abcd世界".as_bytes());
    assert_eq!(term.export_text().trim_end(), "abcd世界");
    assert!(term.export_styled().starts_with("abcd世界"));
    // A space the program printed there stays.
    let mut term = Terminal::new(5, 4);
    term.process("abcd 世界".as_bytes());
    assert_eq!(term.export_text().trim_end(), "abcd 世界");
    term.resize(12, 4);
    assert_eq!(term.export_text().trim_end(), "abcd 世界");
}

#[test]
fn cursors_follow_their_text_past_dropped_pad_cells() {
    let mut term = Terminal::new(5, 6);
    // Pads at the end of rows 0 and 1; the saved cursor is on 'b'.
    term.process("abcd世世xy界b\x1b[D\x1b7".as_bytes());
    term.process(b"cd");
    term.resize(24, 6);
    term.process(b"X");
    assert_eq!(term.export_text().trim_end(), "abcd世世xy界cdX");
    term.process(b"\x1b8Y");
    assert_eq!(term.export_text().trim_end(), "abcd世世xy界YdX");
}

#[test]
fn a_restored_snapshot_still_knows_its_pad_cells() {
    let mut term = Terminal::new(5, 4);
    term.process("abcd世界".as_bytes());
    let snapshot = term.grid().capture_snapshot();
    let mut restored = Terminal::new(5, 4);
    restored.active_grid_mut().restore_from_snapshot(&snapshot);
    restored.resize(12, 4);
    assert_eq!(restored.export_text().trim_end(), "abcd世界");
}

#[test]
fn coloured_blanks_survive_a_width_change() {
    let blue = crate::color::Color::Named(crate::color::NamedColor::Blue);
    for seq in [
        "\x1b[44mSTATUS\x1b[K\x1b[0m",
        "\x1b[44mSTATUS              \x1b[0m",
    ] {
        for cols in [21, 12] {
            let mut term = Terminal::new(20, 3);
            term.process(seq.as_bytes());
            term.resize(cols, 3);
            let grid = term.grid();
            for col in 0..cols.min(20) {
                assert_eq!(grid.get(col, 0).unwrap().bg(), blue, "{seq:?} {cols} {col}");
            }
            // Cut at the new width, never wrapped onto a second row.
            assert!(!grid.is_line_wrapped(0));
            assert_eq!(grid.get(0, 1), Some(&crate::cell::Cell::default()));
        }
    }
}

#[test]
fn a_combining_mark_on_a_trailing_blank_survives_a_width_change() {
    let mut term = Terminal::new(10, 3);
    term.process("ab  \u{301}".as_bytes());
    term.resize(11, 3);
    assert!(
        term.export_text().contains('\u{301}'),
        "{:?}",
        term.export_text()
    );
}

#[test]
fn a_saved_cursor_after_text_that_fills_the_new_width_waits_to_wrap() {
    for after in [10, 5] {
        for (save, restore) in [("\x1b7", "\x1b8"), ("\x1b[?1049h", "\x1b[?1049l")] {
            let mut term = Terminal::with_scrollback(16, 4, 20);
            term.process(format!("0123456789{save}").as_bytes());
            term.resize(after, 4);
            term.process(format!("{restore}X").as_bytes());
            assert_eq!(
                term.export_text().trim_end(),
                "0123456789X",
                "{save:?} {after}"
            );
        }
    }
    // A trailing space is text too.
    let mut term = Terminal::new(16, 4);
    term.process(b"012345678 \x1b7");
    term.resize(10, 4);
    term.process(b"\x1b8X");
    assert_eq!(term.export_text().trim_end(), "012345678 X");
    // A save parked past short text only clamps, also after another reflow.
    let mut term = Terminal::new(20, 4);
    term.process(b"ab\x1b[1;11H\x1b7");
    term.resize(16, 4);
    term.resize(10, 4);
    term.process(b"\x1b8X");
    assert_eq!(term.grid().get(9, 0).unwrap().c, 'X');
}

#[test]
fn clearing_the_screen_ends_the_wrap_into_it() {
    for clear in [
        "\x1b[H\x1b[2J",
        "\x1b[H\x1b[J",
        "\x1b[H\x1b[?2J",
        "\x1b[H\x1b[?J",
        "\x1b[2;2H\x1b[1J\x1b[H",
        "\x1b[2;2H\x1b[?1J\x1b[H",
    ] {
        let mut term = Terminal::with_scrollback(10, 3, 50);
        term.process(format!("0123456789ABCDEF\r\nx\r\ny{clear}new").as_bytes());
        let text = term.export_text();
        assert!(text.starts_with("0123456789\nnew"), "{clear:?} {text:?}");
    }
}

#[test]
fn replacing_the_continuation_row_ends_the_wrap() {
    for (name, seq) in [
        ("IL", "\x1b[2;1H\x1b[Lz"),
        ("DL", "\x1b[2;1H\x1b[Mz"),
        ("RI", "\x1b[2;4r\x1b[2;1H\x1bMz"),
        ("SU", "\x1b[2;4r\x1b[S\x1b[2;1Hz"),
        ("DECERA", "\x1b[1;1;4;10$z\x1b[Ha\r\nz"),
        ("DECERA row 2", "\x1b[2;1;2;10$z\x1b[2;1Hz"),
        ("DECFRA row 2", "\x1b[122;2;1;2;10$x"),
        ("DECCRA onto row 2", "\x1b[3;1;3;10;1;2;1$v"),
    ] {
        let mut term = Terminal::new(10, 4);
        term.process(format!("0123456789ABC\r\nnext{seq}").as_bytes());
        assert!(
            !term.grid().is_line_wrapped(0),
            "{name} {:?}",
            term.export_text()
        );
    }
    // DL also ends the wrap of the region's last row, whose continuation
    // stays below the region.
    let mut term = Terminal::new(10, 5);
    term.process(b"a\r\nb\r\n0123456789ABC\x1b[1;3r\x1b[H\x1b[M");
    assert!(!term.grid().is_line_wrapped(1), "{:?}", term.export_text());
    // Scrolling down ends the wrap of the row pushed to the region's end.
    let mut term = Terminal::new(10, 5);
    term.process(b"0123456789ABC\x1b[1;2r\x1b[T");
    assert!(!term.grid().is_line_wrapped(1), "{:?}", term.export_text());
}

/// A soft wrap made by printing at the bottom of a region still joins.
#[test]
fn a_wrap_at_the_region_bottom_still_joins() {
    let mut term = Terminal::new(10, 5);
    term.process(b"top\r\n\x1b[2;4r\x1b[4;1H0123456789ABC");
    assert!(term.grid().is_line_wrapped(2), "{:?}", term.export_text());
}

#[test]
fn decaln_ends_the_wrap_of_the_newest_history_row() {
    let mut term = Terminal::with_scrollback(10, 3, 50);
    term.process(b"0123456789ABCDEF\r\nx\r\ny\x1b#8");
    let text = term.export_text();
    assert!(text.starts_with("0123456789\nE"), "{text:?}");
}

#[test]
fn the_screen_replay_keeps_a_narrow_emoji_narrow() {
    for (cols, before, resize, after) in [
        (10, "status ok\u{26a0}\u{fe0f}", Some(20), "0123456789"),
        (
            12,
            "abcdefghijkl\x1b[?69h\x1b[1;5s\x1b[1;1H1234\u{26a0}\u{fe0f}",
            None,
            "",
        ),
        (10, "status ok\u{1f1fa}\u{1f1f8}", Some(20), "0123456789"),
        (
            10,
            "status ok\x1b[4m\u{26a0}\u{fe0f}",
            Some(20),
            "01\x1b[0m23",
        ),
    ] {
        let mut live = Terminal::new(cols, 3);
        live.process(before.as_bytes());
        if let Some(cols) = resize {
            live.resize(cols, 3);
        }
        live.process(after.as_bytes());
        let mut joiner = Terminal::new(live.size().0, 3);
        joiner.process(live.export_screen_restore_sequence().as_bytes());
        assert_eq!(screen_cells(&joiner), screen_cells(&live), "{before:?}");
    }
}

fn screen_cells(term: &Terminal) -> Vec<Vec<crate::cell::Cell>> {
    let grid = term.active_grid();
    (0..grid.rows())
        .map(|row| grid.row(row).unwrap().to_vec())
        .collect()
}

/// Narrow clusters a reflow moved to the first column or next to each other.
#[test]
fn the_screen_replay_keeps_moved_narrow_clusters() {
    for (cols, text, width) in [
        (10, "status ok\u{26a0}\u{fe0f}xy", 9),
        (4, "abc\u{1f1fa}\u{1f1f8}\u{1f1fa}z", 12),
    ] {
        let mut live = Terminal::new(cols, 4);
        live.process(text.as_bytes());
        live.resize(width, 4);
        let mut joiner = Terminal::new(width, 4);
        joiner.process(live.export_screen_restore_sequence().as_bytes());
        assert_eq!(screen_cells(&joiner), screen_cells(&live), "{text:?}");
    }
}

/// The replay of a kept-narrow cluster leaks no pen into what follows, and
/// works on a row outside the scroll region.
#[test]
fn the_screen_replay_of_a_narrow_emoji_keeps_pen_and_region() {
    for after in ["\x1b[2;1H0123", "\x1b[2;3r\x1b[1;1H"] {
        let mut live = Terminal::new(10, 3);
        live.process(b"status ok\x1b[44m\xe2\x9a\xa0\xef\xb8\x8f");
        live.resize(20, 3);
        live.process(after.as_bytes());
        let mut joiner = Terminal::new(20, 3);
        let restore = live.export_screen_restore_sequence();
        // The blanks a deletion brings in are default on every receiver.
        assert!(restore.contains("\x1b[0m\x1b[10G\x1b["), "{restore:?}");
        joiner.process(restore.as_bytes());
        assert_eq!(screen_cells(&joiner), screen_cells(&live), "{after:?}");
        for term in [&mut live, &mut joiner] {
            term.process(b"\x1b[3;1Hafter\r\nscrolled");
        }
        assert_eq!(screen_cells(&joiner), screen_cells(&live), "{after:?}");
    }
}

#[test]
fn a_cursor_after_text_that_fills_the_new_width_waits_to_wrap() {
    for after in [10, 5] {
        for (save, restore) in [("", ""), ("\x1b7", "\x1b8"), ("\x1b[?1049h", "\x1b[?1049l")] {
            let mut term = Terminal::with_scrollback(16, 4, 20);
            term.process(format!("0123456789{save}").as_bytes());
            term.resize(after, 4);
            term.process(format!("{restore}X").as_bytes());
            assert_eq!(
                term.export_text().trim_end(),
                "0123456789X",
                "{save:?} {after}"
            );
        }
    }
    // A trailing space is text too.
    let mut term = Terminal::new(16, 4);
    term.process(b"012345678 ");
    term.resize(10, 4);
    term.process(b"X");
    assert_eq!(term.export_text().trim_end(), "012345678 X");
    // A cursor parked past short text only clamps.
    let mut term = Terminal::new(16, 4);
    term.process(b"ab\x1b[1;11H");
    term.resize(10, 4);
    term.process(b"X");
    assert_eq!(term.grid().get(9, 0).unwrap().c, 'X');
}

#[test]
fn a_reflow_leaves_no_pending_wrap_without_autowrap() {
    let mut term = Terminal::new(16, 4);
    term.process(b"\x1b[?7l0123456789");
    term.resize(10, 4);
    term.process(b"X");
    assert_eq!(term.export_text().trim_end(), "012345678X");
}

/// R3-085: a line feed or SU that scrolls a region whose last row wraps into
/// the row below it ends that wrap.
#[test]
fn scrolling_a_region_ends_the_wrap_out_of_its_last_row() {
    // (region top, region bottom), 1-based: the text starts on the bottom row
    for (top, bottom) in [(1, 2), (2, 3)] {
        let at = format!("\x1b[{bottom};1H");
        for (name, seq) in [
            ("LF", format!("{at}\n")),
            ("IND", format!("{at}\x1bD")),
            ("NEL", format!("{at}\x1bE")),
            ("SU", "\x1b[S".to_string()),
            ("SU 9", "\x1b[9S".to_string()),
        ] {
            let mut term = Terminal::with_scrollback(10, 5, 50);
            term.process(format!("{at}0123456789ABC\x1b[{top};{bottom}r{seq}").as_bytes());
            let grid = term.grid();
            for row in 0..bottom {
                assert!(
                    !grid.is_line_wrapped(row),
                    "{name} {top};{bottom} row {row}"
                );
            }
            for line in 0..grid.scrollback_len() {
                assert!(
                    !grid.is_scrollback_wrapped(line),
                    "{name} {top};{bottom} history {line}"
                );
            }
        }
    }
}

/// History lines are replayed with the same narrow clusters as screen rows.
#[test]
fn the_screen_replay_keeps_narrow_clusters_in_history() {
    for (cols, text, width) in [
        (10, "status ok\u{26a0}\u{fe0f}", 20),
        (10, "status ok\u{26a0}\u{fe0f}xy", 9),
        (4, "abc\u{1f1fa}\u{1f1f8}\u{1f1fa}z", 12),
    ] {
        let mut live = Terminal::with_scrollback(cols, 3, 20);
        live.process(text.as_bytes());
        live.resize(width, 3);
        live.process(b"\r\n\r\n\r\n\r\n\r\n");
        let mut joiner = Terminal::with_scrollback(width, 3, 20);
        joiner.process(live.export_screen_restore_sequence().as_bytes());
        let history = |term: &Terminal| -> Vec<Vec<crate::cell::Cell>> {
            let grid = term.grid();
            (0..grid.scrollback_len())
                .map(|i| {
                    let mut line = grid.scrollback_line(i).unwrap().to_vec();
                    line.resize(width.max(line.len()), Default::default());
                    line
                })
                .collect()
        };
        assert_eq!(history(&joiner), history(&live), "{text:?}");
    }
}
