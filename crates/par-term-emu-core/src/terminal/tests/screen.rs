use crate::terminal::screen::{hsl_to_rgb, hsv_to_rgb, rgb_to_hsl, rgb_to_hsv, ColorHSL, ColorHSV};

// ─── Color Math ────────────────────────────────────────────────────────────

#[test]
fn test_rgb_to_hsv_red() {
    let hsv = rgb_to_hsv(255, 0, 0);
    assert!(
        (hsv.h - 0.0).abs() < 1.0,
        "hue should be ~0 for red, got {}",
        hsv.h
    );
    assert!(
        (hsv.s - 1.0).abs() < 0.01,
        "saturation should be 1.0, got {}",
        hsv.s
    );
    assert!(
        (hsv.v - 1.0).abs() < 0.01,
        "value should be 1.0, got {}",
        hsv.v
    );
}

#[test]
fn test_rgb_to_hsv_green() {
    let hsv = rgb_to_hsv(0, 255, 0);
    assert!(
        (hsv.h - 120.0).abs() < 1.0,
        "hue should be ~120 for green, got {}",
        hsv.h
    );
    assert!((hsv.s - 1.0).abs() < 0.01);
    assert!((hsv.v - 1.0).abs() < 0.01);
}

#[test]
fn test_rgb_to_hsv_blue() {
    let hsv = rgb_to_hsv(0, 0, 255);
    assert!(
        (hsv.h - 240.0).abs() < 1.0,
        "hue should be ~240 for blue, got {}",
        hsv.h
    );
    assert!((hsv.s - 1.0).abs() < 0.01);
    assert!((hsv.v - 1.0).abs() < 0.01);
}

#[test]
fn test_rgb_to_hsv_black() {
    let hsv = rgb_to_hsv(0, 0, 0);
    assert!(
        (hsv.s - 0.0).abs() < 0.01,
        "saturation of black should be 0"
    );
    assert!((hsv.v - 0.0).abs() < 0.01, "value of black should be 0");
}

#[test]
fn test_rgb_to_hsv_white() {
    let hsv = rgb_to_hsv(255, 255, 255);
    assert!(
        (hsv.s - 0.0).abs() < 0.01,
        "saturation of white should be 0"
    );
    assert!((hsv.v - 1.0).abs() < 0.01, "value of white should be 1.0");
}

#[test]
fn test_hsv_to_rgb_roundtrip_red() {
    let (r, g, b) = hsv_to_rgb(ColorHSV {
        h: 0.0,
        s: 1.0,
        v: 1.0,
    });
    assert_eq!(r, 255);
    assert_eq!(g, 0);
    assert_eq!(b, 0);
}

#[test]
fn test_hsv_to_rgb_roundtrip_green() {
    let (r, g, b) = hsv_to_rgb(ColorHSV {
        h: 120.0,
        s: 1.0,
        v: 1.0,
    });
    assert_eq!(r, 0);
    assert_eq!(g, 255);
    assert_eq!(b, 0);
}

#[test]
fn test_hsv_to_rgb_roundtrip_blue() {
    let (r, g, b) = hsv_to_rgb(ColorHSV {
        h: 240.0,
        s: 1.0,
        v: 1.0,
    });
    assert_eq!(r, 0);
    assert_eq!(g, 0);
    assert_eq!(b, 255);
}

#[test]
fn test_rgb_hsv_full_roundtrip() {
    let (r_in, g_in, b_in) = (200u8, 100u8, 50u8);
    let hsv = rgb_to_hsv(r_in, g_in, b_in);
    let (r_out, g_out, b_out) = hsv_to_rgb(hsv);
    assert!(
        (r_in as i32 - r_out as i32).abs() <= 2,
        "r: {} vs {}",
        r_in,
        r_out
    );
    assert!(
        (g_in as i32 - g_out as i32).abs() <= 2,
        "g: {} vs {}",
        g_in,
        g_out
    );
    assert!(
        (b_in as i32 - b_out as i32).abs() <= 2,
        "b: {} vs {}",
        b_in,
        b_out
    );
}

