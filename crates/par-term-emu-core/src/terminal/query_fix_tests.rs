//! Regression tests for the adversarial round 2 query and utility findings.

use crate::terminal::{DetectedItem, RegexSearchOptions, SelectionMode, Terminal};

fn term(cols: usize, rows: usize, input: &str) -> Terminal {
    let mut t = Terminal::new(cols, rows);
    t.process(input.as_bytes());
    t
}

fn urls(t: &Terminal) -> Vec<(String, usize)> {
    t.detect_urls()
        .into_iter()
        .filter_map(|i| match i {
            DetectedItem::Url(u, c, _) => Some((u, c)),
            _ => None,
        })
        .collect()
}

/// RC-065: no row content or column makes a text helper panic.
#[test]
fn rc065_text_helpers_accept_any_row() {
    let rows = [
        "été \"x\"",
        "漢字 \"x\"",
        "Name\u{a0}x@y.z",
        "İİ… http://漢.jp",
        "\u{212a} HTTP://é.io /tmp/é:12",
        "e\u{301} (漢) 1.2.3.4 é/é",
    ];
    for row in rows {
        let mut t = term(40, 2, row);
        for col in 0..40 {
            t.select_semantic_region(col, 0, Some("\"'()[]"));
            t.get_url_at(col, 0);
        }
        t.detect_semantic_items();
    }
    let mut t = term(60, 3, "été \"x\"");
    assert_eq!(
        t.select_semantic_region(5, 0, Some("\"")).as_deref(),
        Some("x")
    );
    let t = term(60, 2, "İstanbul… http://漢.jp");
    assert_eq!(urls(&t), [("http://漢.jp".to_string(), 10)]);
    assert_eq!(t.get_url_at(10, 0).as_deref(), Some("http://漢.jp"));
}

/// RC-067: every search and detect function reports screen columns.
#[test]
fn rc067_columns_are_screen_columns() {
    for (line, col) in [("漢字 bar", 5), ("e\u{301}e\u{301} bar", 3), ("İİ bar", 3)] {
        let mut t = term(40, 2, line);
        let re = t
            .regex_search("bar", RegexSearchOptions::default())
            .unwrap();
        assert_eq!((re[0].col, re[0].end_col), (col, col + 3), "regex {line}");
        for case in [true, false] {
            let m = &t.find_text("bar", case)[0];
            assert_eq!((m.col, m.text.as_str()), (col, "bar"), "find {line}");
        }
        t.process(b"\r\n\r\n");
        let m = &t.search_scrollback("BAR", false, None)[0];
        assert_eq!((m.col, m.text.as_str()), (col, "bar"), "scrollback {line}");
    }
    assert_eq!(urls(&term(40, 2, "漢 http://x.y"))[0].1, 3);
    assert_eq!(urls(&term(40, 2, "é http://x.y"))[0].1, 2);
    let t = term(40, 2, "漢 a@b.c");
    assert!(t
        .detect_semantic_items()
        .contains(&DetectedItem::Email("a@b.c".into(), 3, 0)));
}

/// RC-068: wide characters are copied and found without spacer spaces.
#[test]
fn rc068_wide_characters_have_no_spacer_spaces() {
    let mut t = term(20, 3, "漢字テスト ok");
    t.select_line(0);
    let line = t.get_selected_text().unwrap();
    assert_eq!(line.trim_end(), "漢字テスト ok");
    assert_eq!(t.get_paragraph_at(0).trim_end(), "漢字テスト ok");
    assert_eq!(t.get_line_context(0, 0, 0)[0].trim_end(), "漢字テスト ok");
    assert_eq!(t.find_text("漢字", true).len(), 1);
    t.set_selection((0, 0), (4, 0), SelectionMode::Block);
    assert_eq!(t.get_selected_text().as_deref(), Some("漢字"));
    t.process(b"\r\n\r\n\r\n");
    assert_eq!(t.search_scrollback("漢字", true, None).len(), 1);
}

/// RC-069: a character selection runs in reading order.
#[test]
fn rc069_character_selection_over_rows() {
    let mut t = term(12, 2, "0123456789AB\r\nabcdefghijkl");
    for (start, end) in [((8, 0), (3, 1)), ((3, 1), (8, 0))] {
        t.set_selection(start, end, SelectionMode::Character);
        assert_eq!(t.get_selected_text().as_deref(), Some("89AB\nabc"));
    }
}

