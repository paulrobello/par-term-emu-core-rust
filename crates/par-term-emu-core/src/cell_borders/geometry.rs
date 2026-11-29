//! Shared border geometry: the rectangles that draw one cell's borders.
//!
//! [`border_geometry`] is a pure function of a cell's [`BorderSet`], its four
//! neighbours' sets and the cell size in device pixels. It emits every
//! rectangle to paint, in paint order, and depends on no terminal, grid or
//! I/O type. Every rasteriser calls it: the CPU screenshot renderer, par-term's
//! GPU quad emitter and the web terminal's TypeScript port, which is pinned to
//! `fixtures/geometry_golden.json`, generated from this engine.
//!
//! The rules come from the cell border protocol's "Strokes", "Shared edges"
//! and "Joints" sections, ported from the reference implementation:
//!
//! - Width is measured against the cell width for both orientations, with a
//!   one-pixel minimum. A double stroke is at least three pixels.
//! - Dashes and dots repeat per half segment, so they line up across cells
//!   with no phase state.
//! - Where segments meet, lines join the way the matching Unicode
//!   box-drawing characters do: double meets double outer to outer and inner
//!   to inner, and a single line meeting a double line from the side stops at
//!   its nearer side. The neighbours' arms count, so joins run across cell
//!   edges.
//! - A rounded quadrant counts only when this cell draws both of its arms
//!   after shared-edge merging. The arc takes the horizontal arm's stroke, is
//!   clamped to the cell and to the arms present, and continues into the next
//!   collinear half segment when that segment has the identical stroke.
//! - The outside colour fills the corner an arc cuts off, on its own layer
//!   below every stroke.
//!
//! Coordinates are device pixels relative to the cell's top-left. A centred
//! stroke straddles the cell edge, so rectangles may have negative coordinates
//! or extend past the cell; **the caller clips to the viewport**.

use super::{resolve_shared_edges, BorderOutside, BorderSet, BorderStroke, BorderStyle};

/// Half the cell width, close to typical window corner radii: the radius a
/// set uses when its `radius` is 0.
pub const DEFAULT_RADIUS: u16 = 128;

/// The largest cell dimension, in device pixels, the engine rasterizes. A
/// larger `cell_width` or `cell_height` is clamped to this value.
///
/// The arc and fill rasterisers walk every pixel of the corner square with a
/// 4x4 sample grid, and the arc radius is at most the smaller cell
/// dimension, so the work grows with the square of the cell size. A real
/// terminal cell is a few dozen pixels and even a triple-scale one stays
/// under this bound, so no legitimate caller is affected, while a hostile
/// value from a persisted file costs at most a bounded amount of work: the
/// worst case, every joint rounded at a quarter-cell stroke, measures in the
/// tens of milliseconds in a debug build. Every `i32` product also fits
/// below this bound. This guard is not in the reference implementation.
pub const MAX_CELL_PIXELS: u32 = 256;

/// One solid rectangle of border paint, in pixels relative to the owning
/// cell. `alpha` is coverage: 255 except on anti-aliased arc edges, where it
/// is 1..=254.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BorderRect {
    /// Left edge in device pixels from the cell's left edge; may be negative.
    pub x: i32,
    /// Top edge in device pixels from the cell's top edge; may be negative.
    pub y: i32,
    /// Width in device pixels, always positive.
    pub w: i32,
    /// Height in device pixels, always positive.
    pub h: i32,
    /// What to paint the rectangle with.
    pub paint: BorderPaint,
    /// Coverage, 0..=255. 255 except on anti-aliased arc edges.
    pub alpha: u8,
}

impl BorderRect {
    /// The layer this rectangle paints on. The outside fill draws above cell
    /// backgrounds and below text and both border layers; a stroke draws
    /// below or above text as its [`BorderStroke::above`] says.
    pub fn layer(&self) -> BorderLayer {
        match self.paint {
            BorderPaint::Outside(_) => BorderLayer::OutsideFill,
            BorderPaint::Stroke(stroke) => {
                if stroke.above {
                    BorderLayer::AboveText
                } else {
                    BorderLayer::BelowText
                }
            }
        }
    }
}

