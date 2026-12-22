//! Dead border set reclamation (card 18): when the table is full, a command
//! that needs a new set sweeps the ids nothing references any more, compacts
//! the table, and retries; a refused command interns nothing.
//!
//! Driven through `Terminal::apply_cell_border` and `Terminal::process`,
//! reading cells off both grids. Fixtures reach into `t.borders.store` to
//! fill the table directly, as the exhaustion test in `cell_borders` does.

use std::time::Instant;

use crate::cell::Cell;
use crate::cell_borders::{
    BorderChange, BorderColor, BorderSegments, BorderSet, BorderStoreError, BorderStroke,
    CellBorderCommand, MAX_BORDER_SETS,
};
#[cfg(feature = "serde")]
use crate::terminal::replay_snapshot::TerminalSnapshot;
use crate::terminal::{BorderState, Terminal};

/// A centred `width`-wide stroke in `color`.
fn stroke(width: u8, color: BorderColor) -> BorderStroke {
    BorderStroke {
        width,
        color,
        centered: true,
        ..BorderStroke::EMPTY
    }
}

/// A set with every edge stroked in `color`: the pen needs its two wide
/// variants on top of itself, so committing it from an empty pen interns
/// three sets.
fn outline(color: u32) -> BorderSet {
    let mut set = BorderSet::EMPTY;
    set.set_stroke(BorderSegments::OUTLINE, stroke(16, BorderColor::Rgb(color)));
    set
}

/// A pen command giving every edge a centred stroke in `color`.
fn pen_outline(color: u32) -> CellBorderCommand {
    CellBorderCommand::Pen(BorderChange::Segments {
        mask: BorderSegments::OUTLINE,
        stroke: stroke(16, BorderColor::Rgb(color)),
    })
}

/// A set with only the horizontal edges stroked in `color`: no left or
/// right edge, so a wide character stores the set whole and the pen costs
/// one id.
fn horizontal(color: u32) -> BorderSet {
    let mut set = BorderSet::EMPTY;
    set.set_stroke(
        BorderSegments::HORIZONTAL,
        stroke(16, BorderColor::Rgb(color)),
    );
    set
}

/// A pen command giving the horizontal edges a centred stroke in `color`.
fn pen_horizontal(color: u32) -> CellBorderCommand {
    CellBorderCommand::Pen(BorderChange::Segments {
        mask: BorderSegments::HORIZONTAL,
        stroke: stroke(16, BorderColor::Rgb(color)),
    })
}

/// The `(base, spacer)` sets a wide character printed with `set` stores.
fn masked_pair(set: BorderSet) -> (BorderSet, BorderSet) {
    let [_, base, spacer] = BorderState::wide_variant_batch(set);
    (base, spacer)
}

fn apply(t: &mut Terminal, command: &CellBorderCommand) {
    t.apply_cell_border(command).expect("pen command applies");
}

fn pen_id(t: &Terminal) -> u32 {
    t.attrs.border_id
}

fn cell(t: &Terminal, col: usize, row: usize) -> &Cell {
    t.active_grid().get(col, row).expect("on screen")
}

fn id(t: &Terminal, col: usize, row: usize) -> u32 {
    t.active_grid()
        .get(col, row)
        .expect("on screen")
        .border_id()
}

/// The border id of a cell on the primary screen, whichever screen is active.
#[cfg(feature = "serde")]
fn primary_id(t: &Terminal, col: usize, row: usize) -> u32 {
    t.grid().get(col, row).expect("on screen").border_id()
}

/// Intern sets nothing references until the table is full. Their colours
/// sit at `0x10_00_00` and up, clear of every fixture below.
fn fill_with_dead_sets(t: &mut Terminal) {
    for index in t.border_store().len() as u32..MAX_BORDER_SETS {
        t.borders
            .store
            .intern(horizontal(0x10_00_00 + index))
            .expect("room until the table is full");
    }
    assert_eq!(t.border_store().len(), MAX_BORDER_SETS as usize);
}