/// RC-070: row -1 is the line directly above the screen.
#[test]
fn rc070_scrollback_rows_count_from_the_screen() {
    let mut t = Terminal::with_scrollback(20, 2, 100);
    for n in 0..6 {
        t.process(format!("n{n} hit\r\n").as_bytes());
    }
    assert_eq!(t.search_scrollback("n4", true, None)[0].row, -1);
    assert_eq!(t.search_scrollback("n0", true, None)[0].row, -5);
    assert_eq!(t.search_scrollback("n4", true, Some(1)).len(), 1);
    assert!(t.search_scrollback("n0", true, Some(1)).is_empty());
}

/// RC-081: `reverse` with a limit returns the last matches.
#[test]
fn rc081_reverse_limit_keeps_the_newest() {
    let mut t = term(20, 3, "a1 a2\r\na3");
    let options = RegexSearchOptions {
        reverse: true,
        max_matches: 2,
        ..Default::default()
    };
    let found: Vec<String> = t
        .regex_search(r"a\d", options)
        .unwrap()
        .into_iter()
        .map(|m| m.text)
        .collect();
    assert_eq!(found, ["a3", "a2"]);
}

/// RC-066: `include_scrollback` searches the scrollback.
#[test]
fn rc066_regex_search_reads_the_scrollback() {
    let mut t = Terminal::with_scrollback(20, 2, 100);
    for n in 0..6 {
        t.process(format!("n{n}\r\n").as_bytes());
    }
    let found = t
        .regex_search(r"n\d", RegexSearchOptions::default())
        .unwrap();
    let rows: Vec<isize> = found.iter().map(|m| m.row as isize).collect();
    assert_eq!(rows, [-5, -4, -3, -2, -1, 0]);
    assert_eq!(found[4].text, "n4");
    assert!(t.next_regex_match(0, 0).is_none());
    assert_eq!(t.prev_regex_match(0, 0).unwrap().text, "n4");
    let options = RegexSearchOptions {
        include_scrollback: false,
        ..Default::default()
    };
    assert!(t.regex_search("n0", options).unwrap().is_empty());
}

/// RC-088: a six-byte non-ASCII or signed string is not a hex colour.
#[test]
fn rc088_from_hex_rejects_non_hex() {
    for bad in ["漢漢", "#漢漢", "+f+f+f", "aé000"] {
        assert!(crate::color::Color::from_hex(bad).is_none(), "{bad}");
    }
}

/// RC-080: the nearest palette entry; fixed entries map to themselves.
#[test]
fn rc080_ansi_256_is_nearest() {
    use crate::color::Color;
    let levels = [0u8, 95, 135, 175, 215, 255];
    for index in 16..=255u8 {
        let (r, g, b) = if index < 232 {
            let i = usize::from(index - 16);
            (levels[i / 36], levels[i / 6 % 6], levels[i % 6])
        } else {
            let v = 8 + 10 * (index - 232);
            (v, v, v)
        };
        assert_eq!(Color::Rgb(r, g, b).to_ansi_256(), index);
    }
    assert_eq!(Color::Rgb(35, 30, 26).to_ansi_256(), 234);
}

/// RC-153: the WCAG 2 contrast formula.
#[test]
fn rc153_wcag_contrast() {
    use crate::color::Color;
    let (a, b) = (Color::Rgb(234, 118, 142), Color::Rgb(31, 57, 57));
    assert!((a.contrast_ratio(&b) - 4.394).abs() < 0.005);
    assert!(!a.meets_wcag_aa(&b));
}

/// RC-075: Alt prefixes ESC on the control-character keys.
#[test]
fn rc075_alt_prefixes_control_keys() {
    let t = Terminal::new(80, 24);
    for (name, bytes) in [
        ("alt+backspace", &b"\x1b\x7f"[..]),
        ("alt+enter", b"\x1b\r"),
        ("alt+tab", b"\x1b\t"),
        ("alt+escape", b"\x1b\x1b"),
        ("backspace", b"\x7f"),
    ] {
        assert_eq!(
            crate::macros::KeyParser::encode_key(name, &t),
            bytes,
            "{name}"
        );
    }
}