#[test]
fn test_rgb_to_hsl_red() {
    let hsl = rgb_to_hsl(255, 0, 0);
    assert!(
        (hsl.h - 0.0).abs() < 1.0,
        "hue should be ~0 for red, got {}",
        hsl.h
    );
    assert!((hsl.s - 1.0).abs() < 0.01, "saturation should be 1.0");
    assert!(
        (hsl.l - 0.5).abs() < 0.01,
        "lightness of pure red should be 0.5"
    );
}

#[test]
fn test_rgb_to_hsl_white() {
    let hsl = rgb_to_hsl(255, 255, 255);
    assert!(
        (hsl.l - 1.0).abs() < 0.01,
        "lightness of white should be 1.0"
    );
    assert!(
        (hsl.s - 0.0).abs() < 0.01,
        "saturation of white should be 0"
    );
}

#[test]
fn test_rgb_to_hsl_black() {
    let hsl = rgb_to_hsl(0, 0, 0);
    assert!((hsl.l - 0.0).abs() < 0.01, "lightness of black should be 0");
    assert!(
        (hsl.s - 0.0).abs() < 0.01,
        "saturation of black should be 0"
    );
}

#[test]
fn test_hsl_to_rgb_roundtrip_red() {
    let (r, g, b) = hsl_to_rgb(ColorHSL {
        h: 0.0,
        s: 1.0,
        l: 0.5,
    });
    assert_eq!(r, 255);
    assert_eq!(g, 0);
    assert_eq!(b, 0);
}

#[test]
fn test_rgb_hsl_full_roundtrip() {
    let (r_in, g_in, b_in) = (128u8, 64u8, 192u8);
    let hsl = rgb_to_hsl(r_in, g_in, b_in);
    let (r_out, g_out, b_out) = hsl_to_rgb(hsl);
    assert!(
        (r_in as i32 - r_out as i32).abs() <= 2,
        "r: {} vs {}",
        r_in,
        r_out
    );
    assert!(
        (g_in as i32 - g_out as i32).abs() <= 2,
        "g: {} vs {}",
        g_in,
        g_out
    );
    assert!(
        (b_in as i32 - b_out as i32).abs() <= 2,
        "b: {} vs {}",
        b_in,
        b_out
    );
}

// ─── HSL canonical delegation (QA-009) ─────────────────────────────────────

#[test]
fn test_rgb_to_hsl_adapter_matches_color_utils_scale() {
    // rgb_to_hsl is a 0-1 rescale of color_utils::Color::to_hsl (0-100);
    // the two must agree across a color sweep, including achromatic colors.
    for r in (0..=255u8).step_by(15) {
        for g in (0..=255u8).step_by(15) {
            for b in (0..=255u8).step_by(15) {
                let hsl = rgb_to_hsl(r, g, b);
                let (h, s, l) = crate::color::Color::Rgb(r, g, b).to_hsl();
                let dh = (hsl.h - h).abs().min(360.0 - (hsl.h - h).abs());
                assert!(
                    dh < 1e-3,
                    "hue mismatch for ({r},{g},{b}): {} vs {h}",
                    hsl.h
                );
                assert!(
                    (hsl.s - s / 100.0).abs() < 1e-5,
                    "saturation mismatch for ({r},{g},{b})"
                );
                assert!(
                    (hsl.l - l / 100.0).abs() < 1e-5,
                    "lightness mismatch for ({r},{g},{b})"
                );
            }
        }
    }
}

#[test]
fn test_hsl_round_trip_property() {
    // from_hsl(to_hsl(c)) must reproduce c within one step per channel.
    for r in (0..=255u8).step_by(17) {
        for g in (0..=255u8).step_by(17) {
            for b in (0..=255u8).step_by(17) {
                let (h, s, l) = crate::color::Color::Rgb(r, g, b).to_hsl();
                let (r2, g2, b2) = crate::color::Color::from_hsl(h, s, l).to_rgb();
                assert!(
                    (r as i32 - r2 as i32).abs() <= 1,
                    "r round-trip ({r},{g},{b}) -> {r2}"
                );
                assert!(
                    (g as i32 - g2 as i32).abs() <= 1,
                    "g round-trip ({r},{g},{b}) -> {g2}"
                );
                assert!(
                    (b as i32 - b2 as i32).abs() <= 1,
                    "b round-trip ({r},{g},{b}) -> {b2}"
                );
            }
        }
    }
}

