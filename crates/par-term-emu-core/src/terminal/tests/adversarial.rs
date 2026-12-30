//! Regression tests for output-triggered panics and stalls.

use crate::terminal::*;

#[test]
fn multibyte_osc_color_specs_are_ignored() {
    let mut term = Terminal::new(20, 5);
    for seq in [
        "\x1b]4;1;rgb:a\u{e9}/00/00\x07",
        "\x1b]10;rgb:00/a\u{e9}/00\x07",
        "\x1b]11;#a\u{e9}bcd\x07",
        "\x1b]12;#abc\u{e9}a\x07",
    ] {
        term.process(seq.as_bytes());
    }
    term.process(b"ok");
    assert!(term.content().contains("ok"));
}

#[test]
fn restored_alt_screen_cursor_stays_inside_a_shrunken_grid() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[?1049h\x1b[20;70H\x1b7");
    term.resize(10, 5);
    term.process(b"\x1b8");
    assert_eq!((term.cursor.col, term.cursor.row), (9, 4));
    term.process(b"\x1b[Z\x1b[g");
}

#[test]
fn restored_primary_cursor_stays_inside_a_shrunken_grid() {
    for (cols, rows, new_cols, new_rows) in [(20, 10, 20, 5), (80, 24, 80, 20), (20, 10, 19, 5)] {
        let mut term = Terminal::with_scrollback(cols, rows, 100);
        term.process(&vec![b'\n'; rows - 1]);
        term.process(b"\x1b7");
        term.resize(new_cols, new_rows);
        term.process(b"\x1b8LOST");
        assert!(term.cursor.row < new_rows, "row {}", term.cursor.row);
        assert!(term.content().contains("LOST"));
    }
}

/// RC-004: each mark rescans its cluster, so an unbounded cluster is quadratic.
#[test]
fn combining_marks_per_cell_are_capped() {
    let mut term = Terminal::new(20, 5);
    term.process(format!("e{}x", "\u{301}".repeat(5000)).as_bytes());
    let cell = term.active_grid().get(0, 0).unwrap();
    assert_eq!(cell.get_grapheme().chars().count(), 33);
    assert_eq!(term.active_grid().get(1, 0).unwrap().c, 'x');

    term.process(format!("\r\n\u{1F468}{}", "\u{200D}\u{1F469}".repeat(500)).as_bytes());
    let cell = term.active_grid().get(0, 1).unwrap();
    assert!(cell.get_grapheme().chars().count() <= 33);
}

/// RC-021: every split point of mixed multi-byte text must give the same screen.
#[test]
fn split_utf8_reads_lose_no_text() {
    let data = "a\u{4E2D} \u{e9}b\u{1F600}c\r\n\u{4E2D}x\u{4E2D}".as_bytes();
    let screen = |chunks: &[&[u8]]| {
        let mut term = Terminal::new(40, 5);
        for chunk in chunks {
            term.process(chunk);
        }
        term.content()
    };
    let whole = screen(&[data]);
    for i in 0..=data.len() {
        for j in i..=data.len() {
            let got = screen(&[&data[..i], &data[i..j], &data[j..]]);
            assert_eq!(got, whole, "split at {i} and {j}");
        }
    }
}

/// RC-020: the end of a synchronized update must be seen however it arrives.
#[test]
fn synchronized_update_ends_however_the_marker_arrives() {
    let long = format!("frame\x1b[?2026l{}", "x".repeat(200));
    let cases: [&[&[u8]]; 7] = [
        &[b"\x1b[?2026h", b"\x1bcframe"],
        &[b"\x1b[?2026h", long.as_bytes()],
        &[b"\x1b[?2026hframe\x1b[?20", b"26l"],
        &[b"\x1b[?2026hframe\x1b", b"[?2026l"],
        &[b"\x1b[?2026h", b"frame\x1b[?20", b"26l"],
        &[b"\x1b[?2026h", b"frame\x1b[?25;2026l"],
        &[b"\x1b[?2026h", b"frame\x1b[?2026;25l"],
    ];
    for (i, chunks) in cases.iter().enumerate() {
        let mut term = Terminal::new(80, 24);
        for chunk in *chunks {
            term.process(chunk);
        }
        assert!(!term.synchronized_updates(), "case {i}");
        assert!(term.content().contains("frame"), "case {i}");
    }
}

#[test]
fn unterminated_synchronized_update_is_shown_past_the_byte_cap() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[?2026h");
    let chunk = b"y\r\n".repeat(20_000);
    for _ in 0..40 {
        term.process(&chunk);
    }
    assert!(!term.synchronized_updates());
    assert!(term.content().contains('y'));
}

/// RC-022: DECFRA must not store control characters.
#[test]
fn decfra_stores_no_control_characters() {
    let mut term = Terminal::new(10, 3);
    term.process(b"abc");
    for pc in [1, 7, 8, 10, 27, 31, 127, 155, 159, 256, 283] {
        term.process(format!("\x1b[{pc};1;1;1;3$x").as_bytes());
        assert!(term.content().starts_with("abc"), "Pc={pc}");
    }
    term.process(b"\x1b[35;1;1;1;3$x");
    assert!(term.content().starts_with("###"));
    term.process(b"\x1b[;1;1;1;3$x");
    assert_eq!(term.active_grid().get(0, 0).unwrap().c, ' ');
}

/// RC-023: an export reads in the order the program wrote.
#[test]
fn export_text_keeps_scrollback_in_output_order() {
    let mut term = Terminal::with_scrollback(8, 3, 100);
    term.process(b"one\r\ntwo\r\nwrapped across rows\r\nthree\r\nfour\r\nfive");
    let text = term.export_text();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines,
        ["one", "two", "wrapped across rows", "three", "four", "five"]
    );
    assert_eq!(term.text_export_snapshot().export_text(), text);

    // The wrapped line straddles the scrollback and the screen.
    let mut term = Terminal::with_scrollback(8, 2, 100);
    term.process(b"one\r\nwrapped across\r\nz");
    assert_eq!(
        term.export_text().lines().collect::<Vec<_>>(),
        ["one", "wrapped across", "z"]
    );
}