/// RC-130: an invalid code point encodes to nothing.
#[test]
fn rc130_invalid_code_point_is_empty() {
    use crate::keyboard::{encode_key_default, TermKey, TermKeyEvent};
    for codepoint in [0xD800, 0x11_0000, u32::MAX] {
        let mut ev = TermKeyEvent::functional(TermKey::Char, 0);
        ev.codepoint = codepoint;
        assert!(encode_key_default(&ev).is_empty(), "{codepoint:#x}");
    }
}

/// RC-073: command output stops before the next prompt.
#[test]
fn rc073_command_output_excludes_the_next_prompt() {
    let mut t = Terminal::new(40, 12);
    for (cmd, output) in [("echo hi", "hi\r\n"), ("false", ""), ("ls", "a\r\n")] {
        t.process(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        t.start_command_execution(cmd.to_string());
        t.process(format!("{cmd}\r\n\x1b]133;C\x07{output}\x1b]133;D;0\x07").as_bytes());
        t.end_command_execution(Some(0));
    }
    t.process(b"$ next");
    let outputs: Vec<String> = t
        .get_command_outputs()
        .into_iter()
        .map(|c| c.output)
        .collect();
    assert_eq!(outputs, ["a", "", "hi"]);
}

/// RC-071: the snapshot carries zones, commands and cwd history by scope.
#[test]
fn rc071_snapshot_is_filled_by_scope() {
    use crate::terminal::semantic_snapshot::SnapshotScope;
    let mut t = Terminal::new(40, 12);
    t.set_accept_osc7(true);
    t.process(b"\x1b]7;file://host/tmp\x07");
    for cmd in ["one", "two"] {
        t.process(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        t.start_command_execution(cmd.to_string());
        t.process(format!("{cmd}\r\n\x1b]133;C\x07out-{cmd}\r\n\x1b]133;D;0\x07").as_bytes());
        t.end_command_execution(Some(0));
    }
    let full = t.get_semantic_snapshot(SnapshotScope::Full);
    assert_eq!(full.commands.len(), 2);
    assert_eq!(full.commands[0].output.as_deref(), Some("out-one"));
    assert_eq!(full.zones.len(), t.get_zones().len());
    assert!(!full.cwd_history.is_empty());
    assert_eq!(full.hostname.as_deref(), Some("host"));
    let recent = t.get_semantic_snapshot(SnapshotScope::Recent(1));
    assert_eq!(recent.commands.len(), 1);
    assert_eq!(recent.commands[0].command, "two");
    assert!(!recent.zones.is_empty() && recent.zones.len() < full.zones.len());
    let json = t.get_semantic_snapshot_json(SnapshotScope::Visible);
    assert!(json.contains("\"commands\":[]"));
}

/// RC-099 and RC-100: split characters survive export; resize and marker
/// events have the asciicast forms.
#[test]
fn rc099_rc100_asciicast_events() {
    let mut t = Terminal::new(80, 24);
    t.start_recording(None);
    let bytes = "漢".as_bytes();
    t.record_output(&bytes[..1]);
    t.record_input(b"k");
    t.record_output(&bytes[1..2]);
    t.record_output(&bytes[2..]);
    t.record_output(b"\xffz");
    t.record_marker("mark".to_string());
    t.record_resize(100, 30);
    t.record_output(&bytes[..2]);
    let session = t.stop_recording().unwrap();
    for cast in [
        t.export_asciicast(&session),
        t.export_asciicast_v3(&session),
    ] {
        let events: Vec<(String, String)> = cast
            .lines()
            .skip(1)
            .map(|line| {
                let (_, code, data): (f64, String, String) = serde_json::from_str(line).unwrap();
                (code, data)
            })
            .collect();
        let expected = [
            ("i", "k"),
            ("o", "漢"),
            ("o", "\u{fffd}z"),
            ("m", "mark"),
            ("r", "100x30"),
            ("o", "\u{fffd}"),
        ];
        let expected: Vec<(String, String)> = expected
            .iter()
            .map(|(c, d)| (c.to_string(), d.to_string()))
            .collect();
        assert_eq!(events, expected);
    }
}

/// RC-079: the report comes from sequences run on a private terminal.
#[test]
fn rc079_compliance_runs_checks() {
    use crate::terminal::compliance::ComplianceLevel;
    let mut t = term(20, 2, "keep");
    let vt100 = t.test_compliance(ComplianceLevel::VT100);
    let xterm = t.test_compliance(ComplianceLevel::XTerm);
    assert!(vt100.tests.len() >= 3 && xterm.tests.len() > vt100.tests.len());
    for test in &xterm.tests {
        assert!(
            test.passed,
            "{}: {} != {}",
            test.name, test.actual, test.expected
        );
    }
    assert!(t.content().starts_with("keep"));
}

/// RC-154: no benchmark changes the caller's screen.
#[test]
fn rc154_benchmarks_leave_the_screen() {
    use crate::terminal::benchmarks::TerminalBenchmarks;
    let mut t = term(20, 3, "keep me");
    let before = (t.content(), t.cursor().col);
    TerminalBenchmarks::benchmark_parsing(&mut t, "zz\x1b[2J", 1);
    TerminalBenchmarks::benchmark_grid_ops(&mut t, 1);
    TerminalBenchmarks::run_benchmark_suite(&mut t, "s".to_string());
    assert_eq!((t.content(), t.cursor().col), before);
}

/// RC-155: only overlapping damage regions are merged.
#[test]
fn rc155_disjoint_damage_stays_separate() {
    let mut t = Terminal::new(80, 24);
    t.add_damage_region(0, 0, 2, 2);
    t.add_damage_region(70, 20, 72, 22);
    t.merge_damage_regions();
    assert_eq!(t.get_damage_regions().len(), 2);
    // The third bridges both into one.
    t.add_damage_region(1, 1, 71, 21);
    t.merge_damage_regions();
    let r = t.get_damage_regions();
    assert_eq!(r.len(), 1);
    assert_eq!(
        (r[0].left, r[0].top, r[0].right, r[0].bottom),
        (0, 0, 72, 22)
    );
}

/// RC-068, same class: the HTML scrollback export.
#[test]
fn rc068_html_export_has_no_spacer_spaces() {
    use crate::terminal::semantic_snapshot::ExportFormat;
    let t = term(20, 1, "漢字\r\nx");
    assert!(t
        .export_scrollback(ExportFormat::Html, None)
        .contains("漢字"));
}

/// RC-102: typed text that spells a key name replays as that text.
#[test]
fn rc102_typed_key_names_stay_text() {
    use crate::terminal::macros::MacroEngine;
    let mut t = Terminal::new(80, 24);
    t.start_recording(None);
    for chunk in ["enter", "|", "up", "|", "ctrl+c", "|", "word"] {
        t.record_input(chunk.as_bytes());
    }
    let session = t.stop_recording().unwrap();
    let recorded = MacroEngine::recording_to_macro(&t, &session, "m".to_string());
    let replayed: Vec<u8> = recorded
        .events
        .iter()
        .filter_map(|e| match e {
            crate::macros::MacroEvent::KeyPress { key, .. } => {
                Some(crate::macros::KeyParser::parse_key(key))
            }
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(replayed, b"enter|up|ctrl+c|word");
}

const URL: &str = "https://example.org/a/b?c=d";

/// Position of the cell `offset` columns into unwrapped text.
fn at(offset: usize, cols: usize) -> (usize, usize) {
    (offset % cols, offset / cols)
}

/// v2-07: a URL reads the same at every width and from each of its cells.
#[test]
fn v207_wrapped_url_is_whole_at_every_width_and_cell() {
    for cols in 5..=40 {
        let t = term(cols, 12, &format!("see {URL} ok"));
        for offset in 4..4 + URL.len() {
            let (col, row) = at(offset, cols);
            assert_eq!(
                t.get_url_at(col, row).as_deref(),
                Some(URL),
                "{cols} columns, offset {offset}"
            );
        }
        for offset in [3, 4 + URL.len()] {
            let (col, row) = at(offset, cols);
            assert_eq!(t.get_url_at(col, row), None, "{cols} columns");
        }
        let (col, row) = at(4, cols);
        assert_eq!(
            t.detect_urls(),
            [DetectedItem::Url(URL.into(), col, row)],
            "{cols} columns"
        );
    }
}

/// v2-07: a URL that begins in the history is read whole from the screen.
#[test]
fn v207_url_that_begins_in_the_history() {
    let mut t = Terminal::with_scrollback(10, 3, 100);
    t.process(format!("{URL}\r\n").as_bytes());
    assert_eq!(t.get_url_at(0, 0).as_deref(), Some(URL));
    assert_eq!(t.get_url_at(6, 1).as_deref(), Some(URL));
    assert_eq!(t.detect_urls(), [DetectedItem::Url(URL.into(), 0, 0)]);
    t.process(b"\r\n\r\n");
    assert_eq!(t.detect_urls(), []);
    assert_eq!(t.get_url_at(0, 0), None);
}

/// v2-07: the column a wide character left free at the wrap is not a space.
#[test]
fn v207_url_with_a_wide_character_at_the_wrap() {
    let t = term(10, 4, "http://ab漢字 ok");
    for (col, row) in [(0, 0), (9, 0), (0, 1), (3, 1)] {
        assert_eq!(
            t.get_url_at(col, row).as_deref(),
            Some("http://ab漢字"),
            "({col}, {row})"
        );
    }
}

/// `(kind, text, cells from the top left)` of each detected item.
fn detected(t: &Terminal, cols: usize) -> Vec<(&'static str, String, usize)> {
    let mut found: Vec<_> = t
        .detect_semantic_items()
        .into_iter()
        .map(|item| match item {
            DetectedItem::Url(s, c, r) => ("url", s, r * cols + c),
            DetectedItem::FilePath(s, c, r, n) => ("path", format!("{s} {n:?}"), r * cols + c),
            DetectedItem::GitHash(s, c, r) => ("hash", s, r * cols + c),
            DetectedItem::IpAddress(s, c, r) => ("ip", s, r * cols + c),
            DetectedItem::Email(s, c, r) => ("email", s, r * cols + c),
        })
        .collect();
    found.sort();
    found
}

/// v2-07: paths, hashes, addresses and e-mails join wrapped rows too.
#[test]
fn v207_semantic_items_are_the_same_at_every_width() {
    let line = "at /usr/lib/x.rs:12 10.0.0.1 me@host.example \
                0123456789abcdef0123456789abcdef01234567 10.0.0.1";
    let wide = detected(&term(200, 2, line), 200);
    for (kind, text) in [
        ("path", "/usr/lib/x.rs Some(12)"),
        ("ip", "10.0.0.1"),
        ("email", "me@host.example"),
        ("hash", "0123456789abcdef0123456789abcdef01234567"),
    ] {
        assert!(wide.iter().any(|i| i.0 == kind && i.1 == text), "{wide:?}");
    }
    let ips: Vec<usize> = wide.iter().filter(|i| i.0 == "ip").map(|i| i.2).collect();
    assert_eq!(ips, [20, line.rfind("10.").unwrap()]);
    for cols in 5..=60 {
        assert_eq!(
            detected(&term(cols, 40, line), cols),
            wide,
            "{cols} columns"
        );
    }
}

/// v2-08: regex and plain search see a wrapped line as one line.
#[test]
fn v208_search_is_the_same_at_every_width() {
    let line = "see needle-hay ok Needle-HAY end";
    for cols in 3..=40 {
        let mut t = term(cols, 16, line);
        let flat = |row: usize, col: usize| row * cols + col;
        for case_insensitive in [false, true] {
            let options = RegexSearchOptions {
                case_insensitive,
                ..Default::default()
            };
            let found: Vec<_> = t
                .regex_search("needle-hay", options)
                .unwrap()
                .into_iter()
                .map(|m| (flat(m.row, m.col), m.end_row, m.end_col, m.length))
                .collect();
            let starts: &[usize] = if case_insensitive { &[4, 18] } else { &[4] };
            let expected: Vec<_> = starts
                .iter()
                .map(|&s| (s, (s + 9) / cols, (s + 9) % cols + 1, 10))
                .collect();
            assert_eq!(found, expected, "{cols} columns");

            let found: Vec<_> = t
                .search_text("needle-hay", !case_insensitive)
                .into_iter()
                .map(|m| (flat(m.row as usize, m.col), m.text))
                .collect();
            let expected: Vec<_> = starts
                .iter()
                .map(|&s| (s, line[s..s + 10].to_string()))
                .collect();
            assert_eq!(found, expected, "{cols} columns");
        }
        for anchored in ["^see", "end"] {
            let found = t
                .regex_search(anchored, RegexSearchOptions::default())
                .unwrap();
            assert_eq!(found.len(), 1, "{anchored} at {cols} columns");
        }
        let starts = t.regex_search("^", RegexSearchOptions::default()).unwrap();
        assert_eq!(
            (starts.len(), starts[0].row),
            (1 + 16 - line.len().div_ceil(cols), 0)
        );
    }
}

/// v2-08: across the history border each match is reported once, at the row
/// of its first character.
#[test]
fn v208_search_across_the_history_border() {
    for cols in 3..=20 {
        let mut t = Terminal::with_scrollback(cols, 2, 1000);
        t.process(b"xx needle-hay yy\r\naaaaaaaaaaa\r\nneedle-hay");
        let history = t.grid().scrollback_len() as isize;
        for (needle, count) in [("needle-hay", 2), ("aa", 5)] {
            let mut plain: Vec<(isize, usize)> = t
                .search_scrollback(needle, true, None)
                .iter()
                .chain(&t.search_text(needle, true))
                .map(|m| (m.row, m.col))
                .collect();
            plain.sort_unstable();
            let regex: Vec<(isize, usize)> = t
                .regex_search(needle, RegexSearchOptions::default())
                .unwrap()
                .iter()
                .map(|m| (m.row as isize, m.col))
                .collect();
            assert_eq!(regex.len(), count, "{needle} at {cols} columns");
            assert_eq!(plain, regex, "{needle} at {cols} columns");
            assert!(regex.iter().all(|&(row, _)| row >= -history));

            let screen_only = RegexSearchOptions {
                include_scrollback: false,
                ..Default::default()
            };
            let screen = t.regex_search(needle, screen_only).unwrap();
            assert_eq!(
                screen.len(),
                regex.iter().filter(|m| m.0 >= 0).count(),
                "{needle} at {cols} columns"
            );
        }
    }
}

/// v2-08: order, `reverse`, `max_matches` and `max_lines` go by the start row.
#[test]
fn v208_order_and_limits_go_by_the_start_row() {
    let mut t = Terminal::with_scrollback(4, 1, 100);
    t.process(b"a1a2a3a4a5\r\nz");
    // History rows -3 "a1a2", -2 "a3a4", -1 "a5"; the screen is "z".
    let rows = |m: Vec<crate::terminal::SearchMatch>| -> Vec<(isize, usize)> {
        m.iter().map(|m| (m.row, m.col)).collect()
    };
    assert_eq!(
        rows(t.search_scrollback("a", true, None)),
        [(-1, 0), (-2, 0), (-2, 2), (-3, 0), (-3, 2)]
    );
    assert_eq!(
        rows(t.search_scrollback("a", true, Some(2))),
        [(-1, 0), (-2, 0), (-2, 2)]
    );
    // Starts in row -2, ends in row -1.
    assert_eq!(rows(t.search_scrollback("a4a5", true, Some(1))), []);
    assert_eq!(rows(t.search_scrollback("a4a5", true, Some(2))), [(-2, 2)]);
    let options = RegexSearchOptions {
        reverse: true,
        max_matches: 3,
        ..Default::default()
    };
    let found: Vec<String> = t
        .regex_search(r"a\d", options)
        .unwrap()
        .into_iter()
        .map(|m| m.text)
        .collect();
    assert_eq!(found, ["a5", "a4", "a3"]);
}

/// v2-08: a wide character that did not fit does not split the text.
#[test]
fn v208_search_with_a_wide_character_at_the_wrap() {
    let mut t = term(4, 4, "abc漢字def");
    let m = &t
        .regex_search("abc漢", RegexSearchOptions::default())
        .unwrap()[0];
    assert_eq!((m.row, m.col, m.end_row, m.end_col), (0, 0, 1, 2));
    assert_eq!(t.search_text("ABC漢字d", false)[0].text, "abc漢字d");
}

/// v2-08: the alternate screen never continues the primary history.
#[test]
fn v208_alternate_screen_does_not_join_the_history() {
    let mut t = Terminal::with_scrollback(4, 2, 100);
    t.process(b"abcdefghij\x1b[?1049h\x1b[Hklmn");
    assert_eq!(t.search_text("klmn", true)[0].row, 0);
    assert!(t.search_text("dklmn", true).is_empty());
    assert!(t.search_scrollback("dklmn", true, None).is_empty());
    assert_eq!(t.search_scrollback("cdef", true, None)[0].row, -1);
}

/// v2-11: a character that arrived in two writes stays one character.
#[test]
fn v211_split_characters_reach_the_macro_whole() {
    use crate::macros::MacroEvent;
    use crate::terminal::macros::MacroEngine;
    let emoji = "😀".as_bytes();
    let convert = |chunks: &[(u64, bool, &[u8])]| {
        let mut t = Terminal::new(80, 24);
        t.start_recording(None);
        for &(_, input, data) in chunks {
            if input {
                t.record_input(data);
            } else {
                t.record_output(data);
            }
        }
        let mut session = t.stop_recording().unwrap();
        for (event, &(timestamp, ..)) in session.events.iter_mut().zip(chunks) {
            event.timestamp = timestamp;
        }
        MacroEngine::recording_to_macro(&t, &session, "m".to_string())
    };
    let shape = |m: &crate::macros::Macro| -> Vec<String> {
        m.events
            .iter()
            .map(|e| match e {
                MacroEvent::KeyPress { key, .. } => key.clone(),
                MacroEvent::Delay { duration, .. } => format!("+{duration}"),
                MacroEvent::Screenshot { .. } => "shot".into(),
            })
            .collect()
    };
    for split in 1..emoji.len() {
        let m = convert(&[
            (10, true, &emoji[..split]),
            (20, false, b"echo"),
            (30, true, &emoji[split..]),
        ]);
        assert_eq!(shape(&m), ["+30", "😀"], "split at {split}");
    }
    let m = convert(&[(10, true, b"a\xf0\x9f"), (40, false, b"x")]);
    assert_eq!(shape(&m), ["+10", "a", "\u{fffd}"]);
}

// --- $ and ^$ see the printed line, not the unused cells behind it ---

fn found(t: &mut Terminal, pattern: &str) -> Vec<(isize, usize, String)> {
    t.search(pattern, RegexSearchOptions::default())
        .unwrap()
        .into_iter()
        .map(|m| (m.row as isize, m.col, m.text))
        .collect()
}

fn fired(cols: usize, pattern: &str, input: &str) -> Vec<(usize, usize, String)> {
    use crate::terminal::TriggerEngine;
    let mut t = Terminal::new(cols, 4);
    TriggerEngine::add_trigger(&mut t, "t".into(), pattern.into(), vec![]).unwrap();
    t.process(input.as_bytes());
    TriggerEngine::process_trigger_scans(&mut t);
    TriggerEngine::poll_trigger_matches(&mut t)
        .into_iter()
        .map(|m| (m.col, m.end_col, m.text))
        .collect()
}

#[test]
fn dollar_matches_at_the_end_of_the_printed_line() {
    for (cols, input, pattern, col, end_col, text) in [
        (20, "DONE", "DONE$", 0, 4, "DONE"),
        (20, "DONE", "^DONE$", 0, 4, "DONE"),
        (4, "DONE", "DONE$", 0, 4, "DONE"),
        (20, "a 漢", "漢$", 2, 4, "漢"),
        (20, "$ ", r"^\$ $", 0, 2, "$ "),
        (20, "ab   ", r"ab +$", 0, 5, "ab   "),
    ] {
        let mut t = term(cols, 4, input);
        assert_eq!(
            found(&mut t, pattern),
            [(0, col, text.to_string())],
            "{input:?}"
        );
        assert_eq!(
            fired(cols, pattern, input),
            [(col, end_col, text.to_string())]
        );
    }
    let mut t = term(20, 3, "x\r\n\r\ny");
    assert_eq!(found(&mut t, "^$"), [(1, 0, String::new())]);
    // A wrapped line ends on its last row.
    let mut t = term(4, 3, "abcdef");
    assert_eq!(found(&mut t, "cdef$"), [(0, 2, "cdef".to_string())]);
    // A line in the history.
    let mut t = term(20, 2, "DONE\r\n\r\nx\r\ny");
    assert_eq!(found(&mut t, "^DONE$"), [(-2, 0, "DONE".to_string())]);
    assert_eq!(found(&mut t, "^$"), [(-1, 0, String::new())]);
}

// --- the end of a URL, of an e-mail address, of a path and of a hash ---

#[test]
fn a_url_ends_before_the_marks_around_it() {
    let x = "https://a.com/x";
    for row in [
        "(https://a.com/x)",
        "<https://a.com/x>",
        "\"https://a.com/x\"",
        "`https://a.com/x`",
        "[docs](https://a.com/x).",
        "{https://a.com/x}",
        "'https://a.com/x',",
        "see https://a.com/x.",
        "see https://a.com/x?! now",
    ] {
        let t = term(40, 2, row);
        assert_eq!(urls(&t), [(x.to_string(), row.find('h').unwrap())], "{row}");
        assert_eq!(
            t.get_url_at(row.find('h').unwrap() + 2, 0).as_deref(),
            Some(x)
        );
    }
    for url in [
        "https://a.com/w/R_(l)",
        "http://[::1]/x",
        "https://a.com/x?q=a(1)&b=[2]#f",
        "https://a.com/it's",
    ] {
        let t = term(40, 2, &format!("({url})"));
        assert_eq!(urls(&t), [(url.to_string(), 1)], "{url}");
    }
    let t = term(10, 4, "(https://a.com/x) z");
    assert_eq!(urls(&t), [(x.to_string(), 1)]);
    assert_eq!(t.get_url_at(2, 1).as_deref(), Some(x));
    assert_eq!(t.get_url_at(6, 1), None, "the bracket is not the URL");
}

#[test]
fn an_email_address_loses_the_marks_around_it() {
    for row in [
        "<me@host.example>,",
        "(\"me@host.example\")",
        "me@host.example,",
    ] {
        let t = term(40, 2, row);
        let emails: Vec<_> = t
            .detect_semantic_items()
            .into_iter()
            .filter_map(|i| match i {
                DetectedItem::Email(e, c, _) => Some((e, c)),
                _ => None,
            })
            .collect();
        let at = row.find('m').unwrap();
        assert_eq!(emails, [("me@host.example".to_string(), at)], "{row}");
    }
}

#[test]
fn a_git_hash_is_exactly_forty_digits() {
    let digits = "0123456789abcdef".repeat(4);
    let hashes = |cols, len: usize| -> Vec<String> {
        term(cols, 8, &format!("v {} z", &digits[..len]))
            .detect_semantic_items()
            .into_iter()
            .filter_map(|i| match i {
                DetectedItem::GitHash(h, _, _) => Some(h),
                _ => None,
            })
            .collect()
    };
    for len in [39, 41, 64] {
        assert!(hashes(80, len).is_empty(), "{len}");
    }
    assert_eq!(hashes(80, 40), [&digits[..40]]);
    assert_eq!(hashes(16, 40), [&digits[..40]], "wrapped");
    assert!(hashes(16, 41).is_empty(), "wrapped");
}

#[test]
fn a_file_path_starts_a_word() {
    let paths = |row: &str| -> Vec<(String, usize)> {
        term(80, 2, row)
            .detect_file_paths()
            .into_iter()
            .filter_map(|i| match i {
                DetectedItem::FilePath(p, c, _, _) => Some((p, c)),
                _ => None,
            })
            .collect()
    };
    let one = |p: &str, c| vec![(p.to_string(), c)];
    assert_eq!(paths("in ../src/a.rs:12"), one("../src/a.rs", 3));
    assert_eq!(paths("at ./x.rs"), one("./x.rs", 3));
    for row in [
        "at src/main.rs:3",
        "~/x 1/2",
        "see https://h.com/a",
        "file:///a",
    ] {
        assert!(paths(row).is_empty(), "{row}: {:?}", paths(row));
    }
    let both = vec![("/a".to_string(), 5), ("/b".to_string(), 8)];
    assert_eq!(paths("PATH=/a:/b"), both);
    for row in [
        "\"/a\"", "'/a'", "`/a`", "</a>", "(/a)", "[/a", "{/a", "x;/a", "x|/a", "x&/a",
    ] {
        assert_eq!(paths(row), one("/a", row.find('/').unwrap()), "{row}");
    }
    // Nothing inside a URL is a path; a path behind one still is.
    assert_eq!(paths("http://h/?next=/b,/c /d"), one("/d", 21));
}
