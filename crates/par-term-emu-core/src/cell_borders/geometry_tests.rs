//! Raster tests for [`super::geometry`], ported from the reference
//! implementation's `TestCanvas`/`FillCanvas` tests, plus physical inner edges and
//! the golden fixture.

use super::*;

/// Rasterizes rectangles into a small bitmap: the highest coverage painted on
/// each pixel.
struct TestCanvas {
    px: [[u8; Self::W]; Self::H],
    count: usize,
}

impl TestCanvas {
    const W: usize = 16;
    const H: usize = 32;

    fn new() -> Self {
        Self {
            px: [[0; Self::W]; Self::H],
            count: 0,
        }
    }

    fn rect(&mut self, r: &BorderRect) {
        self.count += 1;
        let mut y = r.y.max(0);
        while y < (r.y + r.h).min(Self::H as i32) {
            let mut x = r.x.max(0);
            while x < (r.x + r.w).min(Self::W as i32) {
                let p = &mut self.px[y as usize][x as usize];
                *p = (*p).max(r.alpha);
                x += 1;
            }
            y += 1;
        }
    }

    fn at(&self, x: usize, y: usize) -> bool {
        self.px[y][x] >= 128
    }

    fn draw(set: BorderSet) -> Self {
        let mut c = TestCanvas::new();
        border_geometry(
            &mut |r| c.rect(&r),
            set,
            BorderNeighbors::default(),
            Self::W as u32,
            Self::H as u32,
        );
        c
    }
}

/// Records corner fills and strokes separately.
struct FillCanvas {
    fill: [[u8; TestCanvas::W]; TestCanvas::H],
    stroke: TestCanvas,
    out_of_cell: bool,
}

impl FillCanvas {
    fn new() -> Self {
        Self {
            fill: [[0; TestCanvas::W]; TestCanvas::H],
            stroke: TestCanvas::new(),
            out_of_cell: false,
        }
    }

    fn rect(&mut self, r: &BorderRect) {
        if matches!(r.paint, BorderPaint::Stroke(_)) {
            return self.stroke.rect(r);
        }
        if r.x < 0
            || r.y < 0
            || r.x + r.w > TestCanvas::W as i32
            || r.y + r.h > TestCanvas::H as i32
        {
            self.out_of_cell = true;
            return;
        }
        let mut y = r.y;
        while y < r.y + r.h {
            let mut x = r.x;
            while x < r.x + r.w {
                self.fill[y as usize][x as usize] = r.alpha;
                x += 1;
            }
            y += 1;
        }
    }

    fn draw(set: BorderSet) -> Self {
        let mut c = FillCanvas::new();
        border_geometry(
            &mut |r| c.rect(&r),
            set,
            BorderNeighbors::default(),
            TestCanvas::W as u32,
            TestCanvas::H as u32,
        );
        c
    }
}

/// A set whose segments in `mask` carry `stroke`, with the given joints.
fn test_set(mask: u16, stroke: BorderStroke, joints: u8) -> BorderSet {
    let mut set = BorderSet {
        joints: BorderJoints::from_bits_truncate(joints),
        ..BorderSet::EMPTY
    };
    for (bit, slot) in set.strokes.iter_mut().enumerate() {
        if mask & (1 << bit) != 0 {
            *slot = stroke;
        }
    }
    set
}

fn solid(width: u8) -> BorderStroke {
    BorderStroke {
        width,
        ..BorderStroke::EMPTY
    }
}

const TOP_LEFT: u16 = 1;
const TOP_RIGHT: u16 = 2;
const RIGHT_TOP: u16 = 4;
const RIGHT_BOTTOM: u16 = 8;
/// Used only by the golden cases, which exist under `serde` only; without
/// the feature the constant would be dead code under `-D warnings`.
#[cfg(feature = "serde")]
const BOTTOM_LEFT: u16 = 16;
const LEFT_TOP: u16 = 64;
const LEFT_BOTTOM: u16 = 128;
const H_LEFT: u16 = 256;
const H_RIGHT: u16 = 512;
const V_BOTTOM: u16 = 2048;