#[test]
fn test_rgb_to_hsl_achromatic_lightness_scale() {
    // Achromatic colors must report lightness on the full 0-1 scale
    // (the canonical path previously returned 0-1-as-percent for these).
    assert!((rgb_to_hsl(255, 255, 255).l - 1.0).abs() < 1e-6);
    assert!((rgb_to_hsl(0, 0, 0).l - 0.0).abs() < 1e-6);
    assert!((rgb_to_hsl(128, 128, 128).l - 128.0 / 255.0).abs() < 1e-2);
}

// ─── Selection API ─────────────────────────────────────────────────────────

use crate::terminal::screen::SelectionMode;
use crate::terminal::Terminal;

#[test]
fn test_set_and_get_selection() {
    let mut term = Terminal::new(80, 24);
    term.set_selection((5, 2), (15, 2), SelectionMode::Character);
    let sel = term.get_selection().expect("selection should be set");
    assert_eq!(sel.start, (5, 2));
    assert_eq!(sel.end, (15, 2));
}

#[test]
fn test_get_selected_text() {
    let mut term = Terminal::new(80, 24);
    term.process(b"hello world");
    term.set_selection((6, 0), (11, 0), SelectionMode::Character);
    let text = term.get_selected_text().expect("should have selected text");
    assert!(
        text.contains("world"),
        "selected text should contain 'world', got: {:?}",
        text
    );
}

#[test]
fn test_selection_columns_inside_multibyte_chars_do_not_panic() {
    // SEC-002: display columns must map to char boundaries, never byte
    // offsets. Columns 2 and 4 of "aé🇺🇸b" fall on the flag grapheme.
    let mut term = Terminal::new(80, 24);
    term.process("aé🇺🇸b".as_bytes());

    term.set_selection((2, 0), (4, 0), SelectionMode::Character);
    let text = term.get_selected_text().expect("selection text");
    assert!(
        !text.contains('a') && !text.contains('b'),
        "columns 2..4 exclude the ASCII edges, got: {:?}",
        text
    );

    term.set_selection((1, 0), (3, 0), SelectionMode::Block);
    let _ = term.get_selected_text().expect("block selection text");
}

#[test]
fn test_selection_coords_clamped_to_grid() {
    // SEC-002: client-supplied coordinates arrive unvalidated; absurd
    // values must clamp instead of slicing out of range.
    let mut term = Terminal::new(80, 24);
    term.process(b"hello world");
    term.set_selection((999, 999), (1234, 1234), SelectionMode::Character);
    let sel = term.get_selection().expect("selection should be set");
    assert!(
        sel.start.0 <= 80 && sel.end.0 <= 80,
        "cols clamped: {:?}",
        sel
    );
    assert!(
        sel.start.1 <= 23 && sel.end.1 <= 23,
        "rows clamped: {:?}",
        sel
    );
    let _ = term.get_selected_text().expect("must not panic");
}

#[test]
fn test_clear_selection() {
    let mut term = Terminal::new(80, 24);
    term.set_selection((0, 0), (5, 0), SelectionMode::Character);
    assert!(term.get_selection().is_some());
    term.clear_selection();
    assert!(term.get_selection().is_none());
}

#[test]
fn test_select_line() {
    let mut term = Terminal::new(80, 24);
    term.process(b"hello");
    term.select_line(0);
    let sel = term
        .get_selection()
        .expect("should have selection after select_line");
    assert_eq!(sel.start.1, 0, "selection should be on row 0");
    assert_eq!(sel.end.1, 0, "selection should end on row 0");
}

