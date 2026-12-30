//! Costs that program output must not be able to grow (x2-02, x2-03).

use crate::terminal::Terminal;
use std::time::{Duration, Instant};

/// Assert that the fastest `full` run stays under `limit` times the fastest
/// `base` run. The two are sampled in turn, and again after a miss: load on
/// the host disturbs some samples, a real slowdown is in all of them.
fn assert_within(limit: u32, base: impl Fn() -> Duration, full: impl Fn() -> Duration) {
    let (mut fastest_base, mut fastest_full) = (Duration::MAX, Duration::MAX);
    for sample in 1..=30 {
        fastest_base = fastest_base.min(base());
        fastest_full = fastest_full.min(full());
        if sample >= 3 && fastest_full < fastest_base * limit {
            return;
        }
    }
    panic!("{fastest_full:?} against {fastest_base:?}, limit {limit}x");
}

const CYCLE: &[u8] = b"\x1b]133;A\x07\x1b]133;B\x07\x1b]133;C\x07\x1b]133;D;0\x07";

#[test]
fn command_zones_are_capped_and_keep_the_newest() {
    let mut term = Terminal::with_scrollback(20, 5, 100);
    term.process(&CYCLE.repeat(100));
    assert_eq!(
        term.get_zones().len(),
        300,
        "nothing is dropped below the cap"
    );
    term.process(&CYCLE.repeat(5_000));
    let zones = term.get_zones();
    assert!((9_000..=10_000).contains(&zones.len()), "{}", zones.len());
    assert_eq!(zones.last().unwrap().id, 3 * 5_100 - 1);
    assert!(zones.windows(2).all(|w| w[0].id + 1 == w[1].id));
}

#[test]
fn zones_still_leave_with_their_scrollback_lines() {
    let mut term = Terminal::with_scrollback(20, 5, 10);
    term.process(&[CYCLE, b"out\r\n"].concat().repeat(8));
    let before = term.get_zones().len();
    // Each further line drops the oldest one, and the zones on it.
    term.process(&b"\n".repeat(8));
    assert!(term.get_zones().len() < before);
    term.process(&b"\n".repeat(100));
    assert!(term.get_zones().is_empty());
}

#[test]
fn scrolling_does_not_slow_down_with_the_zone_count() {
    let time = |zones: usize| {
        let mut term = Terminal::with_scrollback(20, 5, 1_000);
        term.process(&b"\n".repeat(1_100));
        term.process(&CYCLE.repeat(zones));
        let start = Instant::now();
        // Short of the scrollback depth: no zone leaves.
        term.process(&b"\n".repeat(900));
        start.elapsed()
    };
    assert_within(4, || time(0), || time(3_000));
}

#[test]
fn a_reset_of_a_large_blank_screen_does_not_rebuild_it() {
    let builds = || {
        let start = Instant::now();
        for _ in 0..5 {
            std::hint::black_box(Terminal::with_scrollback(1000, 500, 100));
        }
        start.elapsed()
    };
    let resets = || {
        let mut term = Terminal::with_scrollback(1000, 500, 100);
        let start = Instant::now();
        term.process(&b"\x1bc".repeat(20));
        start.elapsed()
    };
    // Twenty resets cost less than five builds.
    assert_within(1, builds, resets);
}

#[test]
fn clearing_a_large_blank_screen_does_not_rewrite_it() {
    let builds = || {
        let start = Instant::now();
        for _ in 0..5 {
            std::hint::black_box(Terminal::with_scrollback(1000, 500, 100));
        }
        start.elapsed()
    };
    let clears = || {
        let mut term = Terminal::with_scrollback(1000, 500, 100);
        let start = Instant::now();
        term.process(&b"\x1b[2J".repeat(400));
        start.elapsed()
    };
    // Four hundred clears cost less than five builds.
    assert_within(1, builds, clears);
}

#[test]
fn a_clear_leaves_default_cells_behind_any_text() {
    let mut term = Terminal::with_scrollback(30, 6, 20);
    term.set_cell_borders(true);
    term.process(b"\x1b[41mcoloured\x1b[0m\r\n");
    term.process(
        b"\x1b[2;1H\x1bP$cell-border;pen;top=1\x1b\\bordered\x1bP$cell-border;reset\x1b\\",
    );
    term.process("\x1b[3;27H\u{4e16}\u{754c}\x1b[6;30Hz".as_bytes());
    term.process(b"\x1b[4;1H\x1b[44m\x1b[K\x1b[0m\x1b[2J");
    let fresh = Terminal::with_scrollback(30, 6, 20);
    for row in 0..6 {
        assert_eq!(term.grid.row(row), fresh.grid.row(row), "row {row}");
    }
}

#[test]
fn a_sixel_repeat_past_the_image_width_costs_what_it_draws() {
    let time = |repeat: &[u8]| {
        let data = [&b"\x1bPq#1"[..], &repeat.repeat(2_000), b"\x1b\\"].concat();
        let mut term = Terminal::new(80, 24);
        let start = Instant::now();
        term.process(&data);
        start.elapsed()
    };
    assert_within(3, || time(b"!1024~$"), || time(b"!10000~$"));
}

