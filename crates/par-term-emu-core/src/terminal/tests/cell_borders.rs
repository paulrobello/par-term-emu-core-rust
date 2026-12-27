//! Cell border pen (card 2) and wire protocol (card 4): the pen reaches
//! every cell the terminal writes or blanks, `DCS 1 + b` commands reach the
//! pen and the screen once enabled, and nothing changes while the switches
//! are off and the pen is empty.
//!
//! Everything is driven through `Terminal::process` and
//! `Terminal::apply_cell_border`, reading cells off the active grid. The
//! tests named after the reference implementation's `stream_terminal.zig`
//! cases are ports; its rectangle `set` is replaced by an ECH with the pen
//! in the pen tests, because the pen tests pin the pen alone.

use crate::cell::Cell;
use crate::cell_borders::{
    BorderChange, BorderColor, BorderJoints, BorderSegments, BorderSet, BorderStoreError,
    BorderStroke, BorderStyle, CellBorderCommand, CellBorderFeatures, MAX_BORDER_SETS,
    MAX_CELL_BORDER_PAYLOAD_BYTES,
};
use crate::color::{Color, NamedColor};
#[cfg(feature = "serde")]
use crate::terminal::replay_snapshot::TerminalSnapshot;
use crate::terminal::Terminal;

const RIGHT_JOINS: BorderJoints =
    BorderJoints::CORNER_TOP_RIGHT.union(BorderJoints::CORNER_BOTTOM_RIGHT);
const LEFT_JOINS: BorderJoints =
    BorderJoints::CORNER_TOP_LEFT.union(BorderJoints::CORNER_BOTTOM_LEFT);

fn outline(width: u8) -> BorderStroke {
    BorderStroke {
        width,
        centered: true,
        ..BorderStroke::EMPTY
    }
}

/// A pen change giving `mask` a centred `width`-wide stroke.
fn pen_segments(mask: BorderSegments, width: u8) -> CellBorderCommand {
    CellBorderCommand::Pen(BorderChange::Segments {
        mask,
        stroke: outline(width),
    })
}

/// A pen change rounding (`round`) or squaring `mask`.
fn pen_joints(mask: BorderJoints, round: bool) -> CellBorderCommand {
    CellBorderCommand::Pen(BorderChange::Joints {
        mask,
        round,
        outside: None,
        radius: None,
    })
}

fn apply(term: &mut Terminal, command: CellBorderCommand) {
    term.apply_cell_border(&command)
        .expect("pen command applies");
}

fn pen_id(term: &Terminal) -> u32 {
    term.attrs.border_id
}

fn cell(term: &Terminal, col: usize, row: usize) -> &Cell {
    term.active_grid().get(col, row).expect("on screen")
}

fn id(term: &Terminal, col: usize, row: usize) -> u32 {
    cell(term, col, row).border_id()
}

/// The border id of a cell on the primary screen, whichever screen is active.
fn primary_id(term: &Terminal, col: usize, row: usize) -> u32 {
    term.grid().get(col, row).expect("on screen").border_id()
}

fn blank_row(pen: u32, cols: usize) -> Vec<(char, u32)> {
    vec![(' ', pen); cols]
}

fn assert_row(term: &Terminal, row: usize, expected: &[(char, u32)]) {
    let got: Vec<(char, u32)> = (0..term.size().0)
        .map(|col| (cell(term, col, row).c(), id(term, col, row)))
        .collect();
    assert_eq!(got, expected, "row {row}");
}

/// An 8×4 screen reading `abcdefgh` / `ijklmnop` / `qrstuvwx` / `yzabcdef`.
fn lettered() -> Terminal {
    let mut term = Terminal::new(8, 4);
    for row in 0..4u32 {
        if row > 0 {
            term.process(b"\r\n");
        }
        let line: String = (0..8u32)
            .map(|col| (b'a' + ((row * 8 + col) % 26) as u8) as char)
            .collect();
        term.process(line.as_bytes());
    }
    term
}

const ABCDEFGH: [(char, u32); 8] = [
    ('a', 0),
    ('b', 0),
    ('c', 0),
    ('d', 0),
    ('e', 0),
    ('f', 0),
    ('g', 0),
    ('h', 0),
];
const IJKLMNOP: [(char, u32); 8] = [
    ('i', 0),
    ('j', 0),
    ('k', 0),
    ('l', 0),
    ('m', 0),
    ('n', 0),
    ('o', 0),
    ('p', 0),
];
const QRSTUVWX: [(char, u32); 8] = [
    ('q', 0),
    ('r', 0),
    ('s', 0),
    ('t', 0),
    ('u', 0),
    ('v', 0),
    ('w', 0),
    ('x', 0),
];
const YZABCDEF: [(char, u32); 8] = [
    ('y', 0),
    ('z', 0),
    ('a', 0),
    ('b', 0),
    ('c', 0),
    ('d', 0),
    ('e', 0),
    ('f', 0),
];

fn assert_blank_with_pen(term: &Terminal, col: usize, row: usize, pen: u32) {
    let c = cell(term, col, row);
    assert_eq!(c.c(), ' ', "({col},{row}) character");
    assert_eq!(c.border_id(), pen, "({col},{row}) border");
}

// ─── Ported from the reference implementation ─────────────────────────────

#[test]
fn borders_pen_applies_to_printed_and_erased_cells() {
    let mut t = Terminal::new(8, 4);

    // Print with a pen; the cursor moves as usual and the pen sticks.
    apply(
        &mut t,
        CellBorderCommand::Pen(BorderChange::Segments {
            mask: BorderSegments::BOTTOM,
            stroke: BorderStroke {
                width: 16,
                color: BorderColor::Palette(2),
                centered: true,
                above: true,
                style: BorderStyle::Double,
                priority: 0,
            },
        }),
    );
    let pen = pen_id(&t);
    assert_ne!(pen, 0);
    t.process(b"ab");
    assert_eq!(id(&t, 0, 0), pen);
    assert_eq!(id(&t, 1, 0), pen);
    assert_eq!(id(&t, 2, 0), 0);
    assert_eq!((t.cursor().col, t.cursor().row), (2, 0));
    let set = t.border_store().get(pen);
    let bottom = set.stroke(BorderSegments::BOTTOM_LEFT);
    assert_eq!(bottom.color, BorderColor::Palette(2));
    assert_eq!(bottom.style, BorderStyle::Double);
    assert!(bottom.centered);
    assert!(bottom.above);
    assert_eq!(set.stroke(BorderSegments::TOP_LEFT).width, 0);

    // Erase applies the pen to erased cells.
    t.process(b"\x1b[2;1H\x1b[3X");
    assert_blank_with_pen(&t, 0, 1, pen);
    assert_blank_with_pen(&t, 2, 1, pen);
    assert_eq!(id(&t, 3, 1), 0);

    // DECSC saves the pen; SGR 0 clears it; DECRC restores it.
    t.process(b"\x1b7\x1b[0m");
    assert_eq!(pen_id(&t), 0);
    t.process(b"\x1b[3;1Hz");
    assert_eq!(id(&t, 0, 2), 0);
    assert_eq!(cell(&t, 0, 2).c(), 'z');
    t.process(b"\x1b8");
    assert_eq!(pen_id(&t), pen);

    // Other SGRs keep the pen; clearing every segment empties it.
    t.process(b"\x1b[1;31m");
    assert_eq!(pen_id(&t), pen);
    apply(&mut t, pen_segments(BorderSegments::ALL, 0));
    assert_eq!(pen_id(&t), 0);

    // Erasing with an empty pen clears borders; untouched cells keep theirs.
    t.process(b"\x1b[1;1H\x1b[K");
    assert_eq!(id(&t, 0, 0), 0);
    assert_eq!(id(&t, 0, 1), pen);

    // Joints ride in the pen and reach printed cells; the stroke style is kept.
    apply(
        &mut t,
        CellBorderCommand::Pen(BorderChange::Segments {
            mask: BorderSegments::TOP,
            stroke: BorderStroke {
                width: 16,
                above: true,
                style: BorderStyle::Dashed,
                ..BorderStroke::EMPTY
            },
        }),
    );
    apply(&mut t, pen_joints(BorderJoints::CORNERS, true));
    let rounded = pen_id(&t);
    assert_eq!(t.border_store().get(rounded).joints, BorderJoints::CORNERS);
    assert_eq!(
        t.border_store()
            .get(rounded)
            .stroke(BorderSegments::TOP_LEFT)
            .style,
        BorderStyle::Dashed
    );
    t.process(b"\x1b[4;1Hx");
    assert_eq!(id(&t, 0, 3), rounded);
    apply(
        &mut t,
        pen_joints(BorderJoints::from_bits_truncate(5), false),
    );
    assert_eq!(t.border_store().get(pen_id(&t)).joints.bits(), 10);
}