/// A 200×328 terminal (65,600 cells) whose table holds
/// `MAX_BORDER_SETS - free` sets, each carried by one cell of the primary
/// screen in row-major order, with the pen empty. Every set is live.
fn full_of_live_sets(free: u32) -> Terminal {
    let live = MAX_BORDER_SETS - free;
    let mut t = Terminal::new(200, 328);
    for index in 0..live {
        let id = t.borders.store.intern(horizontal(index)).expect("room");
        t.grid
            .get_mut(index as usize % 200, index as usize / 200)
            .expect("on screen")
            .border_id = id;
    }
    assert_eq!(t.border_store().len(), live as usize);
    t
}

/// The `index`-th cell of a flood printed with `horizontal(index)` still
/// does: a non-zero id that reads as exactly that set.
fn assert_flooded_cell(t: &Terminal, cell: &Cell, index: u32) {
    assert_eq!(cell.c(), 'x');
    assert_ne!(cell.border_id(), 0, "frame {index} lost its border");
    assert_eq!(
        t.border_store().get(cell.border_id()),
        horizontal(index),
        "frame {index}"
    );
}

#[test]
fn a_refused_pen_command_interns_nothing() {
    // The command needs three new sets: the pen's and its two wide
    // variants. With room for two it is refused and the table is exactly
    // as it was: no pen set, no half-made pair.
    let mut t = full_of_live_sets(2);
    assert_eq!(
        t.apply_cell_border(&pen_outline(0xff_ffff)),
        Err(BorderStoreError::TableFull)
    );
    assert_eq!(
        t.border_store().len(),
        MAX_BORDER_SETS as usize - 2,
        "a refused command leaves no orphan behind"
    );
    assert_eq!(pen_id(&t), 0);

    // With room for all three it lands, and the pair is cached.
    let mut t = full_of_live_sets(3);
    apply(&mut t, &pen_outline(0xff_ffff));
    assert_eq!(t.border_store().len(), MAX_BORDER_SETS as usize);
    let (base, spacer) = t.pen_wide_pair();
    assert_ne!(base, spacer);
    assert_eq!(
        t.border_store().len(),
        MAX_BORDER_SETS as usize,
        "cached, not re-derived"
    );
}

/// Twice the cap in unique pens, one cell each, in a scrollback that
/// evicts: the table fills, is swept, fills again and is swept again.
#[test]
fn a_flood_past_the_cap_leaves_every_cell_on_its_own_set() {
    const COLS: usize = 20;
    const ROWS: usize = 5;
    // A whole number of rows, so every screen cell was printed: a row the
    // scroll creates is blanked with the pen (D5), which is not at issue.
    let total = (2 * MAX_BORDER_SETS as usize / COLS) * COLS;
    let mut t = Terminal::with_scrollback(COLS, ROWS, 1_000);
    for index in 0..total {
        t.borders.allow_sweep_now();
        t.apply_cell_border(&pen_horizontal(index as u32))
            .expect("the sweep keeps room coming");
        t.process(b"x");
    }
    let sweeps = t.border_sweeps();
    assert!(sweeps >= 2, "{sweeps} sweeps over twice the cap");

    // The k-th `x` sits on absolute line k / COLS. Lines scrolled off
    // before the scrollback's first one are gone; the rest still carry
    // their own set, on screen and in scrollback.
    let grid = t.grid();
    let scrolled = grid.total_lines_scrolled();
    let scrollback = grid.scrollback_len();
    assert_eq!(scrollback, 1_000, "the scrollback evicted");
    let mut checked = 0;
    for (index, line) in (scrolled - scrollback..).zip(0..scrollback) {
        for (col, cell) in grid.scrollback_line(line).unwrap().iter().enumerate() {
            assert_flooded_cell(&t, cell, (index * COLS + col) as u32);
            checked += 1;
        }
    }
    for row in 0..ROWS {
        for col in 0..COLS {
            let index = (scrolled + row) * COLS + col;
            assert_flooded_cell(&t, grid.get(col, row).unwrap(), index as u32);
            checked += 1;
        }
    }
    assert!(checked >= 20_000, "{checked} cells checked");
}