/// What a [`BorderRect`] paints with: a segment's stroke, or the outside
/// colour filling the corner a rounded joint cuts off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum BorderPaint {
    /// A stroke, with its colour, width and line style.
    Stroke(BorderStroke),
    /// The cell's outside colour, resolved at draw time like palette colours.
    Outside(BorderOutside),
}

/// The paint layer a [`BorderRect`] belongs to, lowest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum BorderLayer {
    /// The outside fill: above cell backgrounds, below text and every stroke.
    #[default]
    OutsideFill,
    /// Strokes with `LAYER 0`: above backgrounds, below text.
    BelowText,
    /// Strokes with `LAYER 1`: above text.
    AboveText,
}

/// The border sets of the four neighbouring cells. Lines join across cell
/// edges, so joint geometry looks at the arms of neighbouring cells too.
/// `None` means the neighbour has no borders (or there is no neighbour).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BorderNeighbors {
    /// The cell one column to the left.
    pub left: Option<BorderSet>,
    /// The cell one column to the right.
    pub right: Option<BorderSet>,
    /// The cell one row above.
    pub above: Option<BorderSet>,
    /// The cell one row below.
    pub below: Option<BorderSet>,
}

/// Device-pixel thickness of a stroke: its width in 1/256 of the cell width,
/// rounded to nearest, at least one pixel. A double stroke needs at least
/// three (two lines and a gap).
pub fn stroke_thickness(stroke: BorderStroke, cell_width: u32) -> i32 {
    let t = ((u64::from(cell_width) * u64::from(stroke.width) + 128) / 256) as i32;
    if stroke.style == BorderStyle::Double {
        t.max(3)
    } else {
        t.max(1)
    }
}

/// The parallel lines of a stroke as `[start, end)` offsets across its
/// thickness, at most two. A single line is one run of the full thickness.
pub fn stroke_lines(stroke: BorderStroke, t: i32) -> Vec<[i32; 2]> {
    if stroke.style != BorderStyle::Double {
        return vec![[0, t]];
    }
    let l = 1.max((t + 1) / 3);
    vec![[0, l], [t - l, t]]
}

/// Each segment runs between two of the cell's nine joint points, given as
/// `(column, row)` on a 3x3 lattice of edges and centrelines, in increasing
/// order.
const ARMS: [[(i32, i32); 2]; 12] = [
    [(0, 0), (1, 0)],
    [(1, 0), (2, 0)],
    [(2, 0), (2, 1)],
    [(2, 1), (2, 2)],
    [(0, 2), (1, 2)],
    [(1, 2), (2, 2)],
    [(0, 0), (0, 1)],
    [(0, 1), (0, 2)],
    [(0, 1), (1, 1)],
    [(1, 1), (2, 1)],
    [(1, 0), (1, 1)],
    [(1, 1), (1, 2)],
];

/// Joint flag bit to `(joint index, quadrant)`. Quadrant `q` lies between
/// directions `q` and `q + 1`, with directions 0 `+x`, 1 `+y`, 2 `-x`,
/// 3 `-y`.
const JOINT_FLAGS: [(usize, u8); 8] = [
    (0, 0),
    (2, 1),
    (8, 2),
    (6, 3),
    (4, 3),
    (4, 0),
    (4, 1),
    (4, 2),
];

fn horizontal(index: usize) -> bool {
    ARMS[index][0].1 == ARMS[index][1].1
}

/// One coordinate of a lattice point: 0 the column, 1 the row.
fn lattice(point: (i32, i32), axis: usize) -> i32 {
    if axis == 0 {
        point.0
    } else {
        point.1
    }
}

/// Position of a lattice coordinate along an axis of `size` pixels.
fn nominal(k: i32, size: i32) -> i32 {
    match k {
        0 => 0,
        1 => size / 2,
        _ => size,
    }
}

/// Start of a stroke's band across its own axis, relative to the cell.
fn band_start(index: usize, stroke: BorderStroke, w: i32, h: i32) -> i32 {
    let t = stroke_thickness(stroke, w.max(0) as u32);
    let half = t / 2;
    let horiz = horizontal(index);
    let size = if horiz { h } else { w };
    let edge = if horiz {
        ARMS[index][0].1
    } else {
        ARMS[index][0].0
    };
    match edge {
        1 => size / 2 - half,
        0 => {
            if stroke.centered {
                -half
            } else {
                0
            }
        }
        _ => {
            if stroke.centered {
                size - half
            } else {
                size - t
            }
        }
    }
}