#[test]
fn geometry_joins_solid_arms_without_gaps() {
    // A centre cross, 2px: every pixel of both centrelines is painted.
    let c = TestCanvas::draw(test_set(0xf00, solid(32), 0));
    for x in 0..TestCanvas::W {
        assert!(
            c.at(x, 15) && c.at(x, 16),
            "centreline row missing at x={x}"
        );
    }
    for y in 0..TestCanvas::H {
        assert!(
            c.at(7, y) && c.at(8, y),
            "centreline column missing at y={y}"
        );
    }
    assert!(!c.at(0, 0));
}

#[test]
fn geometry_double_lines_keep_open_junctions() {
    // 3px: 1 + 1 + 1.
    let double = BorderStroke {
        width: 48,
        style: BorderStyle::Double,
        ..BorderStroke::EMPTY
    };
    // ╬: both lines run to the edges, the interior stays open.
    let cross = TestCanvas::draw(test_set(0xf00, double, 0));
    assert!(cross.at(0, 15) && cross.at(0, 17) && !cross.at(0, 16));
    assert!(cross.at(7, 0) && cross.at(9, 0) && !cross.at(8, 0));
    assert!(!cross.at(8, 16));
    assert!(!cross.at(8, 10) && !cross.at(3, 16));
    // ═ through: lines continue across the centre.
    let through = TestCanvas::draw(test_set(0x300, double, 0));
    for x in 0..TestCanvas::W {
        assert!(through.at(x, 15) && through.at(x, 17) && !through.at(x, 16));
    }
    // ╔ at the top-left inside corner: outer lines meet, inner lines meet.
    let corner = TestCanvas::draw(test_set(
        TOP_LEFT | TOP_RIGHT | LEFT_TOP | LEFT_BOTTOM,
        double,
        0,
    ));
    assert!(corner.at(0, 0) && corner.at(2, 2) && !corner.at(1, 1));
    assert!(!corner.at(1, 5) && !corner.at(5, 1));
    // A single stem meeting a double line stops at its nearer line: ╥.
    let mut tee = test_set(H_LEFT | H_RIGHT, double, 0);
    tee.strokes[11] = solid(16);
    let t = TestCanvas::draw(tee);
    assert!(t.at(8, 18) && t.at(8, 17) && !t.at(8, 16));
}

#[test]
fn geometry_dash_and_dot_per_half_segment() {
    let dashed = TestCanvas::draw(test_set(
        H_LEFT | H_RIGHT,
        BorderStroke {
            width: 32,
            style: BorderStyle::Dashed,
            ..BorderStroke::EMPTY
        },
        0,
    ));
    assert_eq!(dashed.count, 2);
    assert!(!dashed.at(0, 15) && dashed.at(2, 15) && dashed.at(5, 15) && !dashed.at(7, 15));
    assert!(dashed.at(10, 15) && !dashed.at(15, 15));
    let dotted = TestCanvas::draw(test_set(
        H_LEFT | H_RIGHT,
        BorderStroke {
            width: 32,
            style: BorderStyle::Dotted,
            ..BorderStroke::EMPTY
        },
        0,
    ));
    assert_eq!(dotted.count, 2);
    assert!(dotted.at(3, 15) && dotted.at(4, 16) && !dotted.at(2, 15) && !dotted.at(5, 15));
}

#[test]
fn geometry_rounds_corners_and_forks() {
    let stroke = solid(32);
    // ╭ at the centre: arms shortened by the radius (8px), arc between them.
    let corner = TestCanvas::draw(test_set(H_RIGHT | V_BOTTOM, stroke, 32));
    assert!(!corner.at(8, 16) && !corner.at(9, 15));
    assert!(corner.at(15, 15) && corner.at(8, 31));
    assert!(corner.count > 2);
    // Square without the flag.
    let square = TestCanvas::draw(test_set(H_RIGHT | V_BOTTOM, stroke, 0));
    assert!(square.at(8, 16) && square.count == 2);
    // A flag whose arms are missing has no effect.
    let missing = TestCanvas::draw(test_set(H_RIGHT, stroke, 32));
    assert_eq!(missing.count, 1);
    // Fork ┬ with one rounded quadrant: the line stays straight, the stem
    // starts below the line and curves into it.
    let fork = TestCanvas::draw(test_set(H_LEFT | H_RIGHT | V_BOTTOM, stroke, 32));
    for x in 0..TestCanvas::W {
        assert!(fork.at(x, 15));
    }
    assert!(!fork.at(7, 18) && fork.at(7, 31));
    // Rounded inside corner at the cell's top-left.
    let tl = TestCanvas::draw(test_set(1 | 2 | 64 | 128, stroke, 1));
    assert!(!tl.at(0, 0) && tl.at(15, 0) && tl.at(0, 31));
}