#[test]
fn test_select_word() {
    let mut term = Terminal::new(80, 24);
    term.process(b"hello world");
    let result = term.select_word(6, 0, None);
    assert!(result.is_some(), "should find word at col 6");
}

#[test]
fn test_select_word_at_sets_selection() {
    let mut term = Terminal::new(80, 24);
    term.process(b"hello world");
    term.select_word_at(6, 0);
    let sel = term.get_selection();
    assert!(sel.is_some(), "select_word_at should set a selection");
}

#[test]
fn test_get_selection_initially_none() {
    let term = Terminal::new(80, 24);
    assert!(term.get_selection().is_none());
}

#[test]
fn test_select_semantic_region() {
    let mut term = Terminal::new(80, 24);
    term.process(b"(hello world)");
    let _result = term.select_semantic_region(1, 0, Some("()[]{}"));
    // Just verify it doesn't panic - result may be None or Some depending on implementation
}

// ─── Damage Regions ────────────────────────────────────────────────────────

#[test]
fn semantic_region_miss_leaves_the_selection_alone() {
    let mut term = Terminal::new(80, 24);
    term.process(b"call f(a) end");
    term.select_word_at(10, 0);
    let before = term.get_selection();
    assert!(before.is_some());
    // "(" wants its pair around the column; "" and "x" name no pair at all.
    for delimiters in ["()", "", "x"] {
        for col in [0, 5, 10] {
            assert_eq!(
                term.select_semantic_region(col, 0, Some(delimiters)),
                None,
                "col {col}, delimiters {delimiters:?}"
            );
        }
    }
    assert_eq!(term.get_selection(), before);
    assert_eq!(
        term.select_semantic_region(7, 0, Some("()")),
        Some("a".to_string())
    );
    assert_eq!(term.get_selection(), before);
    assert_eq!(
        term.select_semantic_region(0, 0, None),
        Some("call".to_string())
    );
    assert_ne!(term.get_selection(), before);
}

#[test]
fn test_add_and_poll_damage_region() {
    let mut term = Terminal::new(80, 24);
    term.add_damage_region(0, 0, 10, 5);
    let regions = term.poll_damage_regions();
    assert_eq!(regions.len(), 1);
    assert_eq!(regions[0].left, 0);
    assert_eq!(regions[0].top, 0);
    assert_eq!(regions[0].right, 10);
    assert_eq!(regions[0].bottom, 5);
}

#[test]
fn test_poll_damage_regions_clears_internal_state() {
    let mut term = Terminal::new(80, 24);
    term.add_damage_region(0, 0, 5, 5);
    let first = term.poll_damage_regions();
    assert_eq!(first.len(), 1);
    let second = term.poll_damage_regions();
    assert_eq!(second.len(), 0, "poll should clear regions");
}

#[test]
fn test_get_damage_regions_non_destructive() {
    let mut term = Terminal::new(80, 24);
    term.add_damage_region(1, 2, 3, 4);
    let first = term.get_damage_regions().to_vec();
    let second = term.get_damage_regions().to_vec();
    assert_eq!(
        first.len(),
        second.len(),
        "get_damage_regions should not clear"
    );
}

#[test]
fn test_clear_damage_regions() {
    let mut term = Terminal::new(80, 24);
    term.add_damage_region(0, 0, 10, 10);
    assert!(!term.get_damage_regions().is_empty());
    term.clear_damage_regions();
    assert!(term.get_damage_regions().is_empty());
}

#[test]
fn test_add_multiple_damage_regions() {
    let mut term = Terminal::new(80, 24);
    term.add_damage_region(0, 0, 5, 5);
    term.add_damage_region(10, 10, 20, 20);
    let regions = term.get_damage_regions();
    assert_eq!(regions.len(), 2);
}

#[test]
fn test_merge_damage_regions() {
    let mut term = Terminal::new(80, 24);
    term.add_damage_region(0, 0, 5, 5);
    term.add_damage_region(3, 3, 10, 10);
    term.merge_damage_regions();
    let regions = term.get_damage_regions();
    assert!(!regions.is_empty(), "merged regions should not be empty");
}

