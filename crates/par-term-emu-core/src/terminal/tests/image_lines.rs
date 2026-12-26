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