/// RC-074: the clipboard cut may fall inside a character.
#[test]
fn clipboard_truncation_respects_character_boundaries() {
    for max in 1..40 {
        let mut content = "\u{4E2D}".repeat(30);
        sanitize_clipboard_content(&mut content, max);
        assert!(content.len() <= max);
    }
}

/// RC-091: rectangle bounds far past the grid cost no more than the grid.
#[test]
fn rectangle_methods_are_bounded_by_the_grid() {
    let mut term = Terminal::new(10, 3);
    let huge = usize::MAX;
    term.fill_rectangle(0, 0, huge, huge, '#');
    assert!(term.content().starts_with("##########"));
    term.erase_rectangle(1, 0, huge, huge);
    assert_eq!(term.get_rectangle(0, 0, huge, huge).len(), 3);
    term.calculate_rectangle_checksum(0, 0, huge, huge);
    assert_eq!(term.get_row_range(0, huge).len(), 3);
}

/// RC-037: edits after a scrollback shrink stay visible to damage queries.
#[test]
fn scrollback_shrink_on_the_alt_screen_keeps_damage_visible() {
    let mut term = Terminal::with_scrollback(10, 3, 100);
    term.process(&b"line\r\n".repeat(20));
    term.process(b"\x1b[?1049h\x1b[H");
    term.set_max_scrollback(5);
    let seen = term.damage_generation();
    term.process(b"new");
    assert!(term.dirty_rows_since(seen).any(|row| row == 0));
}

/// RC-116: only the margin row scrolls, and relative motion stops at margins.
#[test]
fn index_and_vertical_motion_respect_the_scroll_region() {
    let mut term = Terminal::new(10, 6);
    let row = |term: &mut Terminal, seq: &str| {
        term.process(seq.as_bytes());
        term.cursor.row
    };
    term.process(b"0\r\n1\r\n2\r\n3\r\n4\r\n5\x1b[3;4r");
    let before = term.content();
    assert_eq!(row(&mut term, "\x1b[2;1H\x1bM"), 0);
    assert_eq!(row(&mut term, "\x1b[5;1H\x1bD"), 5);
    assert_eq!(row(&mut term, "\x1b[5;1H\x1bE"), 5);
    assert_eq!(term.content(), before);
    assert_eq!(row(&mut term, "\x1b[4;1H\x1b[9A"), 2);
    assert_eq!(row(&mut term, "\x1b[3;1H\x1b[9B"), 3);
    assert_eq!(row(&mut term, "\x1b[4;1H\x1b[9F"), 2);
    assert_eq!(row(&mut term, "\x1b[3;1H\x1b[9E"), 3);
    assert_eq!(row(&mut term, "\x1b[2;1H\x1b[9A"), 0);
    assert_eq!(row(&mut term, "\x1b[5;1H\x1b[9B"), 5);
}