// ─── Rendering Hints ───────────────────────────────────────────────────────

#[test]
fn test_add_and_poll_rendering_hints() {
    use crate::terminal::screen::{
        AnimationHint, DamageRegion, RenderingHint, UpdatePriority, ZLayer,
    };
    let mut term = Terminal::new(80, 24);
    let hint = RenderingHint {
        damage: DamageRegion {
            left: 0,
            top: 0,
            right: 5,
            bottom: 5,
        },
        layer: ZLayer::Normal,
        animation: AnimationHint::None,
        priority: UpdatePriority::Normal,
    };
    term.add_rendering_hint(hint);
    let hints = term.poll_rendering_hints();
    assert_eq!(hints.len(), 1);
}

#[test]
fn test_poll_rendering_hints_clears() {
    use crate::terminal::screen::{
        AnimationHint, DamageRegion, RenderingHint, UpdatePriority, ZLayer,
    };
    let mut term = Terminal::new(80, 24);
    let hint = RenderingHint {
        damage: DamageRegion {
            left: 0,
            top: 0,
            right: 5,
            bottom: 5,
        },
        layer: ZLayer::Normal,
        animation: AnimationHint::None,
        priority: UpdatePriority::Normal,
    };
    term.add_rendering_hint(hint);
    let _ = term.poll_rendering_hints();
    let second = term.poll_rendering_hints();
    assert_eq!(second.len(), 0, "poll should clear hints");
}

#[test]
fn test_get_rendering_hints_non_destructive() {
    use crate::terminal::screen::{
        AnimationHint, DamageRegion, RenderingHint, UpdatePriority, ZLayer,
    };
    let mut term = Terminal::new(80, 24);
    let hint = RenderingHint {
        damage: DamageRegion {
            left: 0,
            top: 0,
            right: 1,
            bottom: 1,
        },
        layer: ZLayer::Overlay,
        animation: AnimationHint::Fade,
        priority: UpdatePriority::High,
    };
    term.add_rendering_hint(hint);
    let first = term.get_rendering_hints(false);
    let second = term.get_rendering_hints(false);
    assert_eq!(
        first.len(),
        second.len(),
        "get_rendering_hints should not clear"
    );
}

#[test]
fn test_clear_rendering_hints() {
    use crate::terminal::screen::{
        AnimationHint, DamageRegion, RenderingHint, UpdatePriority, ZLayer,
    };
    let mut term = Terminal::new(80, 24);
    let hint = RenderingHint {
        damage: DamageRegion {
            left: 0,
            top: 0,
            right: 5,
            bottom: 5,
        },
        layer: ZLayer::Normal,
        animation: AnimationHint::None,
        priority: UpdatePriority::Low,
    };
    term.add_rendering_hint(hint);
    term.clear_rendering_hints();
    assert!(term.get_rendering_hints(false).is_empty());
}

// ─── Text Extraction ───────────────────────────────────────────────────────

#[test]
fn test_get_word_at() {
    let mut term = Terminal::new(80, 24);
    term.process(b"hello world");
    let word = term.get_word_at(6, 0, None);
    assert_eq!(word, Some("world".to_string()));
}

#[test]
fn test_get_word_at_first_word() {
    let mut term = Terminal::new(80, 24);
    term.process(b"hello world");
    let word = term.get_word_at(0, 0, None);
    assert_eq!(word, Some("hello".to_string()));
}

#[test]
fn test_get_word_at_out_of_bounds_returns_none() {
    let mut term = Terminal::new(80, 24);
    term.process(b"hi");
    let word = term.get_word_at(1000, 0, None);
    assert!(word.is_none());
}

#[test]
fn test_get_word_at_wide_char_columns() {
    // 日本語 occupies display columns 0..6 (three 2-column chars), then
    // " word" at columns 6..11.
    let mut term = Terminal::new(80, 24);
    term.process("日本語 word".as_bytes());

    for col in [0usize, 2, 4] {
        assert_eq!(
            term.get_word_at(col, 0, None),
            Some("日本語".to_string()),
            "leading column {col} of a wide char"
        );
    }
}

