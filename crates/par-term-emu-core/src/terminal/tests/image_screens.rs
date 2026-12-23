//! Images follow the text of the screen they were placed on (CORE-10, 11, 20).

use crate::terminal::Terminal;

/// A one-cell red Kitty image at the cursor.
fn image(id: u32) -> Vec<u8> {
    format!("\x1b_Ga=T,f=32,s=1,v=1,i={id},q=2;/wAA/w==\x1b\\").into_bytes()
}

/// `(kitty id, row, scroll offset)` of each image a query returns.
fn shown(term: &Terminal) -> Vec<(u32, usize, usize)> {
    term.all_graphics()
        .iter()
        .map(|g| {
            let id = g.kitty_image_id.unwrap();
            (id, g.position.1, g.scroll_offset_rows)
        })
        .collect()
}

fn with_primary_image() -> Terminal {
    let mut term = Terminal::with_scrollback(20, 6, 50);
    term.process(b"\x1b[3;1H");
    term.process(&image(1));
    term
}

#[test]
fn the_alternate_screen_leaves_the_primary_images_alone() {
    for output in [
        "\n".repeat(17),
        "\x1b[6;1H\x1b[5S".into(),
        "\x1b[H\x1b[5T".into(),
        "\x1b[2J".into(),
        "\x1b[?2J".into(),
        "\x1b[3J".into(),
    ] {
        for (enter, leave) in [("\x1b[?1049h", "\x1b[?1049l"), ("\x1b[?47h", "\x1b[?47l")] {
            let mut term = with_primary_image();
            let before = shown(&term);
            term.process(enter.as_bytes());
            term.process(output.as_bytes());
            assert_eq!(shown(&term), [], "{output:?} on the alternate screen");
            assert_eq!(term.graphics_count(), 0);
            assert!(term.graphics_at_row(2).is_empty());
            term.process(leave.as_bytes());
            assert_eq!(shown(&term), before, "{output:?}");
            assert_eq!(term.scrollback_graphics_count(), 0, "{output:?}");
        }
    }
}

#[test]
fn an_alternate_screen_image_is_not_listed_on_the_primary() {
    let mut term = with_primary_image();
    term.process(b"\x1b[?47h\x1b[2;1H");
    term.process(&image(2));
    assert_eq!(shown(&term), [(2, 1, 0)]);
    term.process(b"\x1b[?47l");
    assert_eq!(shown(&term), [(1, 2, 0)]);
    // Mode 47 keeps the alternate screen, images included; 1049 blanks it.
    term.process(b"\x1b[?47h");
    assert_eq!(shown(&term), [(2, 1, 0)]);
    term.process(b"\x1b[?47l\x1b[?1049h");
    assert_eq!(shown(&term), []);
    term.process(b"\x1b[?1049l");
    assert_eq!(shown(&term), [(1, 2, 0)]);
}

/// The restore sequence clears the alternate screen of its target.
#[test]
fn a_restore_keeps_the_images_its_target_already_has() {
    let mut source = Terminal::with_scrollback(20, 6, 50);
    source.process(b"$ vim\r\n\x1b[?1049hVIM");
    let mut target = with_primary_image();
    let before = shown(&target);
    target.process(source.export_screen_restore_sequence().as_bytes());
    target.process(b"\x1b[?1049l");
    assert_eq!(shown(&target), before);
}

#[test]
fn a_snapshot_restore_on_the_alternate_screen_shows_no_primary_image() {
    let mut source = Terminal::with_scrollback(20, 6, 50);
    source.process(b"\x1b[?1049h");
    let mut target = with_primary_image();
    target.restore_from_snapshot(source.capture_snapshot());
    assert_eq!(shown(&target), []);
    target.process(b"\x1b[?1049l");
    assert_eq!(shown(&target), [(1, 2, 0)]);
}
