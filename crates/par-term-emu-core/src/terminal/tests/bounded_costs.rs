//! Costs that program output must not be able to grow (x2-02, x2-03).

use crate::terminal::Terminal;
use std::time::Instant;

/// The fastest of three runs, which a loaded host disturbs least.
fn best(run: impl Fn() -> std::time::Duration) -> std::time::Duration {
    (0..3).map(|_| run()).min().unwrap()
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
    let (none, full) = (best(|| time(0)), best(|| time(3_000)));
    assert!(full < none * 4, "{full:?} against {none:?}");
}

#[test]
fn a_reset_of_a_large_blank_screen_does_not_rebuild_it() {
    let start = Instant::now();
    for _ in 0..20 {
        std::hint::black_box(Terminal::with_scrollback(1000, 500, 100));
    }
    let builds = start.elapsed();
    let mut term = Terminal::with_scrollback(1000, 500, 100);
    let start = Instant::now();
    term.process(&b"\x1bc".repeat(20));
    let resets = start.elapsed();
    assert!(resets * 4 < builds, "{resets:?} against {builds:?}");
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
    let (none, full) = (best(|| time(0)), best(|| time(3_000)));
    assert!(full < none * 4, "{full:?} against {none:?}");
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
    let (none, full) = (best(|| time(0)), best(|| time(3_000)));
    assert!(full < none * 4, "{full:?} against {none:?}");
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
    let (same, distinct) = (best(|| time(false)), best(|| time(true)));
    assert!(distinct < same * 15, "{distinct:?} against {same:?}");
}