#[test]
fn test_get_word_at_wide_char_spacer_column_resolves_to_char() {
    let mut term = Terminal::new(80, 24);
    term.process("日本語 word".as_bytes());

    // Columns 1/3/5 are the trailing spacer halves of 本 etc.; they must
    // resolve to the wide character they belong to, not to the next word.
    for col in [1usize, 3, 5] {
        assert_eq!(
            term.get_word_at(col, 0, None),
            Some("日本語".to_string()),
            "spacer column {col}"
        );
    }
}

#[test]
fn test_get_word_at_beyond_wide_char_run() {
    let mut term = Terminal::new(80, 24);
    term.process("日本語 word".as_bytes());

    assert_eq!(term.get_word_at(7, 0, None), Some("word".to_string()));
    // The space between is not a word character.
    assert_eq!(term.get_word_at(6, 0, None), None);
    // Past the text (all blank cells) is not a word either.
    assert_eq!(term.get_word_at(30, 0, None), None);
}

#[test]
fn test_get_word_at_emoji_zwj_line() {
    // 👨‍💻 is a single multi-char cell (technologist) covering columns 0..2.
    let mut term = Terminal::new(80, 24);
    term.process("👨‍💻 hi".as_bytes());

    // The word after the emoji must resolve without the column walk
    // counting the ZWJ sequence's string length instead of its cell width.
    assert_eq!(term.get_word_at(3, 0, None), Some("hi".to_string()));
    assert_eq!(term.get_word_at(4, 0, None), Some("hi".to_string()));
    // Emoji are not word characters (same as before the fix).
    assert_eq!(term.get_word_at(0, 0, None), None);
    assert_eq!(term.get_word_at(1, 0, None), None);
}

#[test]
fn test_get_word_at_combining_mark_stays_in_word() {
    // é is one cell: base 'e' + combining acute. Storage is verbatim
    // (PM-026): the word comes back decomposed, exactly as written.
    let mut term = Terminal::new(80, 24);
    term.process("cafe\u{0301} au".as_bytes());

    assert_eq!(
        term.get_word_at(3, 0, None),
        Some("cafe\u{0301}".to_string())
    );
}

#[test]
fn test_get_word_at_iterm2_default_word_chars() {
    // Default set is iTerm2's "/-+\~_.": hyphenated words stay one word.
    let mut term = Terminal::new(80, 24);
    term.process(b"foo-bar baz");

    assert_eq!(term.get_word_at(0, 0, None), Some("foo-bar".to_string()));
    // A custom set narrows the boundary back down.
    assert_eq!(term.get_word_at(0, 0, Some("_")), Some("foo".to_string()));
}

#[test]
fn test_select_word_wide_char_bounds_are_display_columns() {
    let mut term = Terminal::new(80, 24);
    term.process("日本語 word".as_bytes());

    let bounds = term.select_word(2, 0, None).expect("word at col 2");
    assert_eq!(bounds, ((0, 0), (6, 0)));

    let sel = term.get_selection().expect("selection set");
    assert_eq!(sel.start, (0, 0));
    assert_eq!(sel.end, (6, 0));
}

#[test]
fn test_get_paragraph_at_single_paragraph() {
    let mut term = Terminal::new(80, 24);
    term.process(b"line one\r\nline two");
    let para = term.get_paragraph_at(0);
    assert!(
        para.contains("line one"),
        "paragraph should contain 'line one', got: {:?}",
        para
    );
}

#[test]
fn test_join_wrapped_lines_no_wrap() {
    let mut term = Terminal::new(80, 24);
    term.process(b"short line");
    let joined = term.join_wrapped_lines(0);
    assert!(joined.is_some());
    let j = joined.unwrap();
    assert!(j.text.contains("short line"));
    assert_eq!(j.start_row, 0);
}

#[test]
fn test_get_line_context() {
    let mut term = Terminal::new(80, 24);
    term.process(b"line 0\r\nline 1\r\nline 2\r\nline 3");
    let ctx = term.get_line_context(2, 1, 1);
    assert_eq!(ctx.len(), 3, "should return 3 lines: before, target, after");
}