/// One arm meeting at a joint: its stroke, where its band starts across its
/// own axis, its thickness, and its own segment index when this cell draws it.
#[derive(Clone, Copy)]
struct Slot {
    stroke: BorderStroke,
    lo: i32,
    t: i32,
    own: Option<u8>,
}

type Joint = [Option<Slot>; 4];

fn direction(from: (i32, i32), to: (i32, i32)) -> u8 {
    if to.0 > from.0 {
        0
    } else if to.1 > from.1 {
        1
    } else if to.0 < from.0 {
        2
    } else {
        3
    }
}

/// The direction a quarter turn clockwise from `d`: the reference's wrapping
/// `+%` on its 2-bit direction type.
fn next_direction(d: u8) -> u8 {
    (d + 1) % 4
}

/// The arms meeting at each of this cell's joints. Own arms come first, then
/// the neighbours', so an own arm keeps its slot against a neighbour's.
fn collect(set: BorderSet, n: BorderNeighbors, w: i32, h: i32) -> [Joint; 9] {
    let mut out: [Joint; 9] = [[None; 4]; 9];
    let cells: [(Option<BorderSet>, i32, i32); 5] = [
        (Some(set), 0, 0),
        (n.left, -1, 0),
        (n.right, 1, 0),
        (n.above, 0, -1),
        (n.below, 0, 1),
    ];
    for (ci, (cell, dx, dy)) in cells.into_iter().enumerate() {
        let Some(set) = cell else { continue };
        for (i, s) in set.strokes.iter().enumerate() {
            if s.width == 0 {
                continue;
            }
            let mut lo = band_start(i, *s, w, h);
            lo += if horizontal(i) { dy * h } else { dx * w };
            for end in 0..2 {
                let p = ARMS[i][end];
                let gx = dx * 2 + p.0;
                let gy = dy * 2 + p.1;
                if !(0..=2).contains(&gx) || !(0..=2).contains(&gy) {
                    continue;
                }
                let d = direction(p, ARMS[i][1 - end]);
                let slot = &mut out[(gy * 3 + gx) as usize][d as usize];
                if slot.is_none() {
                    *slot = Some(Slot {
                        stroke: *s,
                        lo,
                        t: stroke_thickness(*s, w.max(0) as u32),
                        own: (ci == 0).then_some(i as u8),
                    });
                }
            }
        }
    }
    out
}

/// Where a line of the arm leaving `joint` in direction `d` begins. `sides`
/// are the perpendicular directions the line faces: one for each line of a
/// double stroke, both for a single line.
fn arm_end(joint: Joint, d: u8, sides: &[u8], start: i32) -> i32 {
    let positive = d < 2;
    let opposite = joint[((d + 2) % 4) as usize];
    let mut best: Option<i32> = None;
    for &s in sides {
        let e = if let Some(p) = joint[s as usize] {
            // Meet the perpendicular's nearer line, keeping a double interior open.
            let ls = stroke_lines(p.stroke, p.t);
            if positive {
                p.lo + ls[ls.len() - 1][0]
            } else {
                p.lo + ls[0][1]
            }
        } else if opposite.is_some() {
            start
        } else if let Some(p) = joint[((s + 2) % 4) as usize] {
            // An outer corner line covers the whole perpendicular.
            if positive {
                p.lo
            } else {
                p.lo + p.t
            }
        } else {
            start
        };
        best = Some(match best {
            Some(b) => {
                if positive {
                    b.min(e)
                } else {
                    b.max(e)
                }
            }
            None => e,
        });
    }
    best.unwrap_or(start)
}
/// A rounded quadrant: the arms it shortens and the ring it draws.
#[derive(Clone, Copy)]
struct Arc {
    hs: Slot,
    vs: Slot,
    hd: u8,
    vd: u8,
    r: i32,
    stroke: BorderStroke,
    /// Horizontal then vertical arm: up to two collinear segments of this
    /// cell that the arc replaces up to `cut`, unless a line runs straight
    /// through the joint.
    arms: [ArcArm; 2],
}