/// RC-167: VT and FF act as line feeds.
#[test]
fn vertical_tab_and_form_feed_act_as_line_feeds() {
    let mut term = Terminal::new(10, 5);
    term.process(b"a\x0bb\x0cc");
    assert_eq!((term.cursor.row, term.cursor.col), (2, 3));
}

/// RC-169: an out-of-range colour is ignored, not truncated to 8 bits.
#[test]
fn out_of_range_sgr_colours_are_ignored() {
    let mut term = Terminal::new(10, 3);
    term.process(b"\x1b[31m");
    let red = term.attrs.fg;
    for seq in ["38;5;300", "38;2;256;0;0", "38:5:300", "38:2::0:256:0"] {
        term.process(format!("\x1b[{seq}m").as_bytes());
        assert_eq!(term.attrs.fg, red, "{seq}");
    }
    term.process(b"\x1b[38;2;256;0;0;1m");
    assert!(
        term.attrs.flags.bold(),
        "parameters after the colour still apply"
    );
}

/// RC-113: a pixel size below the grid size must not give zero-sized cells.
#[test]
fn tiny_pixel_size_keeps_cells_usable() {
    let mut term = Terminal::new(80, 24);
    term.set_pixel_size(10, 10);
    assert_eq!(term.cell_dimensions(), (1, 1));
    term.process(b"\x1b_Ga=T,f=24,i=1,s=1,v=1,c=2;AAAA\x1b\\");
    assert_eq!(term.graphics_count(), 1);
    assert_eq!(crate::graphics::cell_size_for(4, 4, 0, 0), (4, 4));
}

/// RC-101: an imported snapshot cannot carry sizes that later panic.
#[test]
fn graphics_import_rejects_invalid_sizes() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b_Ga=T,f=24,i=1,s=1,v=1;AAAA\x1b\\");
    let json = term.export_json_graphics();
    let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
    value["placements"][0]["cell_dimensions"] = serde_json::json!([0, 2]);
    assert!(term.import_json_graphics(&value.to_string()).is_err());
    let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
    value["placements"][0]["width"] = serde_json::json!(1000);
    assert!(term.import_json_graphics(&value.to_string()).is_err());
    assert_eq!(term.import_json_graphics(&json), Ok(1));
}

/// RC-082: each zone closes once, with the exit code.
#[test]
fn command_output_zone_closes_once() {
    let mut term = Terminal::new(80, 24);
    for seq in ["A", "B", "C", "D;3", "A", "B", "C", "D;0", "A"] {
        term.process(format!("\x1b]133;{seq}\x07x\r\n").as_bytes());
    }
    let mut closed = std::collections::HashMap::new();
    for event in term.poll_events() {
        if let TerminalEvent::ZoneClosed { zone_id, .. } = event {
            *closed.entry(zone_id).or_insert(0) += 1;
        }
    }
    assert!(closed.values().all(|&count| count == 1), "{closed:?}");
    assert_eq!(closed.len(), 6);
}

/// RC-039: a palette or default colour change damages the screen.
#[test]
fn colour_changes_report_damage() {
    let mut term = Terminal::new(10, 3);
    term.process(b"text");
    for seq in [
        "4;1;#102030",
        "104",
        "10;#102030",
        "11;#203040",
        "110",
        "111",
    ] {
        let seen = term.damage_generation();
        term.process(format!("\x1b]{seq}\x07").as_bytes());
        assert_eq!(term.dirty_rows_since(seen).count(), 3, "{seq}");
    }
    let seen = term.damage_generation();
    term.process(b"\x1b]104\x07\x1b]11;?\x07");
    assert_eq!(term.dirty_rows_since(seen).count(), 0);
}

