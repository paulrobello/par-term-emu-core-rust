//! State a `TerminalSnapshot` carries into another terminal (CORE-17..19).

use crate::terminal::Terminal;

/// The URI `term` holds at `(col, row)` of its active screen.
fn link_at(term: &Terminal, col: usize, row: usize) -> Option<String> {
    let id = term.active_grid().get(col, row)?.flags().hyperlink_id?;
    term.get_hyperlink_url(id.get())
}

const BANK: &[u8] = b"\x1b]8;;https://bank.example\x1b\\Bank\x1b]8;;\x1b\\\r\n";
const OTHER: &[u8] = b"\x1b]8;;https://evil.example\x1b\\other\x1b]8;;\x1b\\";

#[test]
fn a_restored_link_keeps_its_url_when_a_new_link_is_printed() {
    let mut old = Terminal::new(20, 4);
    old.process(BANK);
    let mut new = Terminal::new(20, 4);
    new.restore_for_new_process(old.capture_snapshot());
    new.process(OTHER);
    assert_eq!(link_at(&new, 0, 0).as_deref(), Some("https://bank.example"));
    assert_eq!(link_at(&new, 0, 1).as_deref(), Some("https://evil.example"));
}

/// A file without a link table, as older versions wrote it, leaves its link
/// ids naming nothing, not whatever the target gave the same number.
#[test]
fn a_link_the_snapshot_does_not_name_is_cleared() {
    let mut old = Terminal::new(20, 4);
    old.process(BANK);
    let mut snapshot = old.capture_snapshot();
    snapshot.hyperlinks.clear();
    let mut new = Terminal::new(20, 4);
    new.process(OTHER);
    new.restore_from_snapshot(snapshot);
    new.process(b"\r\x1b[3;1H");
    new.process(OTHER);
    assert_eq!(link_at(&new, 0, 0), None);
}

/// A link left open at capture is still open in the replay.
#[test]
fn an_open_link_stays_open() {
    let mut old = Terminal::new(20, 4);
    old.process(b"\x1b]8;;https://bank.example\x1b\\Ba");
    let mut new = Terminal::new(20, 4);
    new.restore_from_snapshot(old.capture_snapshot());
    new.process(b"nk");
    assert_eq!(link_at(&new, 3, 0).as_deref(), Some("https://bank.example"));
}

#[cfg(feature = "serde")]
#[test]
fn the_link_table_is_optional_in_a_snapshot_file() {
    let mut old = Terminal::new(20, 4);
    old.process(BANK);
    let mut file = serde_json::to_value(old.capture_snapshot()).unwrap();
    file.as_object_mut().unwrap().remove("hyperlinks").unwrap();
    let mut new = Terminal::new(20, 4);
    new.process(OTHER);
    new.restore_from_snapshot(serde_json::from_value(file).unwrap());
    assert_eq!(new.content().lines().next(), old.content().lines().next());
    assert_eq!(link_at(&new, 0, 0), None);
}