/// The collinear segments an arc shortens, and where the arm stops.
#[derive(Clone, Copy)]
struct ArcArm {
    segs: [Option<usize>; 2],
    cut: i32,
    positive: bool,
}

impl ArcArm {
    const EMPTY: Self = Self {
        segs: [None, None],
        cut: 0,
        positive: true,
    };
}

/// The radius is `radius` (or the default) in 1/256 of the cell width, at
/// most the smaller cell dimension. It may reach into the next collinear half
/// segment when the cell draws it with the same stroke, and shrinks to fit
/// the arms otherwise.
///
/// Returns `None` when either arm is not this cell's own. [`border_geometry`]
/// only plans arcs whose arms are, so this guards persisted data instead of
/// panicking the way the reference does.
fn plan_arc(
    joints: [Joint; 9],
    drawn: &[BorderStroke; 12],
    j: usize,
    q: u8,
    w: i32,
    h: i32,
    radius: u16,
) -> Option<Arc> {
    let hd = if q.is_multiple_of(2) {
        q
    } else {
        next_direction(q)
    };
    let vd = if q.is_multiple_of(2) {
        next_direction(q)
    } else {
        q
    };
    let hs = joints[j][hd as usize]?;
    let vs = joints[j][vd as usize]?;
    let radius = if radius == 0 { DEFAULT_RADIUS } else { radius };
    let requested = (i64::from(w) * i64::from(radius) + 128) / 256;
    let r = w
        .min(h)
        .min(requested.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32);
    let mut out = Arc {
        hs,
        vs,
        hd,
        vd,
        r,
        stroke: *drawn.get(hs.own? as usize)?,
        arms: [ArcArm::EMPTY; 2],
    };
    let point = ((j % 3) as i32, (j / 3) as i32);
    for (k, (d, s, perp)) in [(hd, hs, vs), (vd, vs, hs)].into_iter().enumerate() {
        let seg = s.own? as usize;
        let axis = k;
        let size = if k == 0 { w } else { h };
        // The far end of the arm, extended by an identical continuation.
        let mut far = if ARMS[seg][0] == point {
            ARMS[seg][1]
        } else {
            ARMS[seg][0]
        };
        let mut cont = None;
        if lattice(far, axis) == 1 {
            if let Some(c) = joints[(far.1 * 3 + far.0) as usize][d as usize] {
                if let Some(ci) = c.own {
                    if drawn[ci as usize] == drawn[seg] {
                        cont = Some(ci as usize);
                        far = if axis == 0 {
                            (far.0 + if d < 2 { 1 } else { -1 }, far.1)
                        } else {
                            (far.0, far.1 + if d < 2 { 1 } else { -1 })
                        };
                    }
                }
            }
        }
        // Twice the distance from the perpendicular's centreline to the far end.
        let centre2 = 2 * i64::from(perp.lo) + i64::from(perp.t);
        let avail2 = (2 * i64::from(nominal(lattice(far, axis), size)) - centre2).abs();
        out.r = out.r.min((avail2 / 2).clamp(0, i64::from(i32::MAX)) as i32);
        if joints[j][((d + 2) % 4) as usize].is_none() {
            out.arms[k] = ArcArm {
                segs: [Some(seg), cont],
                cut: 0,
                positive: d < 2,
            };
        }
    }
    out.r = out.r.max(1);
    for (arm, perp) in out.arms.iter_mut().zip([vs, hs]) {
        // Cover the tangent pixel fully; the arc's partial pixel sits on it.
        let twice = 2 * i64::from(perp.lo)
            + i64::from(perp.t)
            + if arm.positive {
                2 * i64::from(out.r)
            } else {
                -2 * i64::from(out.r)
            };
        let cut = if arm.positive {
            twice.div_euclid(2)
        } else {
            -(-twice).div_euclid(2)
        };
        arm.cut = cut.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    }
    Some(out)
}