/// RC-168: an unset default colour is reported as the colour painted.
#[test]
fn default_colour_queries_report_the_painted_colours() {
    let mut term = Terminal::new(10, 3);
    term.process(b"\x1b]10;?\x07\x1b]11;?\x07");
    let reply = String::from_utf8(term.drain_responses()).unwrap();
    assert!(reply.contains("]10;rgb:e5e5/e5e5/e5e5"), "{reply:?}");
    assert!(reply.contains("]11;rgb:0000/0000/0000"), "{reply:?}");
    // Entry 0 equals the fixed black table, so set it to tell them apart.
    term.process(b"\x1b]4;0;rgb:01/02/03\x07\x1b]11;?\x07");
    let reply = String::from_utf8(term.drain_responses()).unwrap();
    assert!(reply.contains("]11;rgb:0101/0202/0303"), "{reply:?}");
}

/// A terminal with no theme has a #000000 default background, before and
/// after the resets.
#[test]
fn unthemed_default_background_is_pure_black() {
    let mut term = Terminal::new(10, 3);
    let mut background = |sequence: &str| {
        term.process(format!("{sequence}\x1b]11;?\x07").as_bytes());
        String::from_utf8(term.drain_responses()).unwrap()
    };
    let black = "]11;rgb:0000/0000/0000";
    let set = "]11;rgb:0101/0202/0303";
    for (change, reset) in [
        ("\x1b]11;rgb:01/02/03\x07", "\x1b]111\x07"),
        ("\x1b]4;0;rgb:01/02/03\x07", "\x1b]104\x07"),
    ] {
        let reply = background("");
        assert!(reply.contains(black), "{change:?}: {reply:?}");
        let reply = background(change);
        assert!(reply.contains(set), "{change:?}: {reply:?}");
        let reply = background(reset);
        assert!(reply.contains(black), "{reset:?}: {reply:?}");
    }
}

/// RC-046: every stored wide cell has its spacer and every spacer its cell.
#[test]
fn wide_cells_are_always_paired() {
    for input in [
        "\x1b[?7l\x1b[1;6H\u{4E2D}",
        "a\u{4E2D}\x1b[1;1H\u{2764}\u{FE0F}",
        "\x1b[1;2H\u{4E2D}\x1b[1;1H\u{2764}\x1b[1;2H\u{FE0F}",
    ] {
        let mut term = Terminal::new(6, 2);
        term.process(input.as_bytes());
        let row = term.active_grid().row(0).unwrap();
        for col in 0..6 {
            let wide = row[col].flags.wide_char();
            let has_spacer = col + 1 < 6 && row[col + 1].flags.wide_char_spacer();
            assert_eq!(wide, has_spacer, "{input:?} column {col}");
        }
        assert!(!row[0].flags.wide_char_spacer(), "{input:?}");
    }
}

/// RC-170: under origin mode rectangle coordinates are relative to the region.
#[test]
fn rectangle_operations_follow_origin_mode() {
    let mut term = Terminal::new(6, 5);
    term.process(b"\x1b[2;4r\x1b[?6h\x1b[35;1;1;9;2$x");
    assert_eq!(term.content().trim_end(), "\n##\n##\n##");
    term.process(b"\x1b[1;1;1;1$z");
    assert_eq!(term.content().trim_end(), "\n #\n##\n##");
}

/// RC-072: unfinished notifications and progress bars are bounded.
#[test]
fn pending_notifications_and_progress_bars_are_capped() {
    let mut term = Terminal::new(20, 3);
    let chunk = "x".repeat(4000);
    for i in 0..300 {
        term.process(format!("\x1b]99;i=n{i}:d=0;{chunk}\x07").as_bytes());
        term.process(format!("\x1b]934;set;p{i};percent=5\x07").as_bytes());
    }
    for _ in 0..40 {
        term.process(format!("\x1b]99;i=big:d=0;{chunk}\x07").as_bytes());
    }
    assert!(term.notifications_state.osc99_pending.len() <= 32);
    assert!(term.notifications_state.osc99_pending["big"].title.len() <= 64 * 1024);
    assert_eq!(term.progress_state.named_progress_bars.len(), 128);
    assert!(term.progress_state.named_progress_bars.contains_key("p299"));
}