#[test]
fn borders_follow_scrolling_and_blank_cells_survive_reflow() {
    let mut t = Terminal::new(8, 4);
    apply(&mut t, pen_segments(BorderSegments::OUTLINE, 16));
    let pen = pen_id(&t);
    // A bordered blank cell at (2, 1), through an erase with the pen.
    t.process(b"\x1b[2;3H\x1b[X\x1b[0m");
    assert_eq!(id(&t, 2, 1), pen);
    assert!(!cell(&t, 2, 1).is_empty());

    t.process(b"\x1b[4;1H\n");
    assert_eq!(id(&t, 2, 0), pen);
    assert_eq!(id(&t, 2, 1), 0);

    t.resize(10, 4);
    assert_eq!(id(&t, 2, 0), pen);
    assert_eq!(id(&t, 3, 0), 0, "resize padding never takes the pen");

    // Primary and alternate screens have separate borders.
    t.process(b"\x1b[?1049h");
    assert_eq!(id(&t, 2, 0), 0);
    t.process(b"\x1b[?1049l");
    assert_eq!(id(&t, 2, 0), pen);

    t.process(b"\x1b[2J");
    assert_eq!(id(&t, 2, 0), 0);
}

// ─── Erases ────────────────────────────────────────────────────────────────

#[test]
fn line_and_display_erases_give_erased_cells_the_pen() {
    // EL 0 from column 2 of row 1.
    let mut t = lettered();
    apply(&mut t, pen_segments(BorderSegments::OUTLINE, 16));
    let p = pen_id(&t);
    t.process(b"\x1b[2;3H\x1b[K");
    let mut expected = IJKLMNOP[..2].to_vec();
    expected.extend(blank_row(p, 6));
    assert_row(&t, 1, &expected);
    assert_row(&t, 0, &ABCDEFGH);

    // EL 1 through column 2 of row 2.
    let mut t = lettered();
    apply(&mut t, pen_segments(BorderSegments::OUTLINE, 16));
    let p = pen_id(&t);
    t.process(b"\x1b[3;3H\x1b[1K");
    let mut expected = blank_row(p, 3);
    expected.extend(QRSTUVWX[3..].iter().copied());
    assert_row(&t, 2, &expected);

    // EL 2 of row 3.
    let mut t = lettered();
    apply(&mut t, pen_segments(BorderSegments::OUTLINE, 16));
    let p = pen_id(&t);
    t.process(b"\x1b[4;1H\x1b[2K");
    assert_row(&t, 3, &blank_row(p, 8));
    assert_row(&t, 2, &QRSTUVWX);

    // ED 0 from (4, 0).
    let mut t = lettered();
    apply(&mut t, pen_segments(BorderSegments::OUTLINE, 16));
    let p = pen_id(&t);
    t.process(b"\x1b[1;5H\x1b[J");
    let mut expected = ABCDEFGH[..4].to_vec();
    expected.extend(blank_row(p, 4));
    assert_row(&t, 0, &expected);
    assert_row(&t, 1, &blank_row(p, 8));
    assert_row(&t, 3, &blank_row(p, 8));

    // ED 1 through (4, 0).
    let mut t = lettered();
    apply(&mut t, pen_segments(BorderSegments::OUTLINE, 16));
    let p = pen_id(&t);
    t.process(b"\x1b[1;5H\x1b[1J");
    let mut expected = blank_row(p, 5);
    expected.extend(ABCDEFGH[5..].iter().copied());
    assert_row(&t, 0, &expected);
    assert_row(&t, 1, &IJKLMNOP);

    // ED 2.
    let mut t = lettered();
    apply(&mut t, pen_segments(BorderSegments::OUTLINE, 16));
    let p = pen_id(&t);
    t.process(b"\x1b[2J");
    for row in 0..4 {
        assert_row(&t, row, &blank_row(p, 8));
    }
}

#[test]
fn selective_erases_give_unprotected_cells_the_pen_and_spare_protected_ones() {
    // DECSEL 2 on a row whose first cell is DECSCA-protected.
    let mut t = Terminal::new(8, 4);
    t.process(b"\x1b[1\"qg\x1b[0\"qxxxxxxx");
    apply(&mut t, pen_segments(BorderSegments::OUTLINE, 16));
    let p = pen_id(&t);
    t.process(b"\x1b[1;1H\x1b[?2K");
    let mut expected = vec![('g', 0)];
    expected.extend(blank_row(p, 7));
    assert_row(&t, 0, &expected);
    assert!(cell(&t, 0, 0).flags().guarded());

    // DECSED 2 spares the protected cells and erases the rest.
    let mut t = Terminal::new(8, 4);
    t.process(b"\x1b[1\"qg\x1b[0\"qxxxxxxx\r\nyyyyyyyy\r\n\x1b[1\"qk\x1b[0\"qzzzzzzz\r\nwwwwwwww");
    apply(&mut t, pen_segments(BorderSegments::OUTLINE, 16));
    let p = pen_id(&t);
    t.process(b"\x1b[?2J");
    let mut expected = vec![('g', 0)];
    expected.extend(blank_row(p, 7));
    assert_row(&t, 0, &expected);
    assert_row(&t, 1, &blank_row(p, 8));
    let mut expected = vec![('k', 0)];
    expected.extend(blank_row(p, 7));
    assert_row(&t, 2, &expected);
    assert_row(&t, 3, &blank_row(p, 8));
}

#[test]
fn a_wide_pair_cut_by_an_erase_blanks_the_outside_half_with_the_pen() {
    // EL 0 from the spacer: the base just outside the span is blanked.
    let mut t = Terminal::new(8, 4);
    t.process("ab\u{4E2D}cd".as_bytes());
    apply(&mut t, pen_segments(BorderSegments::OUTLINE, 16));
    let p = pen_id(&t);
    t.process(b"\x1b[1;4H\x1b[K");
    let mut expected = vec![('a', 0), ('b', 0)];
    expected.extend(blank_row(p, 6));
    assert_row(&t, 0, &expected);
    assert!(!cell(&t, 2, 0).flags().wide_char());

    // EL 1 through the base: the spacer just outside the span is blanked.
    let mut t = Terminal::new(8, 4);
    t.process("ab\u{4E2D}cd".as_bytes());
    apply(&mut t, pen_segments(BorderSegments::OUTLINE, 16));
    let p = pen_id(&t);
    t.process(b"\x1b[1;3H\x1b[1K");
    assert_row(
        &t,
        0,
        &[
            (' ', p),
            (' ', p),
            (' ', p),
            (' ', p),
            ('c', 0),
            ('d', 0),
            (' ', 0),
            (' ', 0),
        ],
    );
    assert!(!cell(&t, 3, 0).flags().wide_char_spacer());
}

#[test]
fn decsera_gives_erased_cells_the_pen() {
    let mut t = Terminal::new(8, 4);
    t.process(b"\x1b[1\"qa\x1b[0\"qbcdefgh");
    apply(&mut t, pen_segments(BorderSegments::OUTLINE, 16));
    let p = pen_id(&t);
    t.process(b"\x1b[1;2;1;4${");
    let mut expected = vec![('a', 0)];
    expected.extend(blank_row(p, 3));
    expected.extend(ABCDEFGH[4..].iter().copied());
    assert_row(&t, 0, &expected);
}

// ─── Character and line edits, scrolling ───────────────────────────────────