/// The arc's centre and its signs along each axis.
fn arc_origin(a: &Arc) -> Sampler {
    let sx = if a.hd == 0 { 1.0 } else { -1.0 };
    let sy = if a.vd == 1 { 1.0 } else { -1.0 };
    let rf = a.r as f32;
    let ox = (2 * a.vs.lo + a.vs.t) as f32 / 2.0 + sx * rf;
    let oy = (2 * a.hs.lo + a.hs.t) as f32 / 2.0 + sy * rf;
    Sampler { ox, oy, sx, sy }
}

/// The pixel bounds `[left, right, top, bottom)` of the square between the
/// arc's centre and its outer edge.
fn arc_bounds(s: &Sampler, rout: f32) -> (i32, i32, i32, i32) {
    let xs = [s.ox, s.ox - s.sx * rout];
    let ys = [s.oy, s.oy - s.sy * rout];
    (
        clamp_pixel(xs[0].min(xs[1]).floor()),
        clamp_pixel(xs[0].max(xs[1]).ceil()),
        clamp_pixel(ys[0].min(ys[1]).floor()),
        clamp_pixel(ys[0].max(ys[1]).ceil()),
    )
}

/// Emit the solid rectangles that draw one cell's borders. `raw` is the
/// cell's border set, `drawn` its strokes after shared-edge resolution.
fn emit_geometry(
    sink: &mut impl FnMut(BorderRect),
    raw: BorderSet,
    drawn: [BorderStroke; 12],
    neighbors: BorderNeighbors,
    cell_width: u32,
    cell_height: u32,
) {
    // Clamp so every product below fits an i32 and every pixel loop is
    // bounded: a cell this large is not a terminal, and the rectangles stay
    // finite. See `MAX_CELL_PIXELS`.
    let w = cell_width.min(MAX_CELL_PIXELS) as i32;
    let h = cell_height.min(MAX_CELL_PIXELS) as i32;
    if w == 0 || h == 0 {
        return;
    }
    let joints = collect(raw, neighbors, w, h);

    // A rounded quadrant counts only when this cell draws both of its arms.
    let mut rounded = [0u8; 9];
    for (bit, (j, q)) in JOINT_FLAGS.iter().enumerate() {
        if raw.joints.bits() & (1 << bit) == 0 {
            continue;
        }
        let (Some(a), Some(b)) = (
            joints[*j][*q as usize],
            joints[*j][next_direction(*q) as usize],
        ) else {
            continue;
        };
        let (Some(ai), Some(bi)) = (a.own, b.own) else {
            continue;
        };
        if drawn[ai as usize].width == 0 || drawn[bi as usize].width == 0 {
            continue;
        }
        rounded[*j] |= 1 << q;
    }

    let mut arcs: Vec<Arc> = Vec::with_capacity(8);
    for (j, &mask) in rounded.iter().enumerate() {
        for qi in 0..4u8 {
            if mask >> qi & 1 == 0 {
                continue;
            }
            if let Some(a) = plan_arc(joints, &drawn, j, qi, w, h, raw.radius) {
                arcs.push(a);
            }
        }
    }

    for (i, &s) in drawn.iter().enumerate() {
        if s.width == 0 {
            continue;
        }
        let t = stroke_thickness(s, cell_width);
        let lo = band_start(i, s, w, h);
        let (pa, pb) = (ARMS[i][0], ARMS[i][1]);
        let d = direction(pa, pb);
        let horiz = horizontal(i);
        let axis = usize::from(!horiz);
        let size = if horiz { w } else { h };
        let na = nominal(lattice(pa, axis), size);
        let nb = nominal(lattice(pb, axis), size);
        let ja = (pa.1 * 3 + pa.0) as usize;
        let jb = (pb.1 * 3 + pb.0) as usize;
        let ls = stroke_lines(s, t);
        let both = if horiz { [3u8, 1u8] } else { [2u8, 0u8] };
        for k in 0..ls.len() {
            let sides: &[u8] = if ls.len() == 1 {
                &both
            } else {
                &both[k..k + 1]
            };
            let full = match s.style {
                BorderStyle::Solid | BorderStyle::Double => [
                    arm_end(joints[ja], d, sides, na),
                    arm_end(joints[jb], (d + 2) % 4, sides, nb),
                ],
                BorderStyle::Dashed => [na + (nb - na) / 4, nb - (nb - na) / 4],
                BorderStyle::Dotted => {
                    let a = (na + nb) / 2 - t / 2;
                    [a, a + t]
                }
            };
            let mut cut = full;
            for a in &arcs {
                for arm in &a.arms {
                    if !arm.segs.contains(&Some(i)) {
                        continue;
                    }
                    if arm.positive {
                        cut[0] = cut[0].max(arm.cut);
                    } else {
                        cut[1] = cut[1].min(arm.cut);
                    }
                }
            }
            if cut[1] <= cut[0] {
                continue;
            }
            let across = [lo + ls[k][0], ls[k][1] - ls[k][0]];
            let paint = BorderPaint::Stroke(s);
            let rect = if horiz {
                BorderRect {
                    x: cut[0],
                    y: across[0],
                    w: cut[1] - cut[0],
                    h: across[1],
                    paint,
                    alpha: 255,
                }
            } else {
                BorderRect {
                    x: across[0],
                    y: cut[0],
                    w: across[1],
                    h: cut[1] - cut[0],
                    paint,
                    alpha: 255,
                }
            };
            sink(rect);
        }
    }

    if raw.outside != BorderOutside::None {
        for a in &arcs {
            fill(sink, a, raw.outside, w, h);
        }
    }
    for a in &arcs {
        arc(sink, a);
    }
}