#[test]
fn test_get_logical_lines() {
    let mut term = Terminal::new(80, 24);
    term.process(b"hello\r\nworld");
    let lines = term.get_logical_lines();
    assert!(!lines.is_empty());
}

#[test]
fn test_get_line_unwrapped() {
    let mut term = Terminal::new(80, 24);
    term.process(b"test line");
    let line = term.get_line_unwrapped(0);
    assert!(line.is_some());
    assert!(line.unwrap().contains("test line"));
}

/// A prompt + echoed command that fill the row exactly reproduce bash's
/// accept-line workaround at the pending-wrap margin: one more space (which
/// soft-wraps the command row), CR, then a CUU/CUF/EL redraw of the last
/// glyph before the CRLF that starts the output row. Since the EL
/// wrap-flag fix (kanban 01a1f016, xterm ClearRight parity) the redraw's
/// ESC[K clears the row's wrapped flag, so the logical-lines capture
/// serves the command row and its output separately — QA-145's joined
/// shape is gone and whole-line equality works again for probes over
/// `content()`/capture-pane.
#[test]
fn exact_margin_command_output_serves_separately_in_logical_capture() {
    let mut term = Terminal::new(80, 24);
    let prompt = "aaaaaaaaaaaaaaaaaaaa:~$ "; // 24 columns
    let command = "echo AGENV=$PAR_MUX_ENV/$PAR_MUX_PANE_ID/$PAR_MUX_SOCKET"; // 56
    let mut bytes = Vec::new();
    bytes.extend_from_slice(prompt.as_bytes());
    bytes.extend_from_slice(command.as_bytes());
    // The space at the pending-wrap margin, then CR back — readline's trick.
    bytes.extend_from_slice(b" \r");
    // The redraw: up, right to the margin, erase the tail, reprint it, CRLF.
    bytes.extend_from_slice(b"\x1b[A");
    for _ in 0..80 {
        bytes.extend_from_slice(b"\x1b[C");
    }
    bytes.extend_from_slice(b"\x1b[KT\r\n");
    // The output overwrites the space the wrap left on the next row.
    bytes.extend_from_slice(b"\x1b[?2004l\r");
    let want = "AGENV=1/%0//tmp/par-mux-t/nestown-t";
    bytes.extend_from_slice(want.as_bytes());
    bytes.extend_from_slice(b"\r\n\x1b[?2004h");
    bytes.extend_from_slice(prompt.as_bytes());
    term.process(&bytes);

    let content = term.content();
    assert!(
        content
            .lines()
            .all(|l| !l.contains(&format!("$PAR_MUX_SOCKET{want}"))),
        "the command row no longer joins with its output: {content:?}"
    );
    assert!(
        content.lines().any(|l| l.trim() == want),
        "the bare output serves as its own whole line, so equality probes match: {content:?}"
    );
}

#[test]
fn test_is_line_start() {
    let term = Terminal::new(80, 24);
    assert!(term.is_line_start(0));
}

/// A wide character's spacer cell is a grid column, not a character: the
/// text readers must not turn it into a space, or an agent grepping
/// `capture-pane` output sees "A😀 B".
#[test]
fn content_and_exports_skip_wide_character_spacer_cells() {
    let mut term = Terminal::with_scrollback(40, 3, 100);
    let line = "A😀B\u{FF21}C中D";
    term.process(format!("{line}\r\n").as_bytes());
    assert_eq!(term.content().lines().next(), Some(line));
    assert_eq!(term.get_logical_lines()[0], line);
    assert_eq!(
        term.get_line_unwrapped(0).as_deref().map(str::trim_end),
        Some(line)
    );

    for _ in 0..4 {
        term.process(b"filler\r\n");
    }
    assert!(term.grid().scrollback_len() > 0);
    let plain = term.export_scrollback(crate::terminal::ExportFormat::Plain, None);
    assert!(
        plain.lines().any(|l| l.trim_end() == line),
        "plain scrollback: {plain:?}"
    );
    assert!(term.scrollback().iter().any(|l| l.trim_end() == line));
    assert!(term.export_text().lines().any(|l| l.trim_end() == line));
    assert!(term
        .text_export_snapshot()
        .export_text()
        .lines()
        .any(|l| l.trim_end() == line));
}