/// Give the pen a non-default background, then the outline: the cells edits
/// and scrolls blank take both.
fn red_pen(term: &mut Terminal) -> u32 {
    term.process(b"\x1b[41m");
    apply(term, pen_segments(BorderSegments::OUTLINE, 16));
    assert_eq!(term.attrs.bg, Color::Named(NamedColor::Red));
    pen_id(term)
}

#[test]
fn edits_and_scrolls_give_new_cells_only_the_pen_and_move_the_rest_untouched() {
    // ICH 2 at (2, 0): two pen blanks, `cdef` shifted right, `gh` pushed off.
    let mut t = lettered();
    let p = red_pen(&mut t);
    t.process(b"\x1b[1;3H\x1b[2@");
    let mut expected = ABCDEFGH[..2].to_vec();
    expected.extend(blank_row(p, 2));
    expected.extend(ABCDEFGH[2..6].iter().copied());
    assert_row(&t, 0, &expected);
    assert_blank_with_pen(&t, 2, 0, p);
    assert_eq!(cell(&t, 2, 0).bg(), Color::Named(NamedColor::Red));

    // DCH 2 at (2, 0): `efgh` shifted left, two pen blanks at the end.
    let mut t = lettered();
    let p = red_pen(&mut t);
    t.process(b"\x1b[1;3H\x1b[2P");
    let mut expected = ABCDEFGH[..2].to_vec();
    expected.extend(ABCDEFGH[4..].iter().copied());
    expected.extend(blank_row(p, 2));
    assert_row(&t, 0, &expected);

    // IL 2 at row 1: two pen lines, the old rows 1-2 below, row 3 gone.
    let mut t = lettered();
    let p = red_pen(&mut t);
    t.process(b"\x1b[2;1H\x1b[2L");
    assert_row(&t, 0, &ABCDEFGH);
    assert_row(&t, 1, &blank_row(p, 8));
    assert_row(&t, 2, &blank_row(p, 8));
    assert_row(&t, 3, &IJKLMNOP);
    assert_eq!(cell(&t, 0, 1).bg(), Color::Named(NamedColor::Red));

    // DL 2 at row 1: the old row 3 moves up, two pen lines at the bottom.
    let mut t = lettered();
    let p = red_pen(&mut t);
    t.process(b"\x1b[2;1H\x1b[2M");
    assert_row(&t, 1, &YZABCDEF);
    assert_row(&t, 2, &blank_row(p, 8));
    assert_row(&t, 3, &blank_row(p, 8));

    // SU 1: one pen line at the bottom; a bordered cell keeps its own set.
    let mut t = lettered();
    t.process(b"\x1b[2;1H");
    apply(&mut t, pen_segments(BorderSegments::TOP, 16));
    let own = pen_id(&t);
    t.process(b"B\x1b[0m");
    let p = red_pen(&mut t);
    assert_ne!(own, p);
    t.process(b"\x1b[1S");
    assert_eq!(cell(&t, 0, 0).c(), 'B');
    assert_eq!(id(&t, 0, 0), own);
    assert_row(&t, 1, &QRSTUVWX);
    assert_row(&t, 3, &blank_row(p, 8));

    // SD 1: one pen line at the top.
    let mut t = lettered();
    let p = red_pen(&mut t);
    t.process(b"\x1b[1T");
    assert_row(&t, 0, &blank_row(p, 8));
    assert_row(&t, 1, &ABCDEFGH);

    // A linefeed at the bottom margin, then RI at the top margin.
    let mut t = lettered();
    let p = red_pen(&mut t);
    t.process(b"\x1b[4;1H\n");
    assert_row(&t, 0, &IJKLMNOP);
    assert_row(&t, 3, &blank_row(p, 8));
    t.process(b"\x1b[1;1H\x1bM");
    assert_row(&t, 0, &blank_row(p, 8));
    assert_row(&t, 1, &IJKLMNOP);
}

// ─── Wide characters ───────────────────────────────────────────────────────

/// The base drops the right-edge segments and corner joints, the spacer the
/// left ones; everything else is the pen `pen_id`.
fn assert_masked_pair(term: &Terminal, pen_id: u32, base_id: u32, spacer_id: u32) {
    let base = term.border_store().get(base_id);
    let spacer = term.border_store().get(spacer_id);
    for segment in [BorderSegments::RIGHT_TOP, BorderSegments::RIGHT_BOTTOM] {
        assert!(base.stroke(segment).is_absent(), "base keeps {segment:?}");
        assert_eq!(
            spacer.stroke(segment),
            outline(16),
            "spacer drops {segment:?}"
        );
    }
    for segment in [BorderSegments::LEFT_TOP, BorderSegments::LEFT_BOTTOM] {
        assert_eq!(base.stroke(segment), outline(16), "base drops {segment:?}");
        assert!(
            spacer.stroke(segment).is_absent(),
            "spacer keeps {segment:?}"
        );
    }
    for segment in [BorderSegments::TOP_LEFT, BorderSegments::BOTTOM_RIGHT] {
        assert_eq!(base.stroke(segment), outline(16));
        assert_eq!(spacer.stroke(segment), outline(16));
    }
    let joints = term.border_store().get(pen_id).joints;
    assert_eq!(base.joints, joints.difference(RIGHT_JOINS));
    assert_eq!(spacer.joints, joints.difference(LEFT_JOINS));
}

#[test]
fn wide_characters_store_masked_variants_once_per_pen() {
    let mut t = Terminal::new(8, 4);
    apply(&mut t, pen_segments(BorderSegments::OUTLINE, 16));
    apply(&mut t, pen_joints(BorderJoints::CORNERS, true));
    let p = pen_id(&t);
    let sets = t.border_store().len();

    t.process("abcd\u{4E2D}\u{65E5}".as_bytes());
    let base = id(&t, 4, 0);
    let spacer = id(&t, 5, 0);
    assert_ne!(base, 0);
    assert_ne!(base, p);
    assert_ne!(spacer, p);
    assert_ne!(base, spacer);
    assert_masked_pair(&t, p, base, spacer);
    // The pen's two variants were interned when the pen was set; a run of
    // wide characters printed with it interns nothing more.
    assert_eq!(t.border_store().len(), sets);
    assert_eq!(id(&t, 6, 0), base);
    assert_eq!(id(&t, 7, 0), spacer);
    assert!(cell(&t, 5, 0).flags().wide_char_spacer());
    assert_eq!(cell(&t, 5, 0).fg(), cell(&t, 4, 0).fg());

    // A pen with no left or right edges needs no variant.
    let mut t = Terminal::new(8, 4);
    apply(&mut t, pen_segments(BorderSegments::HORIZONTAL, 16));
    let p = pen_id(&t);
    let sets = t.border_store().len();
    t.process("\u{4E2D}\u{65E5}\u{4E2D}".as_bytes());
    assert_eq!(id(&t, 0, 0), p);
    assert_eq!(id(&t, 1, 0), p);
    assert_eq!(t.border_store().len(), sets);
}

#[test]
fn wide_pair_ids_survive_resize_and_each_cell_keeps_its_own() {
    let mut t = Terminal::new(8, 4);
    apply(&mut t, pen_segments(BorderSegments::OUTLINE, 16));
    apply(&mut t, pen_joints(BorderJoints::CORNERS, true));
    let p = pen_id(&t);
    t.process("abcd\u{4E2D}".as_bytes());
    let base = id(&t, 4, 0);
    let spacer = id(&t, 5, 0);
    assert_ne!(base, spacer);

    // Narrowing to 5 columns moves the pair whole onto row 1.
    t.resize(5, 4);
    assert_eq!(cell(&t, 0, 1).c(), '\u{4E2D}');
    assert!(cell(&t, 1, 1).flags().wide_char_spacer());
    assert_eq!(id(&t, 0, 1), base);
    assert_eq!(id(&t, 1, 1), spacer);
    assert_masked_pair(&t, p, base, spacer);
    assert_eq!(id(&t, 4, 0), 0, "the padded cell stays default");

    // Widening again joins the wrapped line back; the pair keeps both of
    // its own ids through the second reflow too.
    t.resize(8, 4);
    let pair_col = (0..8)
        .find(|&col| cell(&t, col, 0).c() == '\u{4E2D}')
        .expect("the pair is back on row 0");
    assert_eq!(id(&t, pair_col, 0), base);
    assert_eq!(id(&t, pair_col + 1, 0), spacer);
    assert_ne!(base, p);
}