#[test]
fn ids_held_only_by_the_pen_or_the_saved_pen_survive_a_sweep() {
    let mut t = Terminal::new(8, 4);
    apply(&mut t, &pen_outline(1));
    t.process(b"\x1b7");
    apply(&mut t, &pen_outline(2));
    // No cell carries either set: the saved pen holds the first, the pen
    // the second, and the cache their pairs.
    assert_eq!(t.border_store().len(), 6);

    fill_with_dead_sets(&mut t);
    apply(&mut t, &pen_outline(3));
    assert_eq!(t.border_sweeps(), 1);
    let (base1, spacer1) = masked_pair(outline(1));
    let (base2, spacer2) = masked_pair(outline(2));
    let (base3, spacer3) = masked_pair(outline(3));
    assert_eq!(
        t.border_store().sets(),
        &[
            outline(1),
            base1,
            spacer1,
            outline(2),
            base2,
            spacer2,
            outline(3),
            base3,
            spacer3
        ],
        "both pens kept their three sets, in order"
    );
    let (base, spacer) = t.pen_wide_pair();
    assert_eq!(
        (t.border_store().get(base), t.border_store().get(spacer)),
        (base3, spacer3),
        "the new pen's pair is cached"
    );

    // DECRC brings the saved pen back with its pair.
    t.process(b"\x1b8");
    assert_eq!(t.border_pen(), outline(1));
    let (base, spacer) = t.pen_wide_pair();
    assert_eq!(
        (t.border_store().get(base), t.border_store().get(spacer)),
        (base1, spacer1),
        "the saved pen's cached pair survived too"
    );
}

#[test]
fn wide_pairs_survive_a_sweep_on_both_halves() {
    let mut t = Terminal::new(8, 4);
    apply(&mut t, &pen_outline(1));
    // One wide character, then a narrow cell carrying the pen itself.
    t.process("\u{4E2D}x".as_bytes());
    assert!(cell(&t, 1, 0).flags().wide_char_spacer());
    let (base_set, spacer_set) = masked_pair(outline(1));
    assert_ne!(base_set, spacer_set);

    // The pen still holds the set, and the third cell carries it: the
    // sweep keeps all of the pen's three sets.
    fill_with_dead_sets(&mut t);
    apply(&mut t, &pen_outline(2));
    assert_eq!(t.border_sweeps(), 1);
    assert_eq!(
        (
            t.border_store().get(id(&t, 0, 0)),
            t.border_store().get(id(&t, 1, 0)),
        ),
        (base_set, spacer_set),
        "both halves keep their own set"
    );
    assert_eq!(t.border_store().get(id(&t, 2, 0)), outline(1));
    // Back on the first pen, the cached pair is still the cells' pair.
    apply(&mut t, &pen_outline(1));
    let (base, spacer) = t.pen_wide_pair();
    assert_eq!((base, spacer), (id(&t, 0, 0), id(&t, 1, 0)));
    assert_eq!(
        (t.border_store().get(base), t.border_store().get(spacer)),
        (base_set, spacer_set)
    );

    // Now nothing but the cache holds the first pen: the pen moved on and
    // the narrow cell is erased with the new one. The next sweep drops
    // that entry; the two halves keep their sets through the cells.
    apply(&mut t, &pen_outline(2));
    t.process(b"\x1b[1;3H\x1b[X");
    assert_eq!(t.border_store().get(id(&t, 2, 0)), outline(2));
    fill_with_dead_sets(&mut t);
    // Moments after the first sweep: release the clock for the second.
    t.borders.allow_sweep_now();
    apply(&mut t, &pen_outline(3));
    assert_eq!(t.border_sweeps(), 2);
    assert!(
        !t.border_store().sets().contains(&outline(1)),
        "the cache alone keeps no set alive"
    );
    assert_eq!(
        (
            t.border_store().get(id(&t, 0, 0)),
            t.border_store().get(id(&t, 1, 0)),
        ),
        (base_set, spacer_set),
        "both halves keep their own set"
    );
}