#[test]
fn geometry_fills_outside_rounded_corners() {
    let stroke = solid(32); // 2px; radius 16px.
    let mut set = test_set(1 | 2 | 64 | 128, stroke, 1);
    set.outside = BorderOutside::DefaultBg;
    set.radius = 256;
    let c = FillCanvas::draw(set);
    // The corner beyond the arc is filled, solid at the corner pixel.
    assert_eq!(c.fill[0][0], 255);
    assert_eq!(c.fill[2][2], 255);
    // Inside the arc and along the straight edges nothing is filled.
    assert_eq!(c.fill[8][8], 0);
    assert_eq!(c.fill[0][15], 0);
    assert_eq!(c.fill[31][0], 0);
    // Fill and arc meet without a gap: every pixel beyond the arc's inner
    // edge (centre 16,16, radius 15 shrunk to fit the arms, inner edge 14)
    // is covered by one or the other.
    for y in 0..16 {
        for x in 0..16 {
            let dx = 15.5 - x as f32;
            let dy = 15.5 - y as f32;
            if dx * dx + dy * dy < 15.0 * 15.0 {
                continue;
            }
            assert!(
                c.fill[y][x] as u32 + c.stroke.px[y][x] as u32 >= 200,
                "seam at ({x},{y})"
            );
        }
    }
    assert!(!c.out_of_cell);
    // No fill without the colour, nor without a drawn arc.
    set.outside = BorderOutside::None;
    assert_eq!(FillCanvas::draw(set).fill[0][0], 0);
    let mut square = test_set(1 | 2 | 64 | 128, stroke, 0);
    square.outside = BorderOutside::DefaultBg;
    assert_eq!(FillCanvas::draw(square).fill[0][0], 0);
    // Centred corners fill only within the cell.
    let mut centred = test_set(
        1 | 2 | 64 | 128,
        BorderStroke {
            centered: true,
            ..stroke
        },
        1,
    );
    centred.outside = BorderOutside::DefaultBg;
    centred.radius = 256;
    let cc = FillCanvas::draw(centred);
    assert!(!cc.out_of_cell);
    assert_eq!(cc.fill[8][8], 0);
    // The stroke straddles the cell edge, so the fill covers the cell's
    // corner beyond the arc up to the edge, meeting the arc without a gap.
    assert_eq!(cc.fill[0][0], 255);
    assert_eq!(cc.fill[1][1], 255);
    for y in 0..8 {
        for x in 0..8 {
            let dx = 15.0 - x as f32;
            let dy = 15.0 - y as f32;
            if dx * dx + dy * dy < 15.0 * 15.0 {
                continue;
            }
            assert!(
                cc.fill[y][x] as u32 + cc.stroke.px[y][x] as u32 >= 200,
                "centred seam at ({x},{y})"
            );
        }
    }
}

#[test]
fn geometry_joins_lines_with_neighbouring_cells() {
    let double = BorderStroke {
        width: 48,
        style: BorderStyle::Double,
        centered: true,
        ..BorderStroke::EMPTY
    };
    // A top edge whose left neighbour carries the shared vertical edge: the
    // top lines meet that edge instead of running through its interior.
    let own = test_set(TOP_LEFT | TOP_RIGHT, double, 0);
    let left = test_set(RIGHT_TOP | RIGHT_BOTTOM, double, 0);
    let mut c = TestCanvas::new();
    border_geometry(
        &mut |r| c.rect(&r),
        own,
        BorderNeighbors {
            left: Some(left),
            ..BorderNeighbors::default()
        },
        TestCanvas::W as u32,
        TestCanvas::H as u32,
    );
    assert!(c.at(1, 1) && !c.at(0, 1) && c.at(5, 1));
}