/// RC-157: an inline image is found at every cell it covers.
#[test]
fn inline_image_is_found_at_every_covered_cell() {
    use crate::terminal::image::{ImageFormat, ImageProtocol, InlineImage};
    let mut term = Terminal::new(20, 10);
    term.add_inline_image(InlineImage {
        id: None,
        protocol: ImageProtocol::ITerm2,
        format: ImageFormat::PNG,
        data: Vec::new(),
        width: 1,
        height: 1,
        position: (2, 3),
        display_cols: 4,
        display_rows: 2,
    });
    assert_eq!(term.get_images_at(5, 4).len(), 1);
    assert!(term.get_images_at(6, 4).is_empty());
    assert!(term.get_images_at(2, 5).is_empty());
}

/// RC-042: a resize publishes `SizeChanged`, once, and only when it changes.
#[test]
fn resize_publishes_size_changed() {
    let mut term = Terminal::new(10, 3);
    term.resize(20, 5);
    term.resize(20, 5);
    let sizes: Vec<_> = term
        .poll_events()
        .into_iter()
        .filter(|e| matches!(e, TerminalEvent::SizeChanged(..)))
        .collect();
    assert_eq!(sizes, [TerminalEvent::SizeChanged(20, 5)]);
}

/// RC-040: the event queue is bounded by bytes as well as by count.
#[test]
fn event_queue_is_bounded_by_bytes() {
    let mut term = Terminal::new(10, 3);
    let title = "t".repeat(1 << 19);
    for i in 0..40 {
        term.process(format!("\x1b]2;{i}{title}\x07").as_bytes());
    }
    let kept = term.poll_events().len();
    assert!((1..=32).contains(&kept), "{kept}");
    term.process(b"\x1b]2;after\x07");
    assert_eq!(term.poll_events().len(), 1);
}

/// RC-041: links nothing refers to are reclaimed, live ones keep their URL.
#[test]
fn hyperlinks_and_user_vars_are_bounded() {
    let mut term = Terminal::with_scrollback(20, 3, 50);
    term.process(b"\x1b]8;;http://kept\x07K\x1b]8;;\x07\r\n");
    for i in 0..40_000 {
        term.process(format!("\r\x1b]8;;http://h/{i}\x07x\x1b]8;;\x07").as_bytes());
    }
    assert!(term.hyperlink_state.hyperlinks.len() <= 16 * 1024);
    let kept = term
        .active_grid()
        .get(0, 0)
        .unwrap()
        .flags
        .hyperlink_id
        .unwrap();
    assert_eq!(
        term.get_hyperlink_url(kept.get()),
        Some("http://kept".to_string())
    );

    for i in 0..1000 {
        term.set_user_var(format!("v{i}"), "1".to_string());
    }
    term.set_user_var("v0".to_string(), "2".to_string());
    term.set_user_var("v1".to_string(), "x".repeat(2 << 20));
    let vars = &term.badge_state.session_variables.custom;
    assert_eq!(vars.len(), 256);
    assert_eq!((vars["v0"].as_str(), vars["v1"].as_str()), ("2", "1"));
}

/// RC-114: an unimplemented marked sequence must not run as the plain one.
#[test]
fn unimplemented_csi_forms_do_nothing() {
    let mut term = Terminal::with_scrollback(10, 4, 10);
    term.process(b"a\r\nb\r\nc\x1b[2;3r\x1b[1;5H");
    let state = |term: &Terminal| {
        (
            term.content(),
            term.cursor.col,
            term.cursor.row,
            term.margins.scroll_region_top,
            term.margins.scroll_region_bottom,
        )
    };
    let before = state(&term);
    for seq in [
        "?1;1;0S", "?1;4r", "?1s", "2 A", "2 @", ">1T", "=c", "?3P", "1'}", ">5n",
    ] {
        term.process(format!("\x1b[{seq}").as_bytes());
        assert_eq!(state(&term), before, "{seq}");
    }
    assert!(term.drain_responses().is_empty());
}

/// RC-170: a rectangle that starts off the screen still does nothing.
#[test]
fn off_screen_rectangles_do_nothing() {
    let mut term = Terminal::new(6, 3);
    term.process(b"abcdef\r\nghijkl\r\nmnopqr");
    let before = term.content();
    for seq in [
        "35;9;1;9;6$x",
        "35;1;9;3;9$x",
        "9;1;9;6$z",
        "1;1;1;3;1;9;1$v",
        "1;9;3;9;1$r",
        "9;1;9;6;1$t",
    ] {
        term.process(format!("\x1b[{seq}").as_bytes());
        assert_eq!(term.content(), before, "{seq}");
    }
}

