//! Images leave with their lines (R3-026, 084, 099, IMP-01).

use crate::terminal::Terminal;

/// A one-cell Kitty image at the cursor, which stays.
fn image(id: u32) -> Vec<u8> {
    format!("\x1b_Ga=T,f=32,s=1,v=1,i={id},q=2,C=1;/wAA/w==\x1b\\").into_bytes()
}

fn rows(term: &Terminal) -> Vec<usize> {
    term.all_graphics().iter().map(|g| g.position.1).collect()
}

fn text_rows(term: &Terminal, c: char) -> Vec<usize> {
    let grid = term.active_grid();
    (0..grid.rows())
        .filter(|&y| grid.row(y).unwrap().iter().any(|cell| cell.c == c))
        .collect()
}

/// `B` and an image on row 3 of a 20x6 terminal.
fn marked() -> Terminal {
    let mut term = Terminal::with_scrollback(20, 6, 50);
    term.process(b"\x1b[4;1HB");
    term.process(&image(1));
    term
}

#[test]
fn an_image_scrolled_past_the_bottom_margin_is_dropped() {
    for seq in [
        "\x1b[T".repeat(4),
        "\x1b[8T".into(),
        format!("\x1b[H{}", "\x1bM".repeat(8)),
        "\x1b[2;5r\x1b[4T".into(),
    ] {
        let mut term = marked();
        term.process(seq.as_bytes());
        assert_eq!(rows(&term), text_rows(&term, 'B'), "{seq:?}");
        assert!(term.all_graphics().is_empty(), "{seq:?}");
        assert_eq!(term.graphics_store().retained_bytes(), 4, "{seq:?}");
    }
}

#[test]
fn a_height_shrink_drops_the_images_of_the_rows_it_cuts() {
    for (xterm, alternate) in [(false, false), (true, false), (false, true)] {
        let mut term = Terminal::with_scrollback(8, 4, 50);
        term.set_xterm_resize(xterm);
        if alternate {
            term.process(b"\x1b[?1049h");
        }
        term.process(b"\x1b[4;1HQ");
        term.process(&image(1));
        term.process(b"\x1b[H");
        term.resize(8, 3);
        assert!(term.all_graphics().is_empty(), "{xterm} {alternate}");
        term.resize(8, 4);
        assert!(term.all_graphics().is_empty(), "{xterm} {alternate}");
        assert_eq!(term.scrollback_graphics_count(), 0);
    }
}

#[test]
fn an_image_leaving_a_screen_with_no_history_is_dropped() {
    for resize in [false, true] {
        let mut term = Terminal::with_scrollback(20, 4, 0);
        term.process(&image(1));
        term.process(b"\x1b[4;1H");
        if resize {
            term.resize(20, 2);
        } else {
            term.process(b"\n\n");
        }
        assert_eq!(term.scrollback_graphics_count(), 0, "resize {resize}");
        assert!(term.all_graphics().is_empty(), "resize {resize}");
    }
}

#[test]
fn inserted_and_deleted_lines_take_their_images() {
    for (seq, expected) in [
        ("\x1b[2;1H\x1b[L", vec![4]),
        ("\x1b[2;1H\x1b[M", vec![2]),
        ("\x1b[2;1H\x1b[5L", vec![]),
        ("\x1b[4;1H\x1b[M", vec![]),
        ("\x1b[H\x1b[5M", vec![]),
        ("\x1b[5;1H\x1b[M", vec![3]),
    ] {
        let mut term = marked();
        term.process(seq.as_bytes());
        assert_eq!(rows(&term), expected, "{seq:?}");
        assert_eq!(text_rows(&term, 'B'), expected, "{seq:?}");
        assert_eq!(term.scrollback_graphics_count(), 0, "{seq:?}");
    }
}