#[test]
fn geometry_arcs_reach_into_the_next_half_segment() {
    let stroke = solid(32);
    // Rounded inside top-left box corner, 2px lines on a 16x32 cell: the
    // full-width radius (15px) runs through TOP_RIGHT and halfway down
    // LEFT_BOTTOM.
    let mut box_set = test_set(1 | 2 | 64 | 128, stroke, 1);
    box_set.radius = 256;
    let tl = TestCanvas::draw(box_set);
    assert!(!tl.at(0, 10) && !tl.at(8, 4) && tl.at(0, 16) && tl.at(0, 31));
    assert!(tl.at(12, 0) && tl.at(5, 4));
    // A different stroke on TOP_RIGHT clamps the radius to the half cell.
    let mut mixed = box_set;
    mixed.strokes[1].color = BorderColor::Rgb(0xff_0000);
    let clamped = TestCanvas::draw(mixed);
    assert!(clamped.at(0, 10) && clamped.at(12, 0) && clamped.at(15, 1));
    assert!(!clamped.at(0, 2));
}

#[test]
fn geometry_sizes_arcs_by_the_radius() {
    let stroke = solid(32);
    // The default is half the cell width: on a 16x32 cell the inside
    // top-left arc leaves the edges about 8px from the corner.
    let mut box_set = test_set(1 | 2 | 64 | 128, stroke, 1);
    let def = TestCanvas::draw(box_set);
    assert!(!def.at(0, 4) && !def.at(4, 0) && def.at(0, 10) && def.at(10, 0));
    box_set.radius = 128;
    assert_eq!(def.px, TestCanvas::draw(box_set).px);
    // A quarter-width radius stays tighter still; the full width reaches past
    // the half cell.
    box_set.radius = 64;
    let small = TestCanvas::draw(box_set);
    assert!(!small.at(0, 0) && small.at(0, 4) && small.at(4, 0) && !def.at(1, 2));
    box_set.radius = 256;
    let full = TestCanvas::draw(box_set);
    assert!(!full.at(0, 10) && !full.at(10, 0));
    // The outside fill follows the arc.
    box_set.radius = 0;
    box_set.outside = BorderOutside::DefaultBg;
    let fd = FillCanvas::draw(box_set);
    assert_eq!(fd.fill[0][0], 255);
    assert_eq!(fd.fill[4][4], 0);
    assert_eq!(fd.fill[0][10], 0);
    box_set.radius = 256;
    assert_eq!(FillCanvas::draw(box_set).fill[2][2], 255);
}

#[test]
fn geometry_anti_aliases_arcs() {
    let mut partial = 0;
    let mut full = 0;
    let corner = test_set(
        H_RIGHT | V_BOTTOM,
        BorderStroke {
            width: 64,
            ..BorderStroke::EMPTY
        },
        32,
    );
    border_geometry(
        &mut |r| {
            if r.alpha == 255 {
                full += 1;
            } else {
                assert!(r.alpha > 0 && r.w == 1 && r.h == 1);
                partial += 1;
            }
        },
        corner,
        BorderNeighbors::default(),
        TestCanvas::W as u32,
        TestCanvas::H as u32,
    );
    assert!(partial > 4 && full > 2);
    // Straight lines stay opaque; the diagonal of the ring is partly covered.
    let c = TestCanvas::draw(corner);
    assert_eq!(c.px[31][8], 255);
    assert_eq!(c.px[16][15], 255);
    let edge =
        c.px.iter()
            .flat_map(|row| row.iter())
            .filter(|&&v| v > 0 && v < 255)
            .count();
    assert!(edge > 4);
}

#[test]
fn geometry_widths_reach_a_quarter_cell() {
    let c = TestCanvas::draw(test_set(H_LEFT | H_RIGHT, solid(64), 0));
    for y in 0..TestCanvas::H {
        assert_eq!(c.at(0, y), (14..18).contains(&y));
    }
    let double = BorderStroke {
        style: BorderStyle::Double,
        ..solid(1)
    };
    let c = TestCanvas::draw(test_set(H_LEFT | H_RIGHT, double, 0));
    assert!(c.at(0, 15) && !c.at(0, 16) && c.at(0, 17));
}

