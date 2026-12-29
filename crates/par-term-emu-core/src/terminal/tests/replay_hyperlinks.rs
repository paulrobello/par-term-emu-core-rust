//! The screen restore sequence (a par-mux replay seed) carries OSC 8
//! hyperlinks: a terminal replaying it holds the same URI on the same
//! cells, on screen and in the scrollback, so a client attaching to a pane
//! shows its labeled links clickable. A pane without links seeds the same
//! bytes as before.

use crate::terminal::Terminal;

const LINK: &str = "https://example.com/docs";

/// The URI `term` holds at `(col, row)` of its active screen.
fn screen_link(term: &Terminal, col: usize, row: usize) -> Option<String> {
    let id = term.active_grid().get(col, row)?.flags().hyperlink_id?;
    term.get_hyperlink_url(id.get())
}

/// The URI `term` holds at `(col, line)` of its scrollback, oldest first.
fn scrollback_link(term: &Terminal, col: usize, line: usize) -> Option<String> {
    let id = term
        .active_grid()
        .scrollback_line(line)?
        .get(col)?
        .flags()
        .hyperlink_id?;
    term.get_hyperlink_url(id.get())
}

fn labeled(text: &str) -> Vec<u8> {
    format!("go \x1b]8;;{LINK}\x1b\\{text}\x1b]8;;\x1b\\ now").into_bytes()
}

#[test]
fn a_labeled_link_on_screen_survives_the_restore_sequence() {
    let mut source = Terminal::new(40, 5);
    source.process(&labeled("the docs"));
    let mut replayed = Terminal::new(40, 5);
    replayed.process(source.export_screen_restore_sequence().as_bytes());
    assert_eq!(screen_link(&replayed, 2, 0), None, "text before the label");
    for col in 3..11 {
        assert_eq!(
            screen_link(&replayed, col, 0).as_deref(),
            Some(LINK),
            "col {col}"
        );
    }
    assert_eq!(screen_link(&replayed, 11, 0), None, "text after the label");
}

#[test]
fn a_link_in_the_scrollback_survives_the_restore_sequence() {
    let mut source = Terminal::new(40, 3);
    source.process(&labeled("the docs"));
    source.process(b"\r\none\r\ntwo\r\nthree\r\nfour");
    assert!(source.active_grid().scrollback_len() > 0);
    let mut replayed = Terminal::new(40, 3);
    replayed.process(source.export_screen_restore_sequence().as_bytes());
    assert_eq!(scrollback_link(&replayed, 5, 0).as_deref(), Some(LINK));
    assert_eq!(scrollback_link(&replayed, 0, 0), None);
}

#[test]
fn two_links_replay_to_their_own_uris() {
    let mut source = Terminal::new(40, 5);
    source.process(
        b"\x1b]8;;https://one.example\x1b\\AA\x1b]8;;\x1b\\ \x1b]8;;https://two.example\x1b\\BB\x1b]8;;\x1b\\",
    );
    let mut replayed = Terminal::new(40, 5);
    replayed.process(source.export_screen_restore_sequence().as_bytes());
    assert_eq!(
        screen_link(&replayed, 0, 0).as_deref(),
        Some("https://one.example")
    );
    assert_eq!(
        screen_link(&replayed, 3, 0).as_deref(),
        Some("https://two.example")
    );
}

#[test]
fn a_link_free_pane_seeds_without_any_osc_8() {
    let mut source = Terminal::new(40, 5);
    source.process(b"plain \x1b[1mbold\x1b[0m text");
    assert!(!source.export_screen_restore_sequence().contains("\x1b]8;"));
}

#[test]
fn a_link_whose_uri_cannot_be_emitted_seeds_as_plain_text() {
    let mut source = Terminal::new(40, 5);
    source.process(b"\x1b]8;;https://x.example/\xc2\x9cy\x1b\\label\x1b]8;;\x1b\\");
    let seed = source.export_screen_restore_sequence();
    assert!(!seed.contains("\x1b]8;"), "{seed:?}");
    assert!(seed.contains("label"));
}

#[test]
fn a_link_still_open_covers_the_output_after_the_join() {
    for enter in ["", "\x1b[?1049h"] {
        let mut source = Terminal::new(40, 5);
        source.process(format!("{enter}\x1b]8;;{LINK}\x1b\\lin").as_bytes());
        let mut joiner = Terminal::new(40, 5);
        joiner.process(source.export_screen_restore_sequence().as_bytes());
        for term in [&mut source, &mut joiner] {
            term.process(b"kk\x1b]8;;\x1b\\.");
        }
        for col in 0..6 {
            assert_eq!(
                screen_link(&joiner, col, 0),
                screen_link(&source, col, 0),
                "{enter:?} column {col}"
            );
        }
        assert_eq!(screen_link(&joiner, 4, 0).as_deref(), Some(LINK));
    }
}