/// Scrolling and clearing recount the stored images only when a buffer
/// actually changes hands (R3-051).
#[test]
fn scrolling_and_clearing_do_not_recount_the_stored_images() {
    for placed in [false, true] {
        let mut term = Terminal::with_scrollback(20, 6, 5);
        for id in 1..=20 {
            term.process(format!("\x1b_Ga=t,q=2,i={id},f=32,s=1,v=1;/wAA/w==\x1b\\").as_bytes());
        }
        if placed {
            term.process(&image(99));
        }
        term.process(&b"\n".repeat(12));
        let settled = term.graphics_store().ledger_rebuilds();
        term.process(&b"line\r\n".repeat(50));
        term.process(b"\x1b[2J\x1b[3J\x1b[?1049h\x1b[2J\x1b[?1049l");
        assert_eq!(
            term.graphics_store().ledger_rebuilds(),
            settled,
            "placed {placed}"
        );
        let store = term.graphics_store();
        assert_eq!(store.retained_bytes(), if placed { 84 } else { 80 });
    }
}

#[test]
fn an_xterm_resize_that_widens_drops_the_images_of_the_rows_it_cuts() {
    for alternate in [false, true] {
        let mut term = Terminal::with_scrollback(8, 4, 50);
        term.set_xterm_resize(true);
        if alternate {
            term.process(b"\x1b[?1049h");
        }
        term.process(b"\x1b[4;1HQ");
        term.process(&image(1));
        term.process(b"\x1b[H");
        term.resize(10, 3);
        assert!(term.all_graphics().is_empty(), "alternate {alternate}");
    }
}

/// The history row holding `c`.
fn history_row(term: &Terminal, c: char) -> usize {
    let grid = term.grid();
    (0..grid.scrollback_len())
        .find(|&y| {
            grid.scrollback_line(y)
                .unwrap()
                .iter()
                .any(|cell| cell.c == c)
        })
        .unwrap()
}

#[test]
fn an_xterm_reflow_keeps_history_images_beside_their_lines() {
    for cols in [5, 40] {
        let mut term = Terminal::with_scrollback(20, 4, 50);
        term.set_xterm_resize(true);
        // Two rows of one line when narrow, then the marked line.
        term.process(b"abcdefghijklmnopqrstuvwxy\r\nQ");
        term.process(&image(1));
        term.process(&b"\r\n".repeat(6));
        let anchor = |term: &Terminal| term.all_scrollback_graphics()[0].scrollback_row;
        assert_eq!(anchor(&term), Some(history_row(&term, 'Q')));
        term.resize(cols, 4);
        assert_eq!(anchor(&term), Some(history_row(&term, 'Q')), "cols {cols}");
    }
}

#[test]
fn an_xterm_reflow_drops_the_images_of_trimmed_history() {
    let mut term = Terminal::with_scrollback(20, 4, 8);
    term.set_xterm_resize(true);
    term.process(b"Q");
    term.process(&image(1));
    term.process(b"\r\n");
    term.process(&b"abcdefghijklmnopqrst\r\n".repeat(7));
    assert_eq!(term.scrollback_graphics_count(), 1);
    term.resize(5, 4);
    assert_eq!(term.scrollback_graphics_count(), 0);
}

/// An image follows its line out of the history a taller screen pulls back,
/// on either screen.
#[test]
fn a_taller_xterm_resize_brings_history_images_back_with_their_lines() {
    for alternate in [false, true] {
        let mut term = Terminal::with_scrollback(8, 4, 50);
        term.set_xterm_resize(true);
        term.process(b"Q");
        term.process(&image(1));
        term.process(b"\x1b[4;1H\n\n");
        assert_eq!(term.scrollback_graphics_count(), 1);
        if alternate {
            term.process(b"\x1b[?1049h");
        }
        term.resize(8, 6);
        if alternate {
            term.process(b"\x1b[?1049l");
        }
        assert_eq!(term.scrollback_graphics_count(), 0, "{alternate}");
        assert_eq!(rows(&term), text_rows(&term, 'Q'), "{alternate}");
    }
}

