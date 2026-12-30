// URL and semantic item detection tests
use crate::terminal::*;

#[test]
fn test_detect_urls() {
    let mut term = Terminal::new(80, 24);
    term.process(b"Visit https://example.com for more");

    let items = term.detect_urls();
    let has_url = items
        .iter()
        .any(|item| matches!(item, DetectedItem::Url(url, _, _) if url.contains("example.com")));
    assert!(has_url);
}

/// The paths, URLs, addresses and hashes found on a screen showing `line`.
fn detected(line: &str) -> Vec<String> {
    let mut term = Terminal::new(100, 4);
    term.process(line.as_bytes());
    term.detect_semantic_items()
        .into_iter()
        .map(|item| match item {
            DetectedItem::Url(s, ..) => format!("url {s}"),
            DetectedItem::FilePath(s, _, _, Some(n)) => format!("path {s} line {n}"),
            DetectedItem::FilePath(s, ..) => format!("path {s}"),
            DetectedItem::GitHash(s, ..) => format!("hash {s}"),
            DetectedItem::IpAddress(s, ..) => format!("ip {s}"),
            DetectedItem::Email(s, ..) => format!("email {s}"),
        })
        .collect()
}

#[test]
fn a_url_holding_another_one_is_one_url() {
    for url in [
        "https://web.archive.org/web/2020/http://example.com/page",
        "http://login.example/?next=https://b.example/x",
        "https://a.example/?u=ftp://b.example/x",
    ] {
        let mut term = Terminal::new(100, 4);
        term.process(format!("see {url} end").as_bytes());
        assert_eq!(detected(&format!("see {url} end")), [format!("url {url}")]);
        let inner = 4 + url.rfind("://").unwrap();
        assert_eq!(term.get_url_at(inner, 0).as_deref(), Some(url));
    }
    for between in [" ", ", ", ") ("] {
        assert_eq!(
            detected(&format!("http://a.example{between}FTP://b.example")),
            ["url http://a.example", "url FTP://b.example"]
        );
    }
    for no_url in ["sftp://host/file", "tftp://host", "xftps://host"] {
        assert_eq!(detected(no_url), Vec::<String>::new());
    }
    // Text without a space before http and https stays a link.
    for line in ["請看https://a.example/x", r"log\nhttps://a.example/x"] {
        assert_eq!(detected(line), ["url https://a.example/x"]);
    }
}

#[test]
fn a_path_between_urls_is_told_from_one_inside_a_url() {
    assert_eq!(
        detected("http://a.example/x /etc/hosts http://b.example/?f=(/y) /z"),
        [
            "url http://a.example/x",
            "url http://b.example/?f=(/y)",
            "path /etc/hosts",
            "path /z",
        ]
    );
}

#[test]
fn a_path_ends_where_the_file_name_does() {
    for line in [
        "[/etc/hosts]",
        "{/etc/hosts}",
        "cat /etc/hosts; ls",
        "Edit /etc/hosts.",
        "Edit /etc/hosts!",
        "Is it /etc/hosts?",
        "((/etc/hosts))",
    ] {
        assert_eq!(detected(line), ["path /etc/hosts"], "{line}");
    }
    for path in [
        "/app/[id]/page.tsx",
        "/app/[id]",
        "/app/(group)/x",
        "/app/{a}/x",
        "..",
        "../..",
        "/a/..",
    ] {
        let start = if path == ".." { "../" } else { path };
        assert_eq!(detected(&format!("cd {start}")), [format!("path {start}")]);
    }
    assert_eq!(detected("cd ../.."), ["path ../.."]);
    assert_eq!(detected("(/a/b.rs:12)."), ["path /a/b.rs line 12"]);
}

#[test]
fn an_address_is_found_at_the_end_of_a_sentence() {
    assert_eq!(detected("ping 1.2.3.4."), ["ip 1.2.3.4"]);
    assert_eq!(detected("...1.2.3.4..."), ["ip 1.2.3.4"]);
    assert_eq!(detected("v1.2.3.4.5"), Vec::<String>::new());
    for line in ["a@", "@b", "a@.", "<@b>", "x @ y"] {
        assert_eq!(detected(line), Vec::<String>::new(), "{line}");
    }
    assert_eq!(detected("<me@host.example>,"), ["email me@host.example"]);
    assert_eq!(detected("npm i @scope/pkg by a@b.org"), ["email a@b.org"]);
}