#[test]
fn a_cell_that_widens_after_it_was_written_takes_the_masked_pair() {
    // A regional indicator pair: the first half is written narrow, then widens.
    let mut t = Terminal::new(8, 4);
    apply(&mut t, pen_segments(BorderSegments::OUTLINE, 16));
    let p = pen_id(&t);
    t.process("\u{1F1FA}".as_bytes());
    assert_eq!(id(&t, 0, 0), p);
    assert_eq!(cell(&t, 0, 0).width(), 1);
    t.process("\u{1F1F8}".as_bytes());
    assert_eq!(cell(&t, 0, 0).width(), 2);
    assert!(cell(&t, 1, 0).flags().wide_char_spacer());
    assert_masked_pair(&t, p, id(&t, 0, 0), id(&t, 1, 0));

    // A combining mark that makes the grapheme wide: the heart + FE0F.
    let mut t = Terminal::new(8, 4);
    apply(&mut t, pen_segments(BorderSegments::OUTLINE, 16));
    let p = pen_id(&t);
    t.process("\u{2764}".as_bytes());
    assert_eq!(cell(&t, 0, 0).width(), 1);
    t.process("\u{FE0F}".as_bytes());
    assert_eq!(cell(&t, 0, 0).width(), 2);
    assert!(cell(&t, 1, 0).flags().wide_char_spacer());
    assert_masked_pair(&t, p, id(&t, 0, 0), id(&t, 1, 0));
}

#[test]
fn overwriting_half_a_wide_character_blanks_the_other_half_with_the_pen() {
    // Over the spacer: the base is blanked and takes the new pen.
    let mut t = Terminal::new(8, 4);
    apply(&mut t, pen_segments(BorderSegments::TOP, 16));
    let first = pen_id(&t);
    t.process("\u{4E2D}".as_bytes());
    assert_eq!(id(&t, 0, 0), first);
    t.process(b"\x1b[0m");
    apply(&mut t, pen_segments(BorderSegments::BOTTOM, 16));
    let second = pen_id(&t);
    assert_ne!(second, first);
    t.process(b"\x1b[1;2Hx");
    assert_row(
        &t,
        0,
        &[
            (' ', second),
            ('x', second),
            (' ', 0),
            (' ', 0),
            (' ', 0),
            (' ', 0),
            (' ', 0),
            (' ', 0),
        ],
    );
    assert!(!cell(&t, 0, 0).flags().wide_char());

    // Over the base: the spacer is blanked.
    let mut t = Terminal::new(8, 4);
    apply(&mut t, pen_segments(BorderSegments::TOP, 16));
    t.process("\u{4E2D}".as_bytes());
    t.process(b"\x1b[0m");
    apply(&mut t, pen_segments(BorderSegments::BOTTOM, 16));
    let second = pen_id(&t);
    t.process(b"\x1b[1;1Hy");
    assert_row(
        &t,
        0,
        &[
            ('y', second),
            (' ', second),
            (' ', 0),
            (' ', 0),
            (' ', 0),
            (' ', 0),
            (' ', 0),
            (' ', 0),
        ],
    );
    assert!(!cell(&t, 1, 0).flags().wide_char_spacer());
}

// ─── Pen lifetime ──────────────────────────────────────────────────────────

#[test]
fn decaln_takes_the_pen_decstr_clears_it_and_a_bare_decrc_clears_only_it() {
    let mut t = Terminal::new(8, 4);
    t.process(b"\x1b[1;31mxx");
    apply(&mut t, pen_segments(BorderSegments::OUTLINE, 16));
    let p = pen_id(&t);
    t.process(b"\x1b#8");
    for row in 0..4 {
        for col in 0..8 {
            assert_eq!(cell(&t, col, row).c(), 'E');
            assert_eq!(id(&t, col, row), p);
        }
    }
    // DECALN resets the SGR rendition, not the border pen.
    assert!(!t.attrs.flags.bold());
    assert_eq!(pen_id(&t), p);

    // DECSTR clears the pen; borders on cells are unchanged.
    t.process(b"\x1b[!p");
    assert_eq!(pen_id(&t), 0);
    assert_eq!(id(&t, 3, 2), p);

    // DECRC with nothing saved gives home, default rendition and no pen.
    t.reset();
    apply(&mut t, pen_segments(BorderSegments::TOP, 16));
    assert_ne!(pen_id(&t), 0);
    t.process(b"\x1b[1m\x1b[3;4H");
    t.process(b"\x1b8");
    assert_eq!(pen_id(&t), 0);
    assert!(!t.attrs.flags.bold());
    assert_eq!((t.cursor().col, t.cursor().row), (0, 0));
    // Once something is saved, DECRC restores the pen and everything else.
    apply(&mut t, pen_segments(BorderSegments::TOP, 16));
    let p = pen_id(&t);
    t.process(b"\x1b7\x1b[0m\x1b8");
    assert_eq!(pen_id(&t), p);
}

#[test]
fn mode_1049_saves_and_restores_the_pen_and_ris_clears_everything() {
    let mut t = Terminal::new(8, 4);
    apply(&mut t, pen_segments(BorderSegments::TOP, 16));
    let p = pen_id(&t);
    t.process(b"\x1b[?1049h");
    assert_eq!(pen_id(&t), p);
    t.process(b"\x1b[0m");
    assert_eq!(pen_id(&t), 0);
    t.process(b"\x1b[?1049l");
    assert_eq!(pen_id(&t), p);

    t.process(b"\x1b[?1049h");
    apply(&mut t, pen_segments(BorderSegments::BOTTOM, 16));
    let inside = pen_id(&t);
    assert_ne!(inside, p);
    t.process(b"\x1b[?1049l");
    assert_eq!(pen_id(&t), p);

    // RIS: a fresh pen and a fresh table.
    t.reset();
    assert_eq!(pen_id(&t), 0);
    assert!(t.border_store().is_empty());
}

// ─── Bookkeeping: a bordered blank is content ──────────────────────────────

#[test]
fn a_bordered_blank_cell_counts_as_content_for_row_bookkeeping() {
    let mut t = Terminal::with_scrollback(8, 4, 10);
    apply(&mut t, pen_segments(BorderSegments::OUTLINE, 16));
    let p = pen_id(&t);
    assert_eq!(t.attrs.bg, Color::Named(NamedColor::Black));
    // Nothing else on the row: the default-background case that only touches
    // the written part.
    t.process(b"\x1b[1;6H\x1b[3X");
    assert_blank_with_pen(&t, 5, 0, p);
    assert_blank_with_pen(&t, 7, 0, p);
    assert!(
        t.grid().blank_past_written_part(),
        "the bordered cells must sit inside the row's written part"
    );

    // A later erase with an empty pen reaches them.
    t.process(b"\x1b[0m\x1b[1;7H\x1b[K");
    assert_eq!(id(&t, 5, 0), p);
    assert_eq!(id(&t, 6, 0), 0);
    assert!(t.grid().blank_past_written_part());

    // Scrolling the row off keeps the bordered cell, compact or not.
    t.set_compact_scrollback(true);
    t.process(b"\x1b[4;1H\n");
    let line = t.grid().scrollback_line(0).expect("a stored line");
    assert_eq!(line.len(), 6, "stored up to the last content cell");
    assert_eq!(line[5].border_id(), p);
    assert_eq!(line[4].border_id(), 0);

    // A trailing bordered blank is not trimmed by either reflow.
    let expected = |p: u32| {
        let mut row = vec![('a', 0), ('b', 0), (' ', p)];
        row.resize(12, (' ', 0));
        row
    };
    let mut t = Terminal::new(8, 4);
    t.process(b"ab");
    apply(&mut t, pen_segments(BorderSegments::OUTLINE, 16));
    let p = pen_id(&t);
    t.process(b"\x1b[X");
    t.resize(12, 4);
    assert_row(&t, 0, &expected(p));

    let mut t = Terminal::new(8, 4);
    t.process(b"ab");
    apply(&mut t, pen_segments(BorderSegments::OUTLINE, 16));
    let p = pen_id(&t);
    t.process(b"\x1b[X");
    t.set_xterm_resize(true);
    t.resize(12, 4);
    assert_row(&t, 0, &expected(p));
}