/// Every image stays beside its line, on screen or in history, whichever way
/// a resize takes the line, in either resize mode.
#[test]
fn a_resize_keeps_each_image_beside_its_line() {
    const MARKS: &[u8] = b"ABCDEFGH";
    let sizes = [
        (10, 2),
        (10, 3),
        (16, 2),
        (6, 3),
        (10, 8),
        (8, 8),
        (20, 4),
        (5, 4),
        (16, 4),
    ];
    let cases = [true, false].into_iter().flat_map(|xterm| {
        [50, 3, 0]
            .into_iter()
            .flat_map(move |cap| (0..4).map(move |cursor| (xterm, cap, cursor)))
    });
    for ((xterm, cap, cursor), (cols, rows)) in cases.flat_map(|c| sizes.map(|size| (c, size))) {
        let mut term = Terminal::with_scrollback(8, 4, cap);
        term.set_xterm_resize(xterm);
        for (i, &mark) in MARKS.iter().enumerate() {
            let newline = if i == 0 { "" } else { "\r\n" };
            term.process(format!("{newline}{}xxxxx", mark as char).as_bytes());
            term.process(&image(i as u32 + 1));
            term.process(b"\r");
        }
        term.process(format!("\x1b[{};1H", cursor + 1).as_bytes());
        // And back again.
        for (cols, rows) in [(cols, rows), (8, 4)] {
            term.resize(cols, rows);
            let grid = term.grid();
            let history = grid.scrollback_len();
            let lines: Vec<String> = (0..history)
                .map(|i| grid.scrollback_line(i).unwrap())
                .chain((0..grid.rows()).map(|y| grid.row(y).unwrap()))
                .map(|line| line.iter().map(|cell| cell.c).collect())
                .collect();
            let shown = term.all_graphics().iter().map(|g| {
                assert_eq!(g.scroll_offset_rows, 0);
                (g, history + g.position.1)
            });
            let stored = term.all_scrollback_graphics().iter().map(|g| {
                let row = g.scrollback_row.unwrap();
                assert!(row < history, "row {row} is on screen");
                (g, row)
            });
            let images: Vec<_> = shown.chain(stored).collect();
            for (i, &mark) in MARKS.iter().enumerate() {
                let alive = lines.iter().any(|line| line.starts_with(mark as char));
                let count = images
                    .iter()
                    .filter(|(g, _)| g.kitty_image_id == Some(i as u32 + 1))
                    .count();
                assert_eq!(
                    count,
                    usize::from(alive),
                    "xterm {xterm} cap {cap} {cols}x{rows} cursor {cursor}: images of {}",
                    mark as char
                );
            }
            for (g, row) in images {
                let mark = MARKS[g.kitty_image_id.unwrap() as usize - 1] as char;
                assert!(
                    lines[row].starts_with(mark),
                    "xterm {xterm} cap {cap} {cols}x{rows} cursor {cursor}: {mark} beside {:?}",
                    lines[row]
                );
            }
        }
    }
}

/// A three-row image whose lines partly come back shows its lower rows, and
/// its relative child stays with it.
#[test]
fn a_tall_image_and_its_child_return_from_history() {
    let mut term = Terminal::with_scrollback(8, 4, 50);
    term.set_xterm_resize(true);
    term.process(b"\x1b_Ga=T,f=32,s=1,v=1,i=1,p=1,r=3,c=1,q=2,C=1;/wAA/w==\x1b\\");
    term.process(b"\x1b_Ga=p,i=1,p=2,P=1,Q=1,H=2,r=3,c=1,q=2\x1b\\");
    term.process(b"\x1b[4;1H\n\n\n\n");
    assert_eq!(term.scrollback_graphics_count(), 2);
    term.resize(8, 6);
    assert_eq!(term.scrollback_graphics_count(), 0);
    let shown: Vec<_> = term
        .all_graphics()
        .iter()
        .map(|g| (g.position, g.scroll_offset_rows))
        .collect();
    assert_eq!(shown, [((0, 0), 2), ((2, 0), 2)]);
}