/// Emit every rectangle that draws one cell's borders, in paint order.
///
/// The set's strokes are resolved against the neighbours' with
/// [`resolve_shared_edges`], then drawn: straight lines first, segment by
/// segment in bit order, then every outside fill, then every arc. A zero
/// cell size emits nothing.
pub fn border_geometry(
    sink: &mut impl FnMut(BorderRect),
    set: BorderSet,
    neighbors: BorderNeighbors,
    cell_width: u32,
    cell_height: u32,
) {
    let drawn = resolve_shared_edges(
        set,
        neighbors.left,
        neighbors.right,
        neighbors.above,
        neighbors.below,
    );
    emit_geometry(sink, set, drawn, neighbors, cell_width, cell_height);
}

/// A rectangle of `paint` at coverage `alpha`.
fn rect(x: i32, y: i32, w: i32, h: i32, paint: BorderPaint, alpha: u8) -> BorderRect {
    BorderRect {
        x,
        y,
        w,
        h,
        paint,
        alpha,
    }
}

/// Draw an anti-aliased quarter ring tangent to a horizontal and a vertical
/// arm, using the horizontal arm's stroke. Coverage comes from 4x4 samples per
/// pixel; fully covered runs merge into one rectangle per row.
fn arc(sink: &mut impl FnMut(BorderRect), a: &Arc) {
    let pi = std::f32::consts::PI;
    let o = arc_origin(a);
    let rf = a.r as f32;
    // Angles run from the horizontal arm (0) to the vertical arm (pi/2).
    let window = match a.stroke.style {
        BorderStyle::Solid | BorderStyle::Double => [0.0, pi / 2.0],
        BorderStyle::Dashed => [pi / 8.0, 3.0 * pi / 8.0],
        BorderStyle::Dotted => {
            let half = a.hs.t as f32 / 2.0 / rf.max(1.0);
            [pi / 4.0 - half, pi / 4.0 + half]
        }
    };
    let ls = stroke_lines(a.stroke, a.hs.t);
    for line in &ls {
        let y0 = (a.hs.lo + line[0]) as f32;
        let y1 = (a.hs.lo + line[1]) as f32;
        let rin = (y0 - o.oy).abs().min((y1 - o.oy).abs());
        let rout = (y0 - o.oy).abs().max((y1 - o.oy).abs());
        let (left, right, top, bottom) = arc_bounds(&o, rout);
        let mut y = top;
        while y < bottom {
            let mut run: Option<i32> = None;
            let mut x = left;
            while x <= right {
                let alpha = if x < right {
                    o.coverage(x, y, rin, rout, window)
                } else {
                    0
                };
                if alpha == 255 {
                    if run.is_none() {
                        run = Some(x);
                    }
                    x += 1;
                    continue;
                }
                if let Some(x0) = run {
                    sink(rect(x0, y, x - x0, 1, BorderPaint::Stroke(a.stroke), 255));
                }
                run = None;
                if alpha != 0 {
                    sink(rect(x, y, 1, 1, BorderPaint::Stroke(a.stroke), alpha));
                }
                x += 1;
            }
            y += 1;
        }
    }
}