/// PM-016: a wide character that wrapped at the right margin leaves a pad
/// cell at the row's end; the logical-line join must not surface it as a
/// phantom space between the row's text and the continuation.
#[test]
fn the_logical_join_drops_the_wide_wrap_pad_cell() {
    let mut term = Terminal::with_scrollback(80, 5, 100);
    // 79 x's then a wide char: the wide char wraps, leaving a pad at 79.
    term.process(format!("{}中\r\nEND\r\n", "x".repeat(79)).as_bytes());
    assert_eq!(
        term.get_logical_lines()[0].chars().count(),
        80,
        "phantom pad space in the join: {:?}",
        term.get_logical_lines()[0]
    );
    assert_eq!(term.get_logical_lines()[0], format!("{}中", "x".repeat(79)));
}

/// PM-033: a narrowing reflow writes explicit blank cells into the kept
/// rows; the plain scrollback export trims them ("plain text trims them").
#[test]
fn plain_scrollback_export_trims_trailing_blanks() {
    let mut term = Terminal::with_scrollback(10, 4, 100);
    term.process(b"hello\r\n");
    term.process(b"push0\r\npush1\r\npush2\r\npush3\r\npush4\r\n");
    assert!(term.grid().scrollback_len() > 0);
    let plain = term.export_scrollback(crate::terminal::ExportFormat::Plain, None);
    for line in plain.lines() {
        assert_eq!(
            line.trim_end(),
            line,
            "untrimmed plain history row: {line:?}"
        );
    }
}

/// PM-032: a row the program never styled exports as plain text — no
/// SGR reset before or after a wide cluster on it.
#[test]
fn an_unstyled_row_exports_without_escape_bytes() {
    let mut term = Terminal::with_scrollback(20, 4, 10);
    term.process("中 plain\r\n".as_bytes());
    let styled = term.export_visible_screen_styled_lines();
    assert!(
        !styled.contains('\x1b'),
        "an unstyled row carries no escape bytes: {styled:?}"
    );
    assert!(styled.contains("中 plain"), "{styled:?}");
}

#[test]
fn a_blank_row_belongs_to_no_paragraph() {
    let mut term = Terminal::with_scrollback(20, 7, 0);
    term.process(b"\r\none\r\ntwo\r\n\r\nthree\r\nfour");
    assert_eq!(term.get_paragraph_at(3), "", "between two paragraphs");
    assert_eq!(term.get_paragraph_at(0), "", "at the top");
    assert_eq!(term.get_paragraph_at(7), "", "below the screen");
    let trimmed = |row| {
        term.get_paragraph_at(row)
            .lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert_eq!(trimmed(1), "one\ntwo");
    assert_eq!(trimmed(5), "three\nfour");
}

#[test]
fn test_hue_wraps_around_360_in_both_directions() {
    let near = |a: (u8, u8, u8), b: (u8, u8, u8)| {
        a.0.abs_diff(b.0) <= 1 && a.1.abs_diff(b.1) <= 1 && a.2.abs_diff(b.2) <= 1
    };
    for degrees in 0..=360 {
        let h = degrees as f32;
        let hsl = |h| hsl_to_rgb(ColorHSL { h, s: 0.6, l: 0.49 });
        let hsv = |h| hsv_to_rgb(ColorHSV { h, s: 0.75, v: 0.8 });
        for other in [h - 360.0, h + 360.0] {
            let (a, b) = (hsl(h), hsl(other));
            assert!(near(a, b), "HSL hue {h}: {a:?}, {other}: {b:?}");
            let (a, b) = (hsv(h), hsv(other));
            assert!(near(a, b), "HSV hue {h}: {a:?}, {other}: {b:?}");
        }
    }
}
