//! `export_html` carries the styling and escapes what the program wrote.

use crate::terminal::Terminal;

#[test]
fn styles_become_spans_and_the_flag_adds_a_document() {
    let mut term = Terminal::new(20, 3);
    term.process(
        b"\x1b[31mred\x1b[0m \x1b[1;3;4;9mbold\x1b[0m\r\n<a&b> \x1b[38;2;1;2;3;48;5;21mX\x1b[0m",
    );
    let body = term.export_html(false);
    assert!(
        body.contains("<span style=\"color: #b43c2a\">red</span>"),
        "{body}"
    );
    assert!(body.contains("font-weight: bold"), "{body}");
    assert!(body.contains("font-style: italic"), "{body}");
    assert!(
        body.contains("text-decoration: underline line-through"),
        "{body}"
    );
    assert!(
        body.contains("color: #010203; background-color: #0000ff"),
        "{body}"
    );
    assert!(body.contains("&lt;a&amp;b&gt;"), "{body}");
    assert!(!body.contains("<html"), "{body}");

    let document = term.export_html(true);
    assert!(document.starts_with("<!DOCTYPE html>"), "{document}");
    assert!(document.contains("<style>"), "{document}");
    assert!(document.contains(&body), "{document}");
}

#[test]
fn reverse_video_swaps_the_default_colours() {
    let mut term = Terminal::new(10, 1);
    // Entry 0 equals the fixed black table, so set it to tell them apart.
    term.process(b"\x1b]4;0;rgb:01/02/03\x07");
    term.process(b"\x1b[7mR\x1b[0m\x1b[44m  ");
    let body = term.export_html(false);
    assert!(
        body.contains("color: #010203; background-color: #e5e5e5\">R</span>"),
        "{body}"
    );
    // Trailing blanks with a background stay.
    assert!(body.contains("\">  </span>"), "{body}");
}

#[test]
fn only_web_and_mail_links_become_anchors() {
    let mut term = Terminal::new(40, 6);
    for (url, text) in [
        ("HTTPS://example.com/?a=\"<x>", "web"),
        ("mailto:a@example.com", "mail"),
        ("javascript:alert(1)", "script"),
        ("file:///etc/passwd", "file"),
    ] {
        term.process(format!("\x1b]8;;{url}\x1b\\{text}\x1b]8;;\x1b\\\r\n").as_bytes());
    }
    let body = term.export_html(false);
    assert!(
        body.contains("<a href=\"HTTPS://example.com/?a=&quot;&lt;x&gt;\">web</a>"),
        "{body}"
    );
    assert!(
        body.contains("<a href=\"mailto:a@example.com\">mail</a>"),
        "{body}"
    );
    assert!(!body.contains("javascript:"), "{body}");
    assert!(!body.contains("file:"), "{body}");
    assert!(body.contains("script") && body.contains("file"), "{body}");
}

#[test]
fn bold_default_text_takes_the_brightened_colour() {
    let mut term = Terminal::new(10, 1);
    term.process(b"\x1b[1mB");
    let shown = term.resolve_cell_colors(&term.active_grid().row(0).unwrap()[0]);
    let (r, g, b) = shown.fg;
    let body = term.export_html(false);
    assert!(
        body.contains(&format!("color: #{r:02x}{g:02x}{b:02x}; font-weight: bold")),
        "{body}"
    );
}