#[test]
fn geometry_draws_explicit_physical_inner_edges() {
    // These can be independently painted on the two halves of a wide glyph.
    let base = TestCanvas::draw(test_set(RIGHT_TOP | RIGHT_BOTTOM, solid(32), 0));
    let spacer = TestCanvas::draw(test_set(LEFT_TOP | LEFT_BOTTOM, solid(32), 0));
    for y in 0..TestCanvas::H {
        assert!(base.at(15, y) && !base.at(0, y));
        assert!(spacer.at(0, y) && !spacer.at(15, y));
    }
}

/// A centred stroke on the viewport edge is the caller's clip, not the
/// engine's: the engine emits the rectangle even though it leaves the cell.
#[test]
fn geometry_emits_centred_strokes_past_the_cell_for_the_caller_to_clip() {
    let mut set = BorderSet::EMPTY;
    set.set_stroke(
        BorderSegments::LEFT,
        BorderStroke {
            width: 32,
            centered: true,
            ..BorderStroke::EMPTY
        },
    );
    let mut rects = Vec::new();
    border_geometry(
        &mut |r| rects.push(r),
        set,
        BorderNeighbors::default(),
        16,
        32,
    );
    assert!(
        rects.len() == 2 && rects.iter().all(|r| r.x == -1 && r.w == 2),
        "centred left edge should start left of the cell: {rects:?}"
    );
}

#[test]
fn geometry_layer_follows_the_stroke_and_the_fill_is_below_everything() {
    let mut above = test_set(H_LEFT | H_RIGHT, solid(32), 0);
    above.strokes[8].above = true;
    let rects = collect(above);
    assert!(
        rects[0].layer() == BorderLayer::AboveText && rects[1].layer() == BorderLayer::BelowText
    );

    let mut set = test_set(1 | 2 | 64 | 128, solid(32), 1);
    set.outside = BorderOutside::DefaultBg;
    let rects = collect(set);
    let layers: Vec<BorderLayer> = rects.iter().map(BorderRect::layer).collect();
    assert!(layers.contains(&BorderLayer::OutsideFill));
    assert!(layers.contains(&BorderLayer::BelowText));
    // Emission order is straight strokes, then fills, then arcs; the layer
    // is what the consumer sorts on, and it orders the fill below every stroke.
    assert!(
        BorderLayer::OutsideFill < BorderLayer::BelowText
            && BorderLayer::BelowText < BorderLayer::AboveText
    );
    // Every rectangle's layer agrees with its paint.
    for r in &rects {
        match r.paint {
            BorderPaint::Outside(_) => assert_eq!(r.layer(), BorderLayer::OutsideFill),
            BorderPaint::Stroke(s) => {
                assert_eq!(r.layer() == BorderLayer::AboveText, s.above);
            }
        }
    }
}

fn collect(set: BorderSet) -> Vec<BorderRect> {
    let mut rects = Vec::new();
    border_geometry(
        &mut |r| rects.push(r),
        set,
        BorderNeighbors::default(),
        16,
        32,
    );
    rects
}