/// A pen whose wide-character variants were never interned, as a snapshot
/// restore or a rectangle leaves it, meets a full table: printing a wide
/// character sweeps and stores the masked pair. The print path used to
/// intern the two variants one at a time, with no sweep, and keep whatever
/// landed.
#[test]
fn a_wide_print_on_a_full_table_sweeps_and_gets_the_masked_pair() {
    let mut t = Terminal::new(8, 4);
    let pen = t.borders.store.intern(outline(1)).expect("room");
    t.attrs.border_id = pen;
    assert_eq!(
        t.borders.cached_wide_variants(pen),
        None,
        "the pen has no pair yet"
    );
    fill_with_dead_sets(&mut t);

    t.process("\u{4E2D}".as_bytes());

    let (base_set, spacer_set) = masked_pair(outline(1));
    assert_eq!(
        (
            t.border_store().get(id(&t, 0, 0)),
            t.border_store().get(id(&t, 1, 0)),
        ),
        (base_set, spacer_set),
        "each half stores its own masked variant"
    );
    assert_eq!(t.border_sweeps(), 1, "the print swept the dead sets");
}

/// A pair the table cannot hold leaves no orphan behind, and its fallback
/// is not cached: the fallback used to stay forever, so a later print never
/// got the masked pair even once a sweep had made room.
#[test]
fn a_wide_print_that_cannot_intern_leaves_no_orphan_and_heals() {
    // Room for the pen and one more set; the pair needs two.
    let mut t = full_of_live_sets(2);
    let pen = t
        .borders
        .store
        .intern(outline(0xff_ff_ff))
        .expect("room for the pen");
    t.attrs.border_id = pen;
    assert_eq!(
        t.pen_wide_pair(),
        (pen, pen),
        "the fallback keeps the borders on both halves"
    );
    assert_eq!(
        t.border_store().len(),
        MAX_BORDER_SETS as usize - 1,
        "a refused pair interns nothing: no orphan base"
    );
    assert_eq!(
        t.borders.cached_wide_variants(pen),
        None,
        "the fallback is not cached"
    );

    // A full table of dead sets with the sweep refused by the clock: the
    // pair cannot be interned, so the fallback is used, and again not
    // cached.
    let mut t = Terminal::new(8, 4);
    let pen = t.borders.store.intern(outline(1)).expect("room");
    t.attrs.border_id = pen;
    fill_with_dead_sets(&mut t);
    t.borders.hold_sweep_clock();
    t.process("\u{4E2D}".as_bytes());
    assert_eq!((id(&t, 0, 0), id(&t, 1, 0)), (pen, pen));
    assert_eq!(
        t.borders.cached_wide_variants(pen),
        None,
        "the fallback is not cached"
    );

    // Once a sweep may run, the next wide character gets the masked pair.
    t.borders.allow_sweep_now();
    t.process("\u{65E5}".as_bytes());
    let (base_set, spacer_set) = masked_pair(outline(1));
    assert_eq!(
        (
            t.border_store().get(id(&t, 2, 0)),
            t.border_store().get(id(&t, 3, 0)),
        ),
        (base_set, spacer_set),
        "the print healed"
    );
    assert_eq!(t.border_sweeps(), 1);
}

#[test]
fn a_full_table_of_live_sets_refuses_and_keeps_its_borders() {
    let mut t = full_of_live_sets(0);
    assert_eq!(
        t.apply_cell_border(&pen_outline(0xff_ffff)),
        Err(BorderStoreError::TableFull)
    );
    assert_eq!(t.border_sweeps(), 1, "the sweep ran and found nothing dead");
    assert_eq!(pen_id(&t), 0);
    assert_eq!(t.border_store().len(), MAX_BORDER_SETS as usize);

    // A second try within the interval is refused without another sweep.
    // The clock is pinned so this holds however slowly the test runs.
    t.borders.hold_sweep_clock();
    assert_eq!(
        t.apply_cell_border(&pen_outline(0xff_ff_fe)),
        Err(BorderStoreError::TableFull)
    );
    assert_eq!(t.border_sweeps(), 1);

    // Existing sets keep working: a pen change that lands on one of them
    // is fine, and it prints.
    apply(&mut t, &pen_horizontal(7));
    assert_eq!(t.border_pen(), horizontal(7));
    t.process(b"\x1b[2;1Hx");
    for index in 0..MAX_BORDER_SETS as usize {
        let cell = t.grid().get(index % 200, index / 200).unwrap();
        let expected = if index == 200 {
            horizontal(7)
        } else {
            horizontal(index as u32)
        };
        assert_eq!(
            t.border_store().get(cell.border_id()),
            expected,
            "cell {index}"
        );
    }
}