// ─── apply_cell_border ─────────────────────────────────────────────────────

#[test]
fn apply_cell_border_ignores_query_paints_and_reclaims_a_full_table_of_dead_sets() {
    let mut t = Terminal::new(8, 4);
    apply(&mut t, pen_segments(BorderSegments::TOP, 16));
    let p = pen_id(&t);
    t.process(b"x");
    assert_eq!(t.apply_cell_border(&CellBorderCommand::Query), Ok(()));
    let all = CellBorderCommand::Paint {
        change: BorderChange::Segments {
            mask: BorderSegments::ALL,
            stroke: outline(16),
        },
        rows: 4,
        cols: 8,
    };
    // Explicitly applied: the Rust entry point is not gated on the switch.
    assert_eq!(t.apply_cell_border(&all), Ok(()));
    assert_eq!(pen_id(&t), p, "a rectangle never moves the pen");
    assert_eq!(id(&t, 0, 0), p, "the rectangle starts at the cursor");
    let painted = set(&t, 1, 0);
    assert_eq!(painted.strokes[11].width, 16);
    let lined = id(&t, 1, 0);
    assert!((1..8).all(|col| id(&t, col, 0) == lined));

    // A full table of sets nothing references is swept before the pen
    // change is allowed: every one of them goes, and the pen lands as the
    // table's only set. A table of live sets refuses; see `border_reclaim`.
    let mut t = Terminal::new(8, 4);
    fill_table(&mut t);
    assert_eq!(
        t.apply_cell_border(&pen_segments(BorderSegments::TOP, 16)),
        Ok(())
    );
    assert_eq!(pen_id(&t), 1);
    assert_eq!(t.border_store().len(), 1);
    assert_eq!(t.border_pen().stroke(BorderSegments::TOP_LEFT), outline(16));
}

/// Intern distinct sets until the table holds [`MAX_BORDER_SETS`].
fn fill_table(t: &mut Terminal) {
    let mut index = 0u32;
    while t.border_store().len() < MAX_BORDER_SETS as usize {
        let mut set = BorderSet::EMPTY;
        set.set_stroke(
            BorderSegments::TOP_LEFT,
            BorderStroke {
                color: BorderColor::Rgb(index),
                ..outline(16)
            },
        );
        t.borders.store.intern(set).expect("room");
        index += 1;
    }
}

/// A rectangle whose first cells land on interned sets but whose fourth
/// needs a new one stops there while the sweep is not allowed: the first
/// three are painted, the fourth and the rest keep what they had, and the
/// error names the full table. With the sweep allowed, the dead sets go and
/// the same rectangle paints whole.
#[test]
fn a_rectangle_stops_at_a_full_table_and_leaves_the_rest_unchanged() {
    let mut t = Terminal::new(8, 1);
    let all = BorderChange::Segments {
        mask: BorderSegments::ALL,
        stroke: outline(16),
    };
    // The set the blank cells land on; cell 3 carries joints only, which the
    // change turns into a new set (segments change, joints survive).
    let lined = t.borders.store.apply(0, all).unwrap();
    t.process(b"\x1b[1;4H");
    t.apply_cell_border(&CellBorderCommand::Paint {
        change: BorderChange::Joints {
            mask: BorderJoints::CORNERS,
            round: true,
            outside: None,
            radius: None,
        },
        rows: 1,
        cols: 1,
    })
    .unwrap();
    let rounded_id = id(&t, 3, 0);
    assert_ne!(rounded_id, lined);
    t.process(b"\x1b[1;1H");
    fill_table(&mut t);
    assert_eq!(t.border_store().len(), MAX_BORDER_SETS as usize);
    let paint = CellBorderCommand::Paint {
        change: all,
        rows: 1,
        cols: 8,
    };

    // With the sweep clock pinned the rectangle stops as it did before
    // reclamation: the sweep is not allowed, so the full table stays full.
    t.borders.hold_sweep_clock();
    assert_eq!(
        t.apply_cell_border(&paint),
        Err(BorderStoreError::TableFull)
    );
    let ids: Vec<u32> = (0..8).map(|col| id(&t, col, 0)).collect();
    assert_eq!(ids, vec![lined, lined, lined, rounded_id, 0, 0, 0, 0]);
    assert_eq!(t.border_store().len(), MAX_BORDER_SETS as usize);

    // Once the sweep is allowed, the same rectangle sweeps the dead sets
    // and paints whole. The change is idempotent, so the three cells the
    // first pass painted come out the same, and the fourth keeps its
    // rounded joints under the new strokes.
    let (lined_set, rounded_set) = (set(&t, 1, 0), set(&t, 3, 0));
    t.borders.allow_sweep_now();
    assert_eq!(t.apply_cell_border(&paint), Ok(()));
    assert_eq!(t.border_store().len(), 3);
    for col in (0..8).filter(|col| *col != 3) {
        assert_eq!(set(&t, col, 0), lined_set, "cell {col}");
    }
    let fourth = set(&t, 3, 0);
    assert_eq!(fourth.strokes, lined_set.strokes);
    assert_eq!(fourth.joints, rounded_set.joints);
}

// ─── Snapshots ─────────────────────────────────────────────────────────────

/// A terminal with no borders whose snapshot bytes are pinned by
/// `fixtures/border_free_snapshot.json`, recorded before cells carried
/// borders.
#[cfg(feature = "serde")]
pub(crate) fn border_free_terminal() -> Terminal {
    let mut term = Terminal::with_scrollback(8, 3, 20);
    term.process(b"\x1b[1;4:3;38;5;196mred\x1b[0m p\x1b[58;2;10;20;30;48;2;1;2;3mst\x1b[0m");
    term.process(b"\x1b]0;T\x07\x1b[?1000h\x1b]8;id=3;https://e.x\x07lnk\x1b]8;;\x07");
    // Precomposed é: the fixture predates verbatim storage (PM-026), and
    // this pin is about the serialization FORMAT, not normalization.
    term.process("é\u{4E2D}\u{6587} w\r\n".as_bytes());
    term.process(b"\x1b7\x1b[1;31msv\r\n");
    for i in 0..3 {
        term.process(format!("l{i}\r\n").as_bytes());
    }
    term.process(b"\x1b[?1049h\x1b[Halt\x1b[?1049l");
    term
}

#[cfg(feature = "serde")]
const BORDER_FREE_SNAPSHOT_JSON: &str = include_str!("fixtures/border_free_snapshot.json");

/// `json` with the value of `"estimated_size_bytes"` replaced by `0`.
#[cfg(feature = "serde")]
fn zero_estimate(json: &str) -> String {
    const KEY: &str = "\"estimated_size_bytes\":";
    let start = json.find(KEY).expect("the estimate key") + KEY.len();
    let end = json[start..]
        .find(|c: char| !c.is_ascii_digit())
        .map(|offset| start + offset)
        .expect("the estimate value ends");
    format!("{}0{}", &json[..start], &json[end..])
}

/// The snapshot as persisted, with the two fields that are not part of the
/// format zeroed: the wall-clock capture time, and `estimated_size_bytes`,
/// a memory estimate derived from `size_of::<TerminalSnapshot>()` that
/// moves with any field added anywhere on the struct.
#[cfg(feature = "serde")]
fn persisted_json(snap: &TerminalSnapshot) -> String {
    let mut s = snap.clone();
    s.timestamp = 0;
    s.estimated_size_bytes = 0;
    serde_json::to_string(&s).expect("snapshot must serialize")
}