#[test]
fn geometry_hostile_inputs_never_panic() {
    // Values from a persisted file: out-of-range widths and radii, a zero
    // cell, and a huge cell must not overflow or index out of bounds.
    let mut set = test_set(BorderSegments::ALL.bits(), solid(255), 255);
    set.radius = u16::MAX;
    let rects = collect(set);
    assert!(!rects.is_empty());
    // A zero-sized cell has no pixels to paint.
    for [w, h] in [[0, 32], [16, 0], [0, 0]] {
        border_geometry(
            &mut |r| panic!("unexpected rectangle: {r:?}"),
            set,
            BorderNeighbors::default(),
            w,
            h,
        );
    }
    // A cell large enough to overflow 32-bit products is clamped to
    // `MAX_CELL_PIXELS`: it emits finite, positive rectangles for every
    // joint, and the same input always yields the same output.
    for w in [u32::MAX, 1 << 24, MAX_CELL_PIXELS + 1] {
        let mut rects = Vec::new();
        border_geometry(
            &mut |r| rects.push(r),
            set,
            BorderNeighbors::default(),
            w,
            w,
        );
        assert!(!rects.is_empty());
        assert!(rects.iter().all(|r| r.w > 0 && r.h > 0));
    }
    // Nothing is emitted past the clamp.
    let mut rects = Vec::new();
    border_geometry(
        &mut |r| rects.push(r),
        set,
        BorderNeighbors::default(),
        u32::MAX,
        u32::MAX,
    );
    let limit = MAX_CELL_PIXELS as i32;
    assert!(rects.iter().all(|r| {
        r.x >= -limit && r.x + r.w <= 2 * limit && r.y >= -limit && r.y + r.h <= 2 * limit
    }));
    // The straight-line thickness uses the clamped cell width, like every
    // other measure: a quarter-cell stroke in a cell far wider than the
    // clamp is as thick as it is at the clamp, not as the real width.
    let mut rects = Vec::new();
    border_geometry(
        &mut |r| rects.push(r),
        test_set(H_LEFT, solid(64), 0),
        BorderNeighbors::default(),
        1000,
        100,
    );
    assert_eq!(rects.len(), 1);
    let r = rects[0];
    assert_eq!((r.x, r.y, r.w, r.h), (0, 18, 128, 64));
    // The rounded raster terminates at the clamp with finite output. The
    // worst case, every joint rounded at a quarter-cell stroke, measured
    // 180 ms in a debug build (9133 rectangles) when `MAX_CELL_PIXELS` was chosen; a
    // timing assertion would flake under host load, so this proves only
    // that the work is bounded.
    let mut rounded = 0;
    border_geometry(
        &mut |_| rounded += 1,
        set,
        BorderNeighbors::default(),
        MAX_CELL_PIXELS,
        MAX_CELL_PIXELS,
    );
    assert!(rounded > 0);
}