#[test]
fn ordinary_printing_and_pen_changes_never_sweep() {
    let mut t = Terminal::with_scrollback(8, 4, 20);
    apply(&mut t, &pen_outline(1));
    t.process("ab\u{4E2D}\u{65E5}\r\n".as_bytes());
    t.process(b"\x1b7");
    for index in 0..50 {
        apply(&mut t, &pen_horizontal(index));
        t.process(format!("line {index}\r\n").as_bytes());
    }
    apply(&mut t, &pen_outline(3));
    t.process(b"\x1b[K\x1b[1J\x1b8");
    t.process(b"\x1b[?1049h\x1b[?1049l");
    t.resize(10, 4);
    assert_eq!(t.border_sweeps(), 0);
    assert!(t.border_store().len() < MAX_BORDER_SETS as usize);
}

#[test]
fn a_sweep_costs_the_pass_and_the_interval() {
    let mut t = Terminal::new(8, 4);
    apply(&mut t, &pen_outline(1));
    fill_with_dead_sets(&mut t);
    apply(&mut t, &pen_outline(2));
    assert_eq!(t.border_sweeps(), 1, "the first sweep of a pass is allowed");
    // Pin the clock, so the interval refusal below holds however slowly
    // the test runs; the pass flag alone decides the next refusal.
    t.borders.hold_sweep_clock();

    // Same pass: a second full table is refused without a sweep.
    fill_with_dead_sets(&mut t);
    assert_eq!(
        t.apply_cell_border(&pen_outline(3)),
        Err(BorderStoreError::TableFull)
    );
    assert_eq!(t.border_sweeps(), 1);
    assert_ne!(pen_id(&t), 0, "the first pen command landed");

    // A new pass, but the interval has not elapsed: still refused, and
    // the refusal interned nothing.
    t.process(b" ");
    assert_eq!(
        t.apply_cell_border(&pen_outline(3)),
        Err(BorderStoreError::TableFull)
    );
    assert_eq!(t.border_sweeps(), 1);
    assert_eq!(t.border_store().len(), MAX_BORDER_SETS as usize);

    // Once the clock allows, the same command lands. The first pen is
    // held by nothing but the cache now, so its three sets go.
    t.borders.allow_sweep_now();
    apply(&mut t, &pen_outline(3));
    assert_eq!(t.border_sweeps(), 2);
    let (base2, spacer2) = masked_pair(outline(2));
    let (base3, spacer3) = masked_pair(outline(3));
    assert_eq!(
        t.border_store().sets(),
        &[outline(2), base2, spacer2, outline(3), base3, spacer3]
    );
    assert_eq!(t.border_pen(), outline(3));
}

