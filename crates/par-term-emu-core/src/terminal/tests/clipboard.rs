// Clipboard (OSC 52) tests
use crate::terminal::*;

#[test]
fn test_osc52_clipboard_write() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b]52;c;SGVsbG8sIFdvcmxkIQ==\x1b\\");
    assert_eq!(term.clipboard(), Some("Hello, World!"));
}

#[test]
fn test_oversized_clipboard_is_cut_at_a_character() {
    const CAP: usize = 10 * 1024 * 1024;
    for pad in 0..3 {
        let text = "x".repeat(pad) + &"\u{65e5}".repeat(CAP / 3 + 100);
        let mut term = Terminal::new(20, 2);
        term.set_clipboard_with_slot(text.clone(), ClipboardSlot::Clipboard);
        let kept = term
            .get_clipboard_from_slot(ClipboardSlot::Clipboard)
            .unwrap();
        assert!(kept.len() <= CAP && kept.len() > CAP - 3, "{}", kept.len());
        assert!(text.starts_with(&kept));
    }
}