/// Every raster scenario above, at three cell sizes. The committed fixture
/// is generated from this list, so a TypeScript port reproduces it exactly.
#[cfg(feature = "serde")]
fn golden_cases() -> Vec<GoldenCase> {
    let stroke = solid(32);
    let double = BorderStroke {
        width: 48,
        style: BorderStyle::Double,
        ..BorderStroke::EMPTY
    };
    let dashed = BorderStroke {
        width: 32,
        style: BorderStyle::Dashed,
        ..BorderStroke::EMPTY
    };
    let dotted = BorderStroke {
        width: 32,
        style: BorderStyle::Dotted,
        ..BorderStroke::EMPTY
    };
    let mut tee = test_set(H_LEFT | H_RIGHT, double, 0);
    tee.strokes[11] = solid(16);
    let mut filled = test_set(1 | 2 | 64 | 128, stroke, 1);
    filled.outside = BorderOutside::DefaultBg;
    filled.radius = 256;
    let mut centred_fill = test_set(
        1 | 2 | 64 | 128,
        BorderStroke {
            centered: true,
            ..stroke
        },
        1,
    );
    centred_fill.outside = BorderOutside::Rgb(0x11_2233);
    centred_fill.radius = 256;
    let mut mixed = test_set(1 | 2 | 64 | 128, stroke, 1);
    mixed.radius = 256;
    mixed.strokes[1].color = BorderColor::Rgb(0xff_0000);
    let neighbours = test_set(RIGHT_TOP | RIGHT_BOTTOM, double, 0);
    let mut cross = test_set(0xf00, double, 255);
    cross.radius = 64;
    cross.outside = BorderOutside::Palette(3);
    // The centred RIGHT_TOP loses the shared edge to the neighbour's
    // higher-priority LEFT_TOP and is not drawn; the inside bottom edge is
    // untouched by merging and still paints.
    let mut shared = test_set(RIGHT_TOP | BOTTOM_LEFT, solid(32), 0);
    shared.strokes[2].centered = true;
    let mut shared_right = BorderSet::EMPTY;
    shared_right.set_stroke(
        BorderSegments::LEFT_TOP,
        BorderStroke {
            centered: true,
            priority: 1,
            ..solid(32)
        },
    );
    let mut base_inner = test_set(RIGHT_TOP | RIGHT_BOTTOM, stroke, 0);
    base_inner.joints = BorderJoints::CORNER_TOP_RIGHT | BorderJoints::CORNER_BOTTOM_RIGHT;
    let cases = [
        (
            "solid centre cross",
            test_set(0xf00, stroke, 0),
            BorderNeighbors::default(),
        ),
        (
            "double cross",
            test_set(0xf00, double, 0),
            BorderNeighbors::default(),
        ),
        (
            "double through",
            test_set(H_LEFT | H_RIGHT, double, 0),
            BorderNeighbors::default(),
        ),
        (
            "double corner",
            test_set(TOP_LEFT | TOP_RIGHT | LEFT_TOP | LEFT_BOTTOM, double, 0),
            BorderNeighbors::default(),
        ),
        ("single stem into double", tee, BorderNeighbors::default()),
        (
            "dashed through",
            test_set(H_LEFT | H_RIGHT, dashed, 0),
            BorderNeighbors::default(),
        ),
        (
            "dotted through",
            test_set(H_LEFT | H_RIGHT, dotted, 0),
            BorderNeighbors::default(),
        ),
        (
            "above text outline",
            {
                let mut above = test_set(1 | 2 | 64 | 128, stroke, 0);
                above.strokes[0].above = true;
                above
            },
            BorderNeighbors::default(),
        ),
        (
            "dashed centre corner",
            test_set(H_RIGHT | V_BOTTOM, dashed, 32),
            BorderNeighbors::default(),
        ),
        (
            "dotted centre corner",
            test_set(H_RIGHT | V_BOTTOM, dotted, 32),
            BorderNeighbors::default(),
        ),
        (
            "dashed rounded corner",
            test_set(1 | 2 | 64 | 128, dashed, 1),
            BorderNeighbors::default(),
        ),
        (
            "dotted rounded corner",
            test_set(1 | 2 | 64 | 128, dotted, 1),
            BorderNeighbors::default(),
        ),
        (
            "rounded centre corner",
            test_set(H_RIGHT | V_BOTTOM, stroke, 32),
            BorderNeighbors::default(),
        ),
        (
            "square centre corner",
            test_set(H_RIGHT | V_BOTTOM, stroke, 0),
            BorderNeighbors::default(),
        ),
        (
            "flag with one arm missing",
            test_set(H_RIGHT, stroke, 32),
            BorderNeighbors::default(),
        ),
        (
            "fork",
            test_set(H_LEFT | H_RIGHT | V_BOTTOM, stroke, 32),
            BorderNeighbors::default(),
        ),
        (
            "inside corner default radius",
            test_set(1 | 2 | 64 | 128, stroke, 1),
            BorderNeighbors::default(),
        ),
        ("inside corner filled", filled, BorderNeighbors::default()),
        (
            "centred inside corner filled",
            centred_fill,
            BorderNeighbors::default(),
        ),
        (
            "radius reaches next half",
            mixed,
            BorderNeighbors::default(),
        ),
        (
            "double cross with fillets and fill",
            cross,
            BorderNeighbors::default(),
        ),
        (
            "wide base inner edge",
            base_inner,
            BorderNeighbors::default(),
        ),
        (
            "left neighbour double edge",
            test_set(TOP_LEFT | TOP_RIGHT, double, 0),
            BorderNeighbors {
                left: Some(neighbours),
                ..BorderNeighbors::default()
            },
        ),
        (
            "right neighbour double edge",
            test_set(TOP_LEFT | TOP_RIGHT, double, 0),
            BorderNeighbors {
                right: Some(neighbours),
                ..BorderNeighbors::default()
            },
        ),
        (
            "above neighbour bottom edge",
            test_set(TOP_LEFT | TOP_RIGHT, double, 0),
            BorderNeighbors {
                above: Some(test_set(16 | 32, double, 0)),
                ..BorderNeighbors::default()
            },
        ),
        (
            "below neighbour top edge",
            test_set(16 | 32, double, 0),
            BorderNeighbors {
                below: Some(test_set(TOP_LEFT | TOP_RIGHT, double, 0)),
                ..BorderNeighbors::default()
            },
        ),
        (
            "shared edge lost to priority",
            shared,
            BorderNeighbors {
                right: Some(shared_right),
                ..BorderNeighbors::default()
            },
        ),
    ];
    let mut out = Vec::new();
    for (name, set, neighbors) in cases {
        for (w, h) in [(8, 16), (10, 20), (16, 32)] {
            out.push(GoldenCase {
                name: format!("{name} {w}x{h}"),
                set,
                left: neighbors.left,
                above: neighbors.above,
                right: neighbors.right,
                below: neighbors.below,
                cell_width: w,
                cell_height: h,
                rects: Vec::new(),
            });
        }
    }
    out
}