#[test]
fn upload_requests_count_toward_the_event_byte_cap() {
    let mut term = Terminal::new(10, 3);
    let format = "f".repeat(1 << 19);
    for _ in 0..40 {
        term.process(format!("\x1b]1337;RequestUpload=format={format}\x07").as_bytes());
    }
    let kept = term.poll_events().len();
    assert!((1..=32).contains(&kept), "{kept}");
}

#[test]
fn popping_the_colour_stack_reports_damage() {
    let mut term = Terminal::new(10, 3);
    term.process(b"text\x1b[#P\x1b]4;1;#102030\x07");
    let seen = term.damage_generation();
    term.process(b"\x1b[#Q");
    assert_eq!(term.dirty_rows_since(seen).count(), 3);
}

#[test]
fn rejected_wide_character_leaves_insert_mode_row_alone() {
    let mut term = Terminal::new(6, 2);
    term.process(b"abcdef\x1b[?7l\x1b[4h\x1b[1;6H");
    term.process("\u{4E2D}".as_bytes());
    assert!(term.content().starts_with("abcdef"));
}

#[test]
fn oversized_notification_ids_and_actions_are_dropped() {
    let mut term = Terminal::new(10, 3);
    let big = "i".repeat(5000);
    term.process(format!("\x1b]99;i={big}:d=0;t\x07").as_bytes());
    term.process(format!("\x1b]99;i=a:d=0:a={big};t\x07").as_bytes());
    assert!(term.notifications_state.osc99_pending.is_empty());
}

/// RC-078: program output writes the clipboard sync log.
#[test]
fn osc52_records_sync_events() {
    let mut term = Terminal::new(10, 3);
    term.process(b"\x1b]52;c;aGVsbG8=\x07\x1b]52;c;?\x07");
    let events = term.get_clipboard_sync_events();
    assert_eq!(events.len(), 1, "a refused read records nothing");
    assert_eq!(
        (events[0].content.as_str(), events[0].is_write),
        ("hello", true)
    );
    term.set_allow_clipboard_read(true);
    term.process(b"\x1b]52;c;?\x07");
    assert_eq!(term.get_clipboard_sync_events().len(), 2);
}

/// RC-088: a non-ASCII colour string is refused, not sliced.
#[test]
fn parse_color_refuses_non_ascii_hex() {
    use crate::ansi_utils::parse_color;
    assert!(parse_color("#\u{6f22}\u{6f22}").is_none());
    assert!(parse_color("#+1+2+3").is_none());
    assert!(parse_color("#0a0B0c").is_some());
}

/// RC-015: a synchronized update is recorded once, in order.
#[test]
fn synchronized_output_is_recorded_once() {
    let mut term = Terminal::new(10, 3);
    term.start_recording(None);
    let chunks: [&[u8]; 3] = [b"a\x1b[?2026h", b"b", b"c\x1b[?2026l"];
    for chunk in chunks {
        term.process(chunk);
    }
    let session = term.stop_recording().unwrap();
    let recorded: Vec<u8> = session.events.iter().flat_map(|e| e.data.clone()).collect();
    assert_eq!(recorded, chunks.concat());
    assert!(term.content().starts_with("abc"));
}

/// RC-159: a benchmark of zero iterations reports zero instead of dividing.
#[test]
fn zero_iteration_benchmarks_do_not_panic() {
    use crate::terminal::benchmarks::TerminalBenchmarks as B;
    let mut term = Terminal::new(10, 3);
    for result in [
        B::benchmark_rendering(&mut term, 0),
        B::benchmark_parsing(&mut term, "x", 0),
        B::benchmark_grid_ops(&mut term, 0),
    ] {
        assert_eq!(result.avg_time_us, result.total_time_us);
    }
}