#[test]
#[cfg(feature = "serde")]
fn a_border_free_snapshot_serializes_exactly_as_before() {
    // Recorded from the tree before cells carried borders (timestamp already
    // zero); the fixture's own estimate is 4108, the pre-change struct size.
    let fixture = zero_estimate(BORDER_FREE_SNAPSHOT_JSON.trim_end());
    assert_ne!(
        fixture, BORDER_FREE_SNAPSHOT_JSON,
        "fixture carries an estimate"
    );
    assert!(BORDER_FREE_SNAPSHOT_JSON.contains("\"estimated_size_bytes\":4108"));

    let term = border_free_terminal();
    let json = persisted_json(&term.capture_snapshot());
    assert!(!json.contains("border"), "no border key may appear");
    // The link table is the one key added since (CORE-17).
    let table = r#""hyperlinks":[[1,"https://e.x"]],"#;
    assert!(json.contains(table));
    // So is the character REP would repeat (v-06).
    let rep = r#""rep_char":"0","#;
    assert_eq!(json.replace(table, "").replace(rep, ""), fixture);
    assert!(term.border_store().is_empty());

    // The pre-border bytes still load, with no borders anywhere, and a
    // restore of them captures back as the same bytes.
    let loaded: TerminalSnapshot =
        serde_json::from_str(BORDER_FREE_SNAPSHOT_JSON).expect("pre-border snapshot loads");
    let mut dst = Terminal::new(8, 3);
    dst.restore_from_snapshot(loaded);
    assert_eq!(pen_id(&dst), 0);
    assert_eq!(dst.saved_state[0].saved_border_id, 0);
    assert!(dst.border_store().is_empty());
    // The file names no URI for its link id, so the cells come back unlinked.
    let unlinked = fixture.replace(r#""hyperlink_id":1"#, r#""hyperlink_id":null"#);
    assert_eq!(persisted_json(&dst.capture_snapshot()), unlinked);
}

/// A terminal with every kind of border state on the primary screen (a pen,
/// bordered text, a bordered blank, a DECSC that saved the pen) and a border
/// of its own on the alternate screen, back on the primary screen.
fn bordered_terminal() -> (Terminal, u32, u32) {
    let mut t = Terminal::new(8, 4);
    apply(&mut t, pen_segments(BorderSegments::OUTLINE, 16));
    let p = pen_id(&t);
    t.process(b"\x1b[1;31mborder\x1b[2;1H\x1b[X\x1b7");
    t.process(b"\x1b[?1049h\x1b[0m\x1b[1;1Halt");
    apply(&mut t, pen_segments(BorderSegments::TOP, 16));
    let alt_pen = pen_id(&t);
    t.process(b"\x1b[3;1H\x1b[X");
    t.process(b"\x1b[?1049l");
    (t, p, alt_pen)
}

#[test]
#[cfg(feature = "serde")]
fn snapshots_round_trip_borders_through_the_table() {
    let (t, p, alt_pen) = bordered_terminal();
    assert_ne!(alt_pen, p);
    assert_eq!(pen_id(&t), p);
    let snap = t.capture_snapshot();
    assert_eq!(snap.border_sets.len(), t.border_store().len());
    assert_eq!(snap.border_id, p);
    assert_eq!(snap.saved_border_id, p);
    let json = serde_json::to_string(&snap).unwrap();
    assert!(json.contains("\"border_sets\""));

    let revived: TerminalSnapshot = serde_json::from_str(&json).unwrap();
    let mut dst = Terminal::new(8, 4);
    dst.restore_from_snapshot(revived);
    assert_eq!(pen_id(&dst), p);
    assert_eq!(dst.saved_state[0].saved_border_id, p);
    assert_eq!(primary_id(&dst, 0, 0), p);
    assert_eq!(primary_id(&dst, 0, 1), p);
    assert_eq!(primary_id(&dst, 0, 2), 0);
    assert_eq!(dst.alt_grid().get(0, 2).unwrap().border_id(), alt_pen);
    for id in [p, alt_pen] {
        assert_eq!(dst.border_store().get(id), t.border_store().get(id));
    }
    // A direct restore of the same snapshot equals the serde round trip.
    let mut direct = Terminal::new(8, 4);
    direct.restore_from_snapshot(t.capture_snapshot());
    assert_eq!(
        persisted_json(&direct.capture_snapshot()),
        persisted_json(&dst.capture_snapshot())
    );
    // The table came back whole: a wide character with the restored pen
    // finds its variants and interns nothing new.
    let sets = dst.border_store().len();
    dst.process("\x1b[4;1H\u{4E2D}".as_bytes());
    assert_masked_pair(&dst, p, id(&dst, 0, 3), id(&dst, 1, 3));
    assert_eq!(dst.border_store().len(), sets);
}

#[test]
fn restoring_a_tampered_snapshot_clamps_or_rejects_and_never_panics() {
    let (t, p, _) = bordered_terminal();
    let snap = t.capture_snapshot();

    // Out-of-range ids on a cell and on both pens clamp to 0; valid ids survive.
    let mut bad = snap.clone();
    bad.grid.cells[0].border_id = u32::MAX;
    bad.border_id = 9999;
    bad.saved_border_id = 9999;
    let mut dst = Terminal::new(8, 4);
    dst.restore_from_snapshot(bad);
    assert_eq!(primary_id(&dst, 0, 0), 0);
    assert_eq!(primary_id(&dst, 0, 1), p);
    assert_eq!(pen_id(&dst), 0);
    assert_eq!(dst.saved_state[0].saved_border_id, 0);
    assert_eq!(dst.border_store().len(), snap.border_sets.len());

    // Duplicate sets: every cell still reads the set it referred to, through
    // the id that keeps it.
    let outline_set = t.border_store().get(p);
    let mut dup = snap.clone();
    let duplicate_id = snap.border_sets.len() as u32 + 1;
    dup.border_sets.push(outline_set);
    dup.grid.cells[7].border_id = duplicate_id;
    let mut dst = Terminal::new(8, 4);
    dst.restore_from_snapshot(dup);
    assert_eq!(primary_id(&dst, 7, 0), p);
    assert_eq!(dst.border_store().get(primary_id(&dst, 7, 0)), outline_set);
    assert_eq!(dst.border_store().len(), snap.border_sets.len());

    // An empty set at a nonzero id rejects the table whole.
    let mut hollow = snap.clone();
    hollow.border_sets[0] = BorderSet::EMPTY;
    hollow.border_id = p;
    let mut dst = Terminal::new(8, 4);
    dst.restore_from_snapshot(hollow);
    assert!(dst.border_store().is_empty());
    assert_eq!(primary_id(&dst, 0, 0), 0);
    assert_eq!(dst.alt_grid().get(0, 2).unwrap().border_id(), 0);
    assert_eq!(pen_id(&dst), 0);

    // So does a table past the cap.
    let mut huge = snap.clone();
    huge.border_sets = vec![outline_set; MAX_BORDER_SETS as usize + 1];
    let mut dst = Terminal::new(8, 4);
    dst.restore_from_snapshot(huge);
    assert!(dst.border_store().is_empty());
    assert_eq!(primary_id(&dst, 0, 0), 0);
}

// ─── Wire protocol: DCS routing, reply, rectangles, enablement ─────────────
//
// Ports of the three reference `stream_terminal.zig` cases that go through
// the byte stream, then the behaviours the reference has no switch for.

/// The DCS opener every command shares: `DCS 1 + b cell-border;`.
const DCS: &str = "\x1bP1+bcell-border;";
const ST: &str = "\x1b\\";
/// The reference terminal's reply to `q` for the full feature list.
const FULL_REPLY: &[u8] =
    b"\x1bP1+bcell-border;ok;1;pen,rect,half,center,palette,priority,style,round,outside,radius\x1b\\";

/// An 8×4 terminal with cell borders enabled and every feature advertised.
fn bordered() -> Terminal {
    let mut term = Terminal::new(8, 4);
    term.set_cell_borders(true);
    term.set_cell_border_features(Some(CellBorderFeatures::ALL));
    term
}

/// The border set of cell `(col, row)` on the active grid.
fn set(term: &Terminal, col: usize, row: usize) -> BorderSet {
    term.border_store().get(id(term, col, row))
}

/// The `(col, row)` of the cursor.
fn cursor(term: &Terminal) -> (usize, usize) {
    (term.cursor.col, term.cursor.row)
}

/// Rows whose content changed since generation `since`.
fn content_damage_since(term: &Terminal, since: u64) -> Vec<usize> {
    let mut rows = Vec::new();
    term.active_grid()
        .for_each_content_damage_range_since(since, |top, bottom| {
            rows.extend(top as usize..=bottom as usize)
        });
    rows
}

/// `cell-border;set;3;16;fg;0;1;1;1` padded with extension fields to a
/// body of exactly 256 bytes after the `ESC P 1 + b` opener (the cap counts
/// the namespace), plus `extra` trailing `1`s on the last value.
fn padded_set(extra: usize) -> Vec<u8> {
    let mut payload = format!("{}set;3;16;fg;0;1;1;1", DCS);
    payload.push_str(&";style=solid".repeat(16));
    payload.push_str(&";priority=1".repeat(3));
    assert_eq!(
        payload.len() - "\x1bP1+b".len(),
        MAX_CELL_BORDER_PAYLOAD_BYTES
    );
    payload.extend(std::iter::repeat_n('1', extra));
    payload.into_bytes()
}

#[test]
fn borders_dcs_paints_halves_on_blank_cells_and_clears_on_overwrite() {
    let mut t = bordered();
    // Nothing applies before ST.
    t.process(b"\x1b[2;3H\x1bP1+bcell-border;set;3;16;80c5b7;0;1;1;2");
    assert_eq!(id(&t, 2, 1), 0);
    assert!(t.border_store().is_empty());
    t.process(b"\x1b\\");
    let painted = id(&t, 2, 1);
    assert_ne!(painted, 0);
    assert!(!cell(&t, 2, 1).is_empty(), "a bordered blank is content");
    assert_eq!(cursor(&t), (2, 1), "the cursor does not move");
    let top = BorderStroke {
        width: 16,
        color: BorderColor::Rgb(0x80_c5b7),
        centered: false,
        above: true,
        ..BorderStroke::EMPTY
    };
    let mut expected = [BorderStroke::EMPTY; 12];
    expected[0] = top;
    expected[1] = top;
    assert_eq!(set(&t, 2, 1).strokes, expected);
    assert_eq!(id(&t, 3, 1), painted, "the rectangle is two cells wide");
    assert_eq!((id(&t, 1, 1), id(&t, 2, 0), id(&t, 3, 0)), (0, 0, 0));

    // `clear` removes only the selected segments.
    t.process(b"\x1bP1+bcell-border;clear;1;1;1\x1b\\");
    let strokes = set(&t, 2, 1).strokes;
    assert_eq!((strokes[0].width, strokes[1].width), (0, 16));

    // A malformed colour and a wrong version are ignored whole; SGR 0 leaves
    // cell borders alone.
    let before = id(&t, 2, 1);
    t.process(b"\x1bP1+bcell-border;set;3;16;bad;0;1;1;1\x1b\\");
    t.process(b"\x1bP2+bcell-border;clear;4095;1;1\x1b\\");
    assert_eq!(id(&t, 2, 1), before);
    t.process(b"\x1b[0m");
    assert_eq!(id(&t, 2, 1), before);

    // Overwriting the bordered blank with an empty pen clears it; the
    // neighbour keeps both halves.
    t.process(b" ");
    assert_eq!(id(&t, 2, 1), 0);
    assert_eq!(cell(&t, 2, 1).c(), ' ');
    let strokes = set(&t, 3, 1).strokes;
    assert_eq!((strokes[0].width, strokes[1].width), (16, 16));
}

#[test]
fn borders_query_reply_and_oversized_payload_recovery() {
    let mut t = bordered();
    t.process(b"\x1bP1+bcell-border;q\x1b\\");
    assert_eq!(t.drain_responses(), FULL_REPLY);

    // A 257-byte payload is dropped whole, in one slice or split across
    // reads, and the next query still answers.
    let oversized = [b'a'; MAX_CELL_BORDER_PAYLOAD_BYTES + 1];
    t.process(b"\x1bP1+b");
    t.process(&oversized);
    t.process(b"\x1b\\\x1bP1+bcell-border;q\x1b\\");
    assert_eq!(t.drain_responses(), FULL_REPLY);
    let mut bytes = format!("{DCS}{}", "a".repeat(MAX_CELL_BORDER_PAYLOAD_BYTES + 1)).into_bytes();
    bytes.extend_from_slice(b"\x1b\\\x1bP1+bcell-border;q\x1b\\");
    t.process(&bytes);
    assert_eq!(t.drain_responses(), FULL_REPLY);
    assert!(t.border_store().is_empty());
}

#[test]
fn borders_round_and_square_rectangles_change_only_joints() {
    let mut t = bordered();
    t.process(b"\x1b[2;2H\x1bP1+bcell-border;set;4095;16;fg;0;1;2;3\x1b\\");
    t.process(b"\x1bP1+bcell-border;round;240;2;2\x1b\\");
    assert_eq!(set(&t, 1, 1).joints.bits(), 240);
    assert_eq!(set(&t, 2, 2).joints.bits(), 240);
    assert_eq!(set(&t, 3, 1).joints.bits(), 0);
    assert_eq!(set(&t, 1, 1).strokes[11].width, 16);
    assert_eq!(cursor(&t), (1, 1));
    assert_eq!(pen_id(&t), 0);
    assert_eq!(set(&t, 3, 1).strokes[11].width, 16, "the set is unchanged");
    assert_eq!(id(&t, 4, 1), 0, "outside both rectangles");

    // Joints on otherwise blank cells are kept; squaring them all clears
    // the set.
    t.process(b"\x1b[4;5H\x1bP1+bcell-border;round;1;1;1\x1b\\");
    assert_eq!(set(&t, 4, 3).joints.bits(), 1);
    assert!(set(&t, 4, 3).strokes[0].is_absent());
    t.process(b"\x1bP1+bcell-border;square;255;1;1\x1b\\");
    assert_eq!(id(&t, 4, 3), 0);
}

#[test]
fn with_borders_disabled_the_same_bytes_change_nothing_and_reply_nothing() {
    let mut t = Terminal::new(8, 4);
    assert!(!t.cell_borders_enabled());
    assert_eq!(t.cell_border_features(), None);
    t.process(b"\x1b[2;3H\x1bP1+bcell-border;set;3;16;80c5b7;0;1;1;2\x1b\\");
    t.process(b"\x1bP1+bcell-border;pen;3;16;fg;0;1\x1b\\");
    t.process(b"\x1bP1+bcell-border;q\x1b\\");
    t.process(b" ");
    assert!(t.drain_responses().is_empty());
    assert_eq!(id(&t, 2, 1), 0);
    assert_eq!(pen_id(&t), 0);
    assert!(t.border_store().is_empty());

    // Storing alone never answers.
    t.set_cell_borders(true);
    t.process(b"\x1b[2;3H\x1bP1+bcell-border;set;3;16;80c5b7;0;1;1;2\x1b\\");
    t.process(b"\x1bP1+bcell-border;q\x1b\\");
    assert!(t.drain_responses().is_empty());
    assert_ne!(id(&t, 2, 1), 0);

    // A feature list implies enabled, and answers with exactly that list.
    let mut t = Terminal::new(8, 4);
    t.set_cell_border_features(Some(CellBorderFeatures::REQUIRED));
    assert!(t.cell_borders_enabled());
    assert_eq!(t.cell_border_features(), Some(CellBorderFeatures::REQUIRED));
    t.process(b"\x1bP1+bcell-border;q\x1b\\\x1b[2;3H\x1bP1+bcell-border;set;3;16;fg;0;1;1;1\x1b\\");
    assert_eq!(
        t.drain_responses(),
        b"\x1bP1+bcell-border;ok;1;pen,rect,half,center,palette\x1b\\"
    );
    assert_ne!(id(&t, 2, 1), 0);

    // Disabling discards commands again but keeps the feature list; clearing
    // the feature list stops only the reply.
    t.set_cell_borders(false);
    t.process(b"\x1bP1+bcell-border;pen;3;16;fg;0;1\x1b\\\x1bP1+bcell-border;q\x1b\\");
    assert!(t.drain_responses().is_empty());
    assert_eq!(pen_id(&t), 0);
    assert_eq!(t.cell_border_features(), Some(CellBorderFeatures::REQUIRED));
    t.set_cell_borders(true);
    t.set_cell_border_features(None);
    t.process(b"\x1bP1+bcell-border;pen;3;16;fg;0;1\x1b\\\x1bP1+bcell-border;q\x1b\\");
    assert!(t.drain_responses().is_empty());
    assert_ne!(pen_id(&t), 0);
}

#[test]
fn the_reply_precedes_the_da1_reply() {
    let mut t = bordered();
    t.process(b"\x1bP1+bcell-border;q\x1b\\\x1b[c");
    let reply = t.drain_responses();
    assert_eq!(&reply[..FULL_REPLY.len()], FULL_REPLY);
    let da1 = &reply[FULL_REPLY.len()..];
    assert!(da1.starts_with(b"\x1b[?") && da1.ends_with(b"c"), "{da1:?}");

    // Disabled, the DA1 reply still comes, and nothing before it.
    let mut t = Terminal::new(8, 4);
    t.process(b"\x1bP1+bcell-border;q\x1b\\\x1b[c");
    let reply = t.drain_responses();
    assert!(
        reply.starts_with(b"\x1b[?") && reply.ends_with(b"c"),
        "{reply:?}"
    );
}

#[test]
fn wrong_parameter_intermediate_final_or_namespace_is_ignored() {
    let mut t = bordered();
    let ignored = [
        // Parameter: none, wrong version, subparameters, two parameters.
        "\x1bP+bcell-border;q\x1b\\",
        "\x1bP0+bcell-border;q\x1b\\",
        "\x1bP2+bcell-border;q\x1b\\",
        "\x1bP1:1+bcell-border;q\x1b\\",
        "\x1bP1;1+bcell-border;q\x1b\\",
        // Intermediate: none, another one, two.
        "\x1bP1bcell-border;q\x1b\\",
        "\x1bP1$bcell-border;q\x1b\\",
        "\x1bP1$+bcell-border;q\x1b\\",
        // Final byte.
        "\x1bP1+zcell-border;q\x1b\\",
        // Namespace.
        "\x1bP1+bcell-borders;q\x1b\\",
        "\x1bP1+b;q\x1b\\",
    ];
    for bytes in ignored {
        t.process(bytes.as_bytes());
    }
    assert!(t.drain_responses().is_empty());
    assert!(t.border_store().is_empty());
    t.process(
        b"\x1bP2+bcell-border;pen;3;16;fg;0;1\x1b\\\x1bP1$bcell-border;set;3;16;fg;0;1;1;1\x1b\\",
    );
    assert_eq!(pen_id(&t), 0);
    assert_eq!(id(&t, 0, 0), 0);
    assert!(t.border_store().is_empty());
    // The very next well-formed command parses.
    t.process(b"\x1bP1+bcell-border;pen;3;16;fg;0;1\x1b\\");
    assert_ne!(pen_id(&t), 0);
}

#[test]
fn a_payload_of_exactly_256_bytes_is_parsed() {
    let mut t = bordered();
    let mut bytes = padded_set(0);
    assert_eq!(
        bytes.len(),
        "\x1bP1+b".len() + MAX_CELL_BORDER_PAYLOAD_BYTES
    );
    bytes.extend_from_slice(ST.as_bytes());
    t.process(&bytes);
    let top_left = set(&t, 0, 0).stroke(BorderSegments::TOP_LEFT);
    assert_eq!((top_left.width, top_left.style), (16, BorderStyle::Solid));

    // One byte more is dropped whole.
    let mut t = bordered();
    let mut bytes = padded_set(1);
    bytes.extend_from_slice(ST.as_bytes());
    t.process(&bytes);
    assert_eq!(id(&t, 0, 0), 0);
    assert!(t.border_store().is_empty());
}

#[test]
fn rectangle_commands_clip_to_the_screen_and_ignore_scroll_margins() {
    // All four commands from the bottom-right corner with a 5×5 rectangle:
    // only the one cell on screen changes, and nothing but the cell moves.
    let mut t = bordered();
    t.process(b"\x1b[4;8H\x1bP1+bcell-border;set;255;16;fg;0;1;5;5\x1b\\");
    let lined = id(&t, 7, 3);
    assert_ne!(lined, 0);
    for row in 0..4 {
        for col in 0..8 {
            if (col, row) != (7, 3) {
                assert_eq!(id(&t, col, row), 0, "cell ({col}, {row}) is outside");
            }
        }
    }
    assert_eq!(set(&t, 7, 3).stroke(BorderSegments::BOTTOM_RIGHT).width, 16);
    t.process(b"\x1bP1+bcell-border;round;255;5;5\x1b\\");
    assert_eq!(set(&t, 7, 3).joints.bits(), 255);
    t.process(b"\x1bP1+bcell-border;square;255;5;5\x1b\\");
    assert_eq!(id(&t, 7, 3), lined, "squaring every joint restores the set");
    t.process(b"\x1bP1+bcell-border;clear;255;5;5\x1b\\");
    assert_eq!(id(&t, 7, 3), 0);
    assert_eq!(cursor(&t), (7, 3));
    assert_eq!(pen_id(&t), 0);
    assert_eq!(t.border_store().len(), 2);

    // A rectangle the scroll region excludes is still painted in full.
    let mut t = bordered();
    t.process(b"\x1b[1;2r\x1b[3;7H\x1bP1+bcell-border;set;255;16;fg;0;1;5;5\x1b\\");
    let lined = id(&t, 7, 3);
    assert_eq!(
        (id(&t, 6, 2), id(&t, 7, 2), id(&t, 6, 3), id(&t, 7, 3)),
        (lined, lined, lined, lined)
    );
    assert_eq!(t.scroll_region(), (0, 1), "the margins are set and ignored");
    assert_eq!(id(&t, 5, 2), 0);
    assert_eq!(id(&t, 7, 1), 0);
    assert_eq!(cursor(&t), (6, 2));
}

#[test]
fn rectangle_commands_damage_the_rows_above_and_below() {
    let mut t = bordered();
    t.process(b"\x1b[3;7H");
    let since = t.active_grid().generation();
    t.process(b"\x1bP1+bcell-border;set;255;16;fg;0;1;5;5\x1b\\");
    // Rows 2..=3 are painted, row 1 is the neighbour above, nothing below.
    assert_eq!(content_damage_since(&t, since), [1, 2, 3]);

    let since = t.active_grid().generation();
    t.process(b"\x1b[2;3H");
    t.process(b"\x1bP1+bcell-border;round;15;1;2\x1b\\");
    assert_eq!(content_damage_since(&t, since), [0, 1, 2]);
    assert_eq!(set(&t, 2, 1).joints.bits(), 15);
    assert_eq!(set(&t, 3, 1).joints.bits(), 15);
}

#[test]
fn enablement_is_host_configuration_and_survives_ris() {
    let mut t = bordered();
    t.process(
        b"\x1bP1+bcell-border;set;3;16;fg;0;1;1;1\x1b\\\x1bP1+bcell-border;pen;48;16;p2;1;1\x1b\\",
    );
    assert_ne!(id(&t, 0, 0), 0);
    assert_ne!(pen_id(&t), 0);
    assert_eq!(t.border_store().len(), 2);
    t.process(b"\x1bc");
    assert!(t.cell_borders_enabled());
    assert_eq!(t.cell_border_features(), Some(CellBorderFeatures::ALL));
    assert!(
        t.border_store().is_empty(),
        "the table resets with the grid"
    );
    assert_eq!(pen_id(&t), 0);
    assert_eq!(id(&t, 0, 0), 0);
    t.process(b"\x1bP1+bcell-border;q\x1b\\");
    assert_eq!(t.drain_responses(), FULL_REPLY);
    t.process(b"\x1bP1+bcell-border;set;3;16;fg;0;1;1;1\x1b\\");
    assert_ne!(id(&t, 0, 0), 0);

    // Switched off, RIS leaves it off.
    let mut t = Terminal::new(8, 4);
    t.process(b"\x1bc");
    assert!(!t.cell_borders_enabled());
    assert_eq!(t.cell_border_features(), None);
}