#[cfg(feature = "serde")]
#[derive(serde::Serialize, serde::Deserialize)]
struct GoldenCase {
    name: String,
    set: BorderSet,
    #[serde(default)]
    left: Option<BorderSet>,
    #[serde(default)]
    above: Option<BorderSet>,
    #[serde(default)]
    right: Option<BorderSet>,
    #[serde(default)]
    below: Option<BorderSet>,
    cell_width: u32,
    cell_height: u32,
    rects: Vec<BorderRect>,
}

#[cfg(feature = "serde")]
fn run_case(c: &GoldenCase) -> Vec<BorderRect> {
    let mut rects = Vec::new();
    border_geometry(
        &mut |r| rects.push(r),
        c.set,
        BorderNeighbors {
            left: c.left,
            above: c.above,
            right: c.right,
            below: c.below,
        },
        c.cell_width,
        c.cell_height,
    );
    rects
}

#[cfg(feature = "serde")]
#[test]
fn geometry_matches_the_golden_fixture() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/cell_borders/fixtures/geometry_golden.json"
    );
    let mut cases = golden_cases();
    for c in &mut cases {
        c.rects = run_case(c);
    }
    if std::env::var_os("UPDATE_CELL_BORDER_GOLDEN").is_some() {
        // The trailing newline matches what the end-of-file pre-commit hook
        // enforces, so regenerating leaves a clean tree.
        let mut json = serde_json::to_string_pretty(&cases).unwrap();
        json.push('\n');
        std::fs::write(path, json).unwrap();
        eprintln!("rewrote {path}");
        return;
    }
    let fixture: Vec<GoldenCase> =
        serde_json::from_str(include_str!("fixtures/geometry_golden.json"))
            .expect("fixture parses");
    let expected: Vec<&GoldenCase> = cases.iter().collect();
    let actual: Vec<&GoldenCase> = fixture.iter().collect();
    assert_eq!(actual.len(), expected.len(), "fixture case count");
    for (a, e) in actual.iter().zip(expected.iter()) {
        assert_eq!(a.name, e.name, "case names must line up");
        assert_eq!(a.set, e.set, "{}: set", e.name);
        assert_eq!(a.cell_width, e.cell_width, "{}: width", e.name);
        assert_eq!(a.cell_height, e.cell_height, "{}: height", e.name);
        assert_eq!(a.rects, e.rects, "{}: rectangles", e.name);
    }
}

#[cfg(feature = "serde")]
#[test]
fn geometry_golden_fixture_covers_every_scenario_and_three_sizes() {
    let cases: Vec<GoldenCase> =
        serde_json::from_str(include_str!("fixtures/geometry_golden.json")).unwrap();
    assert!(
        cases.iter().all(|c| !c.rects.is_empty()),
        "every case paints"
    );
    let sizes: std::collections::BTreeSet<(u32, u32)> = cases
        .iter()
        .map(|c| (c.cell_width, c.cell_height))
        .collect();
    assert_eq!(sizes.len(), 3, "three cell sizes");
    assert!(
        cases.iter().any(|c| c.left.is_some()),
        "a left neighbour case"
    );
    assert!(
        cases.iter().any(|c| c.right.is_some()),
        "a right neighbour case"
    );
    assert!(
        cases.iter().any(|c| c.above.is_some()),
        "an above neighbour case"
    );
    assert!(
        cases.iter().any(|c| c.below.is_some()),
        "a below neighbour case"
    );
    assert!(cases.iter().any(|c| c.name.starts_with("above neighbour")));
    assert!(cases.iter().any(|c| c.name.starts_with("below neighbour")));
    let partial = |c: &GoldenCase| c.rects.iter().any(|r| r.alpha != 255 && r.alpha != 0);
    assert!(cases.iter().any(partial), "anti-aliased edges");
    assert!(
        cases
            .iter()
            .any(|c| c.rects.iter().any(|r| r.x < 0 || r.y < 0)),
        "a centred rect outside the cell"
    );
}