#[test]
fn a_reset_leaves_the_grids_as_new() {
    let mut term = Terminal::with_scrollback(30, 6, 20);
    term.process(&b"\x1b[41mtext that wraps around the thirty columns\r\n".repeat(20));
    term.process(&[CYCLE, b"\x1b#8\x1b[2;3r\x1b[?1049h\x1b#8"].concat());
    term.process(b"\x1bc");
    let fresh = Terminal::with_scrollback(30, 6, 20);
    for (used, new) in [(&term.grid, &fresh.grid), (&term.alt_grid, &fresh.alt_grid)] {
        for row in 0..6 {
            assert_eq!(used.row(row), new.row(row), "row {row}");
            assert!(!used.is_line_wrapped(row));
        }
        assert_eq!(used.scrollback_len(), 0);
        assert_eq!(used.total_lines_scrolled(), 0);
        assert!(used.zones().is_empty());
        assert_eq!(used.max_scrollback(), new.max_scrollback());
    }
    // And the scrollback still works.
    term.process(&b"line\r\n".repeat(40));
    assert_eq!(term.grid.scrollback_len(), 20);
}

#[test]
fn zones_out_of_row_order_do_not_slow_scrolling() {
    let time = |zones: usize| {
        let mut term = Terminal::with_scrollback(20, 5, 1_000);
        term.process(&b"\n".repeat(1_100));
        // Each cycle starts above the one before it.
        let pair = [b"\x1b[5;1H".as_slice(), CYCLE, b"\x1b[1;1H", CYCLE].concat();
        term.process(&pair.repeat(zones / 2));
        term.process(b"\x1b[5;1H");
        let start = Instant::now();
        term.process(&b"\n".repeat(900));
        start.elapsed()
    };
    assert_within(4, || time(0), || time(3_000));
}

#[test]
fn a_zone_straddling_the_eviction_floor_does_not_slow_scrolling() {
    let time = |zones: usize| {
        let mut term = Terminal::with_scrollback(20, 5, 1_200);
        // One long output zone, then many short ones below it.
        term.process(b"\x1b]133;C\x07");
        term.process(&b"\n".repeat(1_100));
        term.process(b"\x1b]133;D;0\x07\r\n");
        term.process(&CYCLE.repeat(zones));
        term.process(&b"\n".repeat(100));
        let start = Instant::now();
        // The floor advances through the long zone.
        term.process(&b"\n".repeat(900));
        start.elapsed()
    };
    assert_within(4, || time(0), || time(3_000));
}

#[test]
fn distinct_kitty_image_ids_do_not_cost_a_recount_each() {
    let time = |distinct: bool| {
        let mut data = Vec::new();
        for i in 1..=3_000 {
            let id = if distinct { i } else { 1 };
            data.extend_from_slice(
                format!("\x1b[H\x1b_Ga=T,q=2,i={id},p=1,f=32,s=1,v=1;/////w==\x1b\\").as_bytes(),
            );
        }
        let mut term = Terminal::new(80, 24);
        let start = Instant::now();
        term.process(&data);
        start.elapsed()
    };
    assert_within(15, || time(false), || time(true));
}

/// Decode allowance left after `data` was decoded, or refused, from a budget
/// holding `MAX_IMAGE_PIXELS`.
fn allowance_after(data: &[u8]) -> usize {
    let budget = crate::graphics::OutputMemoryBudget::new(1 << 20);
    let _ = crate::graphics::decode_bounded_rgba(data, Some(&budget));
    budget.spend_pixels(usize::MAX).unwrap_err()
}

#[test]
fn a_jpeg_pays_for_its_scans() {
    let mut jpeg = std::io::Cursor::new(Vec::new());
    image::GrayImage::new(64, 64)
        .write_to(&mut jpeg, image::ImageFormat::Jpeg)
        .unwrap();
    let jpeg = jpeg.into_inner();
    let once = crate::graphics::MAX_IMAGE_PIXELS - 64 * 64;
    assert_eq!(allowance_after(&jpeg), once);
    // Markers past the end of the image: counted before the decode.
    let with_scans = |more: usize| [jpeg.clone(), [0xff, 0xda].repeat(more)].concat();
    // An ordinary progressive JPEG has about ten scans.
    assert_eq!(allowance_after(&with_scans(9)), once);
    assert_eq!(
        allowance_after(&with_scans(89)),
        crate::graphics::MAX_IMAGE_PIXELS - 3 * 64 * 64
    );
}

#[test]
fn grey_images_decode_to_the_bytes_of_to_rgba8() {
    use image::{DynamicImage, ImageBuffer, Luma, LumaA};
    // Every 16 bit value, so that the rounding to 8 bits is pinned.
    let wide = |x: u32, y: u32| (y * 256 + x) as u16;
    let narrow = |x: u32, y: u32| (x + y) as u8;
    for image in [
        DynamicImage::ImageLuma8(ImageBuffer::from_fn(256, 256, |x, y| Luma([narrow(x, y)]))),
        DynamicImage::ImageLumaA8(ImageBuffer::from_fn(256, 256, |x, y| {
            LumaA([narrow(x, y), x as u8])
        })),
        DynamicImage::ImageLuma16(ImageBuffer::from_fn(256, 256, |x, y| Luma([wide(x, y)]))),
        DynamicImage::ImageLumaA16(ImageBuffer::from_fn(256, 256, |x, y| {
            LumaA([wide(x, y), wide(y, x)])
        })),
    ] {
        let mut png = std::io::Cursor::new(Vec::new());
        image.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let png = png.into_inner();
        assert_eq!(
            image::load_from_memory(&png).unwrap().color(),
            image.color()
        );
        let decoded = crate::graphics::decode_bounded_rgba(&png, None).unwrap();
        assert!(decoded == image.to_rgba8(), "{:?}", image.color());
    }
}