/// A placement made again under the same ids while the old one sat in history
/// wins when the old one's line comes back.
#[test]
fn a_returning_image_does_not_shadow_a_newer_placement_of_its_ids() {
    let mut term = Terminal::with_scrollback(8, 4, 50);
    term.set_xterm_resize(true);
    let place = b"\x1b_Ga=T,f=32,s=1,v=1,i=1,p=1,q=2,C=1;/wAA/w==\x1b\\";
    term.process(place);
    term.process(b"\x1b[4;1H\n\n");
    term.process(b"\x1b_Ga=p,i=1,p=1,q=2,C=1\x1b\\");
    term.resize(8, 6);
    assert_eq!(term.scrollback_graphics_count(), 0);
    let shown: Vec<_> = term.all_graphics().iter().map(|g| g.position).collect();
    assert_eq!(shown, [(0, 5)]);
}

/// `(row, scrolled-off rows)` of each image on screen.
fn spots(term: &Terminal) -> Vec<(usize, usize)> {
    term.all_graphics()
        .iter()
        .map(|g| (g.position.1, g.scroll_offset_rows))
        .collect()
}

/// Default resize: an image on the second row of a wrapped line stays with
/// that text when the rows join.
#[test]
fn a_default_resize_moves_an_image_on_a_continuation_row() {
    let mut term = Terminal::with_scrollback(8, 4, 50);
    term.process(b"abcdefghij");
    term.process(&image(1));
    term.process(b"\r\nQ");
    term.process(&image(2));
    term.resize(16, 5);
    assert_eq!(spots(&term), [(0, 0), (1, 0)]);
}

/// Default resize: a partly scrolled image keeps its hidden rows and gains
/// those its line loses to the reflow.
#[test]
fn a_default_resize_moves_a_partly_scrolled_image() {
    let mut term = Terminal::with_scrollback(8, 4, 50);
    term.process(b"\x1b_Ga=T,f=32,s=1,v=1,i=1,r=3,c=1,q=2,C=1;/wAA/w==\x1b\\");
    term.process(b"\r\nabcdefgh\r\nabcdefgh\x1b[4;1H\n");
    assert_eq!(spots(&term), [(0, 1)]);
    // Each full row splits in two, pushing the image's line off.
    term.resize(4, 3);
    assert_eq!(spots(&term), [(0, 2)]);
    term.resize(3, 2);
    assert!(term.all_graphics().is_empty());
    assert_eq!(term.scrollback_graphics_count(), 1);
}

/// An image cut at a scroll region's top margin keeps its cut.
#[test]
fn a_default_resize_keeps_the_cut_of_a_scroll_region() {
    let mut term = Terminal::with_scrollback(8, 6, 50);
    term.process(b"\x1b[2;5r\x1b[2;1H");
    term.process(b"\x1b_Ga=T,f=32,s=1,v=1,i=1,r=3,c=1,q=2,C=1;/wAA/w==\x1b\\");
    term.process(b"\x1b[5;1H\n");
    assert_eq!(spots(&term), [(1, 1)]);
    term.resize(10, 6);
    assert_eq!(spots(&term), [(1, 1)]);
}

/// The primary screen reflows while the alternate screen is shown; the
/// alternate screen's images keep their rows and leave with a cut row.
#[test]
fn a_default_resize_moves_each_screens_images_with_its_own_lines() {
    let mut term = Terminal::with_scrollback(8, 4, 50);
    term.process(b"abcdefghij\r\nQ");
    term.process(&image(1));
    term.process(b"\x1b[?1049h\x1b[4;1H");
    term.process(&image(2));
    term.process(b"\x1b[2;1HA");
    term.process(&image(3));
    term.resize(16, 3);
    let mut shown = spots(&term);
    shown.sort_unstable();
    assert_eq!(shown, [(1, 0)], "alternate");
    term.process(b"\x1b[?1049l");
    assert_eq!(rows(&term), text_rows(&term, 'Q'));
}