#[cfg(feature = "serde")]
#[test]
fn a_snapshot_taken_after_a_sweep_restores_to_the_same_sets() {
    let mut t = Terminal::with_scrollback(8, 4, 20);
    apply(&mut t, &pen_outline(1));
    t.process("\x1b7bor\u{4E2D}\u{65E5}der\r\n".as_bytes());
    for index in 0..3 {
        t.process(format!("l{index}\r\n").as_bytes());
    }
    apply(&mut t, &pen_outline(2));
    t.process(b"\x1b[1;3H\x1b[X");
    t.process(b"\x1b[?1049h");
    apply(&mut t, &pen_outline(3));
    t.process(b"\x1b[2;2H\x1b[X");
    t.process(b"\x1b[?1049l");
    fill_with_dead_sets(&mut t);
    apply(&mut t, &pen_outline(4));
    assert_eq!(t.border_sweeps(), 1);
    let sets: Vec<BorderSet> = t.border_store().sets().to_vec();
    assert!(sets.len() < 20, "{} sets after the sweep", sets.len());

    let snap: TerminalSnapshot = t.capture_snapshot();
    assert_eq!(snap.border_sets, sets);
    let mut revived = Terminal::new(8, 4);
    revived.restore_from_snapshot(snap);
    assert_eq!(revived.border_store().sets(), sets.as_slice());
    assert_eq!(revived.border_pen(), t.border_pen());
    assert_eq!(
        revived.saved_state[0].saved_border_id,
        t.saved_state[0].saved_border_id
    );

    // Every id resolves to the same set, on both grids and in scrollback.
    for row in 0..4 {
        for col in 0..8 {
            assert_eq!(primary_id(&revived, col, row), primary_id(&t, col, row));
            assert_eq!(
                revived.alt_grid().get(col, row).unwrap().border_id(),
                t.alt_grid().get(col, row).unwrap().border_id()
            );
        }
    }
    let scrollback = t.grid().scrollback_len();
    assert_eq!(revived.grid().scrollback_len(), scrollback);
    for line in 0..scrollback {
        let (got, want) = (
            revived.grid().scrollback_line(line).unwrap(),
            t.grid().scrollback_line(line).unwrap(),
        );
        for (got, want) in got.iter().zip(want) {
            assert_eq!(got.border_id(), want.border_id(), "scrollback line {line}");
        }
    }

    // The saved pen restores to the same set, and a wide character printed
    // with it finds the same pair as on the original. Mode 1049 saved the
    // second pen on entry to the alternate screen, so that is the one.
    t.process(b"\x1b8");
    revived.process(b"\x1b8");
    assert_eq!(t.border_pen(), outline(2));
    assert_eq!(revived.border_pen(), outline(2));
    t.process("\x1b[4;1H\u{4E2D}".as_bytes());
    revived.process("\x1b[4;1H\u{4E2D}".as_bytes());
    assert_eq!(
        (id(&revived, 0, 3), id(&revived, 1, 3)),
        (id(&t, 0, 3), id(&t, 1, 3))
    );
    assert_eq!(
        (
            revived.border_store().get(id(&revived, 0, 3)),
            revived.border_store().get(id(&revived, 1, 3)),
        ),
        masked_pair(outline(2))
    );
}

/// Timing only: run by hand with `--release --ignored`.
#[test]
#[ignore = "load-sensitive: a timing measurement over a 10,000-line scrollback; run by hand with --release --ignored"]
fn measure_one_sweep_on_a_10_000_line_scrollback() {
    const COLS: usize = 200;
    const ROWS: usize = 50;
    const LINES: usize = 10_050;
    let mut t = Terminal::with_scrollback(COLS, ROWS, 10_000);
    for line in 0..LINES {
        t.apply_cell_border(&pen_horizontal(line as u32))
            .expect("room");
        t.process(format!("line {line}\r\n").as_bytes());
    }
    assert_eq!(t.grid().scrollback_len(), 10_000);
    fill_with_dead_sets(&mut t);

    let start = Instant::now();
    t.apply_cell_border(&pen_horizontal(0xff_ffff))
        .expect("the sweep frees room");
    let sweep = start.elapsed();
    eprintln!(
        "one sweep: {sweep:?} over {} cells (10,000 scrollback lines + a {ROWS}x{COLS} screen), \
         {} live sets kept of {MAX_BORDER_SETS}",
        10_000 * COLS + ROWS * COLS,
        t.border_store().len()
    );
    assert_eq!(t.border_sweeps(), 1);
    // Spot-check that the remap left the cells on their own sets: the
    // oldest kept line and the top screen line.
    let scrolled = t.grid().total_lines_scrolled() as u32;
    let oldest = t.grid().scrollback_line(0).unwrap();
    assert_eq!(
        t.border_store().get(oldest[0].border_id()),
        horizontal(scrolled - 10_000),
        "the oldest kept line still carries its own set"
    );
    assert_eq!(
        t.border_store()
            .get(t.grid().get(0, 0).unwrap().border_id()),
        horizontal(scrolled)
    );
}