/// RC-170: selective erase and checksum count from the margins in origin mode.
#[test]
fn selective_erase_and_checksum_follow_origin_mode() {
    let mut term = Terminal::new(6, 4);
    term.process(b"aaaaaa\r\nbbbbbb\r\ncccccc\r\ndddddd\x1b[2;3r\x1b[?6h");
    term.process(b"\x1b[7;1;1;1;1;1*y");
    assert_eq!(term.drain_responses(), b"\x1bP7!~0062\x1b\\");
    term.process(b"\x1b[1;1;1;6${");
    let rows: Vec<String> = term
        .content()
        .lines()
        .map(|l| l.trim_end().to_string())
        .collect();
    assert_eq!(rows, ["aaaaaa", "", "cccccc", "dddddd"]);
}

/// Margins in a state file cannot make a rectangle operation underflow.
#[test]
fn restored_margins_are_clamped() {
    for (top, bottom, left, right) in [
        (3, 1, 5, 2),
        (50, 60, 70, 80),
        (0, usize::MAX, 0, usize::MAX),
    ] {
        let mut term = Terminal::new(10, 4);
        let mut snap = term.capture_snapshot();
        snap.origin_mode = true;
        snap.use_lr_margins = true;
        (snap.scroll_region_top, snap.scroll_region_bottom) = (top, bottom);
        (snap.left_margin, snap.right_margin) = (left, right);
        term.restore_from_snapshot(snap);
        for seq in [
            "65$x",
            "$z",
            "1;1;2;2;1;2;2$v",
            "1;1;2;2;1$r",
            "1;1;2;2;1$t",
            "${",
            "1*y",
        ] {
            term.process(format!("\x1b[{seq}").as_bytes());
        }
        term.process(b"\x1b[5;5Htext\r\n\n\n\n\n");
    }
}

/// RC-118: the styled export carries SGR, in the order and joining of the
/// plain one, and nothing but SGR.
#[test]
fn styled_export_carries_sgr() {
    let mut term = Terminal::with_scrollback(6, 2, 20);
    term.process(b"\x1b[31mred\x1b[0m\r\nplain\r\n\x1b[1;44mwrapped-line\x1b[0m\r\nend");
    let styled = term.export_styled();
    assert_eq!(styled, term.text_export_snapshot().export_styled());

    let mut stripped = String::new();
    let mut chars = styled.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            assert_eq!(chars.next(), Some('['));
            assert!(chars.by_ref().find(|c| !matches!(c, '0'..='9' | ';' | ':')) == Some('m'));
        } else {
            assert!(c == '\n' || !c.is_control(), "{c:?}");
            stripped.push(c);
        }
    }
    assert_eq!(stripped, term.export_text());
    assert_ne!(styled, stripped);

    // Each styled line closes what it opened.
    for line in styled.lines().filter(|l| l.contains('\x1b')) {
        assert!(line.ends_with("\x1b[0m"), "{line:?}");
    }

    let mut replay = Terminal::with_scrollback(6, 2, 20);
    replay.process(styled.replace('\n', "\r\n").as_bytes());
    assert_eq!(replay.export_styled(), styled);
}

/// r5-core-11: a zero size is refused, so nothing that follows the size moves.
#[test]
fn a_resize_to_a_zero_dimension_changes_nothing() {
    let state = |term: &mut Terminal| {
        (
            term.size(),
            (term.margins.left_margin, term.margins.right_margin),
            (
                term.margins.scroll_region_top,
                term.margins.scroll_region_bottom,
            ),
            term.tab_stops.clone(),
            term.evaluate_badge(),
            term.pixel_size(),
        )
    };
    for xterm in [false, true] {
        for (cols, rows) in [(5, 0), (0, 4), (0, 0)] {
            let mut term = Terminal::with_scrollback(20, 4, 5);
            term.set_xterm_resize(xterm);
            term.set_pixel_size(200, 80);
            term.set_badge_format(Some("\\(session.columns)x\\(session.rows)".into()));
            term.process(b"1\r\n2\r\n3\r\n4\r\n5\r\n6");
            let history = term.grid.scrollback_len();
            let before = state(&mut term);
            term.start_recording(None);
            term.resize(cols, rows);
            assert_eq!(term.resize_with_viewport(cols, rows, 1), 1);
            assert_eq!(term.resize_with_viewport(cols, rows, 99), history);
            drop(term.resize_deferred(cols, rows));
            let session = term.stop_recording().unwrap();
            assert!(!term.export_asciicast(&session).contains("\"r\""));
            assert_eq!(state(&mut term), before, "{cols}x{rows}, xterm {xterm}");
        }
    }
}