/// Fill the corner a rounded quadrant cuts off: the square between the arc's
/// centre and its outer edge, beyond that edge, clipped to the cell. Edge
/// pixels use the arc's 4x4 sampling so the fill meets the arc smoothly.
fn fill(sink: &mut impl FnMut(BorderRect), a: &Arc, outside: BorderOutside, w: i32, h: i32) {
    let o = arc_origin(a);
    let edges = [a.hs.lo as f32, (a.hs.lo + a.hs.t) as f32];
    let rout = (edges[0] - o.oy).abs().max((edges[1] - o.oy).abs());
    let (left, right, top, bottom) = arc_bounds(&o, rout);
    let left = left.max(0);
    let right = right.min(w);
    let top = top.max(0);
    let bottom = bottom.min(h);
    let mut y = top;
    while y < bottom {
        let mut run: Option<i32> = None;
        let mut x = left;
        while x <= right {
            let alpha = if x < right { o.beyond(x, y, rout) } else { 0 };
            if alpha == 255 {
                if run.is_none() {
                    run = Some(x);
                }
                x += 1;
                continue;
            }
            if let Some(x0) = run {
                sink(rect(x0, y, x - x0, 1, BorderPaint::Outside(outside), 255));
            }
            run = None;
            if alpha != 0 {
                sink(rect(x, y, 1, 1, BorderPaint::Outside(outside), alpha));
            }
            x += 1;
        }
        y += 1;
    }
}

/// A `pixel`-aligned float bound, kept in `i32` range for absurd cells.
fn clamp_pixel(v: f32) -> i32 {
    if v.is_nan() {
        0
    } else {
        v.clamp(i32::MIN as f32, i32::MAX as f32) as i32
    }
}

/// Samples per pixel edge: the arc and fill rasterisers take a 4x4 grid of
/// samples per pixel and report the share that land inside.
const SAMPLES: u32 = 4;

/// The arc's centre and the sign of each axis, which both rasterisers sample
/// against. `u` and `v` are the distances from the centre towards the corner,
/// always non-negative inside the corner square.
#[derive(Clone, Copy)]
struct Sampler {
    ox: f32,
    oy: f32,
    sx: f32,
    sy: f32,
}

impl Sampler {
    /// The share of pixel `(x, y)` whose samples satisfy `inside`, as 0..=255.
    fn share(&self, x: i32, y: i32, inside: impl Fn(f32, f32) -> bool) -> u8 {
        let n = SAMPLES;
        let mut hits: u32 = 0;
        for iy in 0..n {
            for ix in 0..n {
                let px = x as f32 + (ix as f32 + 0.5) / n as f32;
                let py = y as f32 + (iy as f32 + 0.5) / n as f32;
                let u = (self.ox - px) * self.sx;
                let v = (self.oy - py) * self.sy;
                if inside(u, v) {
                    hits += 1;
                }
            }
        }
        ((hits * 255 + n * n / 2) / (n * n)) as u8
    }

    /// Share of pixel `(x, y)` inside the quarter ring between `rin` and
    /// `rout`, within the angular `window`, from 0 to 255.
    fn coverage(&self, x: i32, y: i32, rin: f32, rout: f32, window: [f32; 2]) -> u8 {
        self.share(x, y, |u, v| {
            if u < 0.0 || v < 0.0 {
                return false;
            }
            let d2 = u * u + v * v;
            if d2 < rin * rin || d2 > rout * rout {
                return false;
            }
            let angle = v.atan2(u);
            angle >= window[0] && angle <= window[1]
        })
    }

    /// Share of pixel `(x, y)` in the corner square but beyond radius `rout`.
    fn beyond(&self, x: i32, y: i32, rout: f32) -> u8 {
        self.share(x, y, |u, v| {
            if u < 0.0 || v < 0.0 || u > rout || v > rout {
                return false;
            }
            u * u + v * v > rout * rout
        })
    }
}
