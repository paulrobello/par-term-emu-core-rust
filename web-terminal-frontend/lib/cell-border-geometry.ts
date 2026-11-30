/**
 * Cell border geometry: the rectangles that draw one cell's borders.
 *
 * A line-for-line port of the core engine
 * (`crates/par-term-emu-core/src/cell_borders/geometry.rs`), pinned to its
 * committed golden fixture by `__tests__/cell-border-geometry.test.ts`.
 * Every rasteriser draws from the same rectangles, so the web terminal's
 * borders match the screenshot renderer's pixel for pixel. The arithmetic
 * is reproduced exactly: 32-bit floats (`f`) where the engine uses `f32`,
 * including `atan2`, truncating division where it uses `i32` division, and
 * floor division where it uses `div_euclid`. A 64-bit `atan2` moves the
 * anti-aliased pixels of dashed and dotted arcs.
 *
 * Coordinates are device pixels relative to the cell's top-left. A centred
 * stroke straddles the cell edge, so rectangles may have negative
 * coordinates or extend past the cell; `layerRects` clips and orders them
 * for drawing.
 */

/** One stroke colour, or an outside colour: the wire `CellBorderColor`. */
export interface BorderColor {
  /** 'default_fg' | 'rgb' | 'palette' for a stroke; an outside colour may also be 'default_bg'. */
  kind: string;
  /** rgb: 0xRRGGBB; palette: 0..=255; unused otherwise. */
  value: number;
}

/** One segment's stroke: the wire `CellBorderStroke`. */
export interface BorderStroke {
  /** Thickness in 1/256 of the cell width; 0 means the segment is absent. */
  width: number;
  color?: BorderColor;
  centered: boolean;
  above: boolean;
  priority: number;
  /** 'solid' | 'double' | 'dashed' | 'dotted'. */
  style: string;
}

/** A cell's complete border state: the wire `CellBorderSet`. */
export interface BorderSet {
  /** Twelve strokes in segment-bit order. */
  strokes: BorderStroke[];
  /** Rounded joints as a bit set (see the wire comment). */
  joints: number;
  outside?: BorderColor;
  /** Corner radius in 1/256 of the cell width; 0 is the default. */
  radius: number;
}

/** The border sets of the four neighbouring cells; `undefined` means no borders. */
export interface BorderNeighbors {
  left?: BorderSet;
  right?: BorderSet;
  above?: BorderSet;
  below?: BorderSet;
}

/** What a rectangle paints with: a segment's stroke, or the outside colour. */
export type BorderPaint =
  | { kind: 'stroke'; stroke: BorderStroke }
  | { kind: 'outside'; color: BorderColor };

/** The paint layer a rectangle belongs to, lowest first. */
export type BorderLayer = 'outside' | 'below' | 'above';

/** One solid rectangle of border paint, in pixels relative to the owning cell. */
export interface BorderRect {
  x: number;
  y: number;
  w: number;
  h: number;
  paint: BorderPaint;
  /** Coverage, 0..=255; 255 except on anti-aliased arc edges. */
  alpha: number;
}

/** Half the cell width: the radius a set uses when its `radius` is 0. */
export const DEFAULT_RADIUS = 128;

/** The largest cell dimension, in device pixels, the engine rasterizes. */
export const MAX_CELL_PIXELS = 256;

const f = Math.fround;
const PI_F = f(Math.PI);

const isDouble = (stroke: BorderStroke): boolean => stroke.style === 'double';

/** Whether two strokes are the same set member: the engine compares strokes
 * by value (`BorderStroke: PartialEq`), and a wire set holds one object per
 * segment. */
function sameStroke(a: BorderStroke | undefined, b: BorderStroke | undefined): boolean {
  if (!a || !b) return a === b;
  return (
    a.width === b.width &&
    a.centered === b.centered &&
    a.above === b.above &&
    a.priority === b.priority &&
    a.style === b.style &&
    (a.color?.kind ?? '') === (b.color?.kind ?? '') &&
    (a.color?.value ?? 0) === (b.color?.value ?? 0)
  );
}

/** The absent stroke, as the engine's `BorderStroke::EMPTY`. */
export const EMPTY_STROKE: BorderStroke = {
  width: 0,
  color: { kind: 'default_fg', value: 0 },
  centered: false,
  above: false,
  priority: 0,
  style: 'solid',
};

/** The set with no strokes. */
export const EMPTY_SET: BorderSet = {
  strokes: Array.from({ length: 12 }, () => EMPTY_STROKE),
  joints: 0,
  radius: 0,
};

/** Device-pixel thickness of a stroke: its width in 1/256 of the cell width,
 * rounded to nearest, at least one pixel (three for a double stroke). */
export function strokeThickness(stroke: BorderStroke, cellWidth: number): number {
  const t = Math.trunc((cellWidth * stroke.width + 128) / 256);
  return isDouble(stroke) ? Math.max(t, 3) : Math.max(t, 1);
}

/** The parallel lines of a stroke as [start, end) offsets across its thickness. */
export function strokeLines(stroke: BorderStroke, t: number): Array<[number, number]> {
  if (!isDouble(stroke)) return [[0, t]];
  const l = Math.max(1, Math.trunc((t + 1) / 3));
  return [
    [0, l],
    [t - l, t],
  ];
}

type Point = readonly [number, number];

/** Each segment runs between two of the cell's nine joint points on a 3x3
 * lattice of edges and centrelines, in increasing order. */
const ARMS: readonly Point[] = [
  [0, 0], [1, 0], // TOP_LEFT
  [1, 0], [2, 0], // TOP_RIGHT
  [2, 0], [2, 1], // RIGHT_TOP
  [2, 1], [2, 2], // RIGHT_BOTTOM
  [0, 2], [1, 2], // BOTTOM_LEFT
  [1, 2], [2, 2], // BOTTOM_RIGHT
  [0, 0], [0, 1], // LEFT_TOP
  [0, 1], [0, 2], // LEFT_BOTTOM
  [0, 1], [1, 1], // H_LEFT
  [1, 1], [2, 1], // H_RIGHT
  [1, 0], [1, 1], // V_TOP
  [1, 1], [1, 2], // V_BOTTOM
];
const ARM: readonly (readonly [Point, Point])[] = Array.from({ length: 12 }, (_, i) => [ARMS[i * 2], ARMS[i * 2 + 1]]);

/** Joint flag bit to [joint index, quadrant]. */
const JOINT_FLAGS: readonly (readonly [number, number])[] = [
  [0, 0],
  [2, 1],
  [8, 2],
  [6, 3],
  [4, 3],
  [4, 0],
  [4, 1],
  [4, 2],
];

const isHorizontal = (index: number): boolean => ARM[index][0][1] === ARM[index][1][1];

/** One coordinate of a lattice point: 0 the column, 1 the row. */
const lattice = (point: Point, axis: number): number => (axis === 0 ? point[0] : point[1]);

/** Position of a lattice coordinate along an axis of `size` pixels. */
const nominal = (k: number, size: number): number => (k === 0 ? 0 : k === 1 ? Math.trunc(size / 2) : size);

/** Start of a stroke's band across its own axis, relative to the cell. */
function bandStart(index: number, stroke: BorderStroke, w: number, h: number): number {
  const t = strokeThickness(stroke, Math.max(w, 0));
  const half = Math.trunc(t / 2);
  const horiz = isHorizontal(index);
  const size = horiz ? h : w;
  const edge = horiz ? ARM[index][0][1] : ARM[index][0][0];
  if (edge === 1) return Math.trunc(size / 2) - half;
  if (edge === 0) return stroke.centered ? -half : 0;
  return stroke.centered ? size - half : size - t;
}

/** One arm meeting at a joint. */
interface Slot {
  stroke: BorderStroke;
  lo: number;
  t: number;
  /** The arm's own segment index when this cell draws it. */
  own?: number;
}

type Joint = Array<Slot | undefined>;

const direction = (from: Point, to: Point): number => (to[0] > from[0] ? 0 : to[1] > from[1] ? 1 : to[0] < from[0] ? 2 : 3);

const nextDirection = (d: number): number => (d + 1) % 4;

/** The arms meeting at each of this cell's joints. Own arms come first, then
 * the neighbours', so an own arm keeps its slot against a neighbour's. */
function collect(set: BorderSet, n: BorderNeighbors, w: number, h: number): Joint[] {
  const out: Joint[] = Array.from({ length: 9 }, () => Array.from({ length: 4 }, () => undefined));
  const cells: Array<[BorderSet | undefined, number, number]> = [
    [set, 0, 0],
    [n.left, -1, 0],
    [n.right, 1, 0],
    [n.above, 0, -1],
    [n.below, 0, 1],
  ];
  cells.forEach(([cell, dx, dy], ci) => {
    if (!cell) return;
    const strokes = cell.strokes;
    for (let i = 0; i < 12; i++) {
      const s = strokes[i];
      if (!s || s.width === 0) continue;
      let lo = bandStart(i, s, w, h);
      lo += isHorizontal(i) ? dy * h : dx * w;
      for (let end = 0; end < 2; end++) {
        const p = ARM[i][end];
        const gx = dx * 2 + p[0];
        const gy = dy * 2 + p[1];
        if (gx < 0 || gx > 2 || gy < 0 || gy > 2) continue;
        const d = direction(p, ARM[i][1 - end]);
        const slot = out[gy * 3 + gx][d];
        if (slot === undefined) {
          out[gy * 3 + gx][d] = { stroke: s, lo, t: strokeThickness(s, Math.max(w, 0)), own: ci === 0 ? i : undefined };
        }
      }
    }
  });
  return out;
}

/** Where a line of the arm leaving `joint` in direction `d` begins. */
function armEnd(joint: Joint, d: number, sides: readonly number[], start: number): number {
  const positive = d < 2;
  const opposite = joint[(d + 2) % 4];
  let best: number | undefined;
  for (const s of sides) {
    const p = joint[s];
    let e: number;
    if (p) {
      // Meet the perpendicular's nearer line, keeping a double interior open.
      const ls = strokeLines(p.stroke, p.t);
      e = positive ? p.lo + ls[ls.length - 1][0] : p.lo + ls[0][1];
    } else if (opposite) {
      e = start;
    } else {
      const q = joint[(s + 2) % 4];
      if (q) {
        // An outer corner line covers the whole perpendicular.
        e = positive ? q.lo : q.lo + q.t;
      } else {
        e = start;
      }
    }
    best = best === undefined ? e : positive ? Math.min(best, e) : Math.max(best, e);
  }
  return best ?? start;
}

/** A rounded quadrant: the arms it shortens and the ring it draws. */
interface ArcArm {
  segs: Array<number | undefined>;
  cut: number;
  positive: boolean;
}

interface Arc {
  hs: Slot;
  vs: Slot;
  hd: number;
  vd: number;
  r: number;
  stroke: BorderStroke;
  arms: [ArcArm, ArcArm];
}

const EMPTY_ARM: ArcArm = { segs: [undefined, undefined], cut: 0, positive: true };

/** The arc's centre and the sign of each axis. */
interface Sampler {
  ox: number;
  oy: number;
  sx: number;
  sy: number;
}

/** Plan one rounded quadrant: the radius (the set's, else the default, at
 * most the smaller cell dimension and the arms' reach), the arms it
 * shortens and the stroke it draws with. `undefined` when either arm is not
 * this cell's own. */
function planArc(
  joints: Joint[],
  drawn: readonly BorderStroke[],
  j: number,
  q: number,
  w: number,
  h: number,
  radius: number,
): Arc | undefined {
  const hd = q % 2 === 0 ? q : nextDirection(q);
  const vd = q % 2 === 0 ? nextDirection(q) : q;
  const hs = joints[j][hd];
  const vs = joints[j][vd];
  if (!hs || !vs) return undefined;
  const r0 = radius === 0 ? DEFAULT_RADIUS : radius;
  const requested = Math.trunc((w * r0 + 128) / 256);
  const out: Arc = {
    hs,
    vs,
    hd,
    vd,
    r: Math.min(w, h, requested),
    stroke: drawn[hs.own ?? -1],
    arms: [EMPTY_ARM, EMPTY_ARM],
  };
  if (!out.stroke) return undefined;
  const point: Point = [j % 3, Math.trunc(j / 3)];
  const specs: Array<[number, Slot, Slot]> = [
    [hd, hs, vs],
    [vd, vs, hs],
  ];
  specs.forEach(([d, s, perp], k) => {
    const seg = s.own ?? -1;
    const axis = k;
    const size = k === 0 ? w : h;
    // The far end of the arm, extended by an identical continuation.
    let far: Point = ARM[seg][0][0] === point[0] && ARM[seg][0][1] === point[1] ? ARM[seg][1] : ARM[seg][0];
    let cont: number | undefined;
    if (lattice(far, axis) === 1) {
      const c = joints[far[1] * 3 + far[0]][d];
      if (c && c.own !== undefined && sameStroke(drawn[c.own], drawn[seg])) {
        cont = c.own;
        far = axis === 0 ? [far[0] + (d < 2 ? 1 : -1), far[1]] : [far[0], far[1] + (d < 2 ? 1 : -1)];
      }
    }
    // Twice the distance from the perpendicular's centreline to the far end.
    const centre2 = 2 * perp.lo + perp.t;
    const avail2 = Math.abs(2 * nominal(lattice(far, axis), size) - centre2);
    out.r = Math.min(out.r, Math.max(0, Math.floor(avail2 / 2)));
    if (!joints[j][(d + 2) % 4]) {
      out.arms[k] = { segs: [seg, cont], cut: 0, positive: d < 2 };
    }
  });
  out.r = Math.max(out.r, 1);
  const perps: [Slot, Slot] = [vs, hs];
  out.arms.forEach((arm, k) => {
    const perp = perps[k];
    // Cover the tangent pixel fully; the arc's partial pixel sits on it.
    const twice = 2 * perp.lo + perp.t + (arm.positive ? 2 * out.r : -2 * out.r);
    const cut = arm.positive ? Math.floor(twice / 2) : -Math.floor(-twice / 2);
    arm.cut = cut;
  });
  return out;
}

/** The arc's centre and its signs along each axis. */
function arcOrigin(a: Arc): Sampler {
  const sx = a.hd === 0 ? 1 : -1;
  const sy = a.vd === 1 ? 1 : -1;
  const rf = f(a.r);
  const ox = f(f((2 * a.vs.lo + a.vs.t) / 2) + f(sx * rf));
  const oy = f(f((2 * a.hs.lo + a.hs.t) / 2) + f(sy * rf));
  return { ox, oy, sx, sy };
}

/** `v` as an `i32` the way Rust's saturating float cast reads it. */
function toI32(v: number): number {
  if (Number.isNaN(v)) return 0;
  if (v >= 2147483648) return 2147483647;
  if (v <= -2147483648) return -2147483648;
  return Math.trunc(v);
}

function clampPixel(v: number): number {
  return toI32(Math.min(Math.max(v, -2147483648), 2147483648));
}

/** The pixel bounds [left, right, top, bottom) of the square between the
 * arc's centre and its outer edge. */
function arcBounds(s: Sampler, rout: number): [number, number, number, number] {
  const xs = [s.ox, f(s.ox - f(s.sx * rout))];
  const ys = [s.oy, f(s.oy - f(s.sy * rout))];
  return [
    clampPixel(Math.floor(Math.min(xs[0], xs[1]))),
    clampPixel(Math.ceil(Math.max(xs[0], xs[1]))),
    clampPixel(Math.floor(Math.min(ys[0], ys[1]))),
    clampPixel(Math.ceil(Math.max(ys[0], ys[1]))),
  ];
}

function rect(x: number, y: number, w: number, h: number, paint: BorderPaint, alpha: number): BorderRect {
  return { x, y, w, h, paint, alpha };
}

/** The layer a rectangle paints on. */
export function rectLayer(r: BorderRect): BorderLayer {
  if (r.paint.kind === 'outside') return 'outside';
  return r.paint.stroke.above ? 'above' : 'below';
}

const SAMPLES = 4;

/** The share of pixel (x, y) whose 4x4 samples satisfy `inside`, as 0..=255. */
function share(s: Sampler, x: number, y: number, inside: (u: number, v: number) => boolean): number {
  let hits = 0;
  for (let iy = 0; iy < SAMPLES; iy++) {
    for (let ix = 0; ix < SAMPLES; ix++) {
      const px = f(x + f(f(ix + 0.5) / SAMPLES));
      const py = f(y + f(f(iy + 0.5) / SAMPLES));
      const u = f(f(s.ox - px) * s.sx);
      const v = f(f(s.oy - py) * s.sy);
      if (inside(u, v)) hits += 1;
    }
  }
  return Math.trunc((hits * 255 + (SAMPLES * SAMPLES) / 2) / (SAMPLES * SAMPLES));
}

/** Share of the pixel inside the quarter ring between `rin` and `rout`,
 * within the angular window. */
function coverage(s: Sampler, x: number, y: number, rin: number, rout: number, window: readonly [number, number]): number {
  return share(s, x, y, (u, v) => {
    if (u < 0 || v < 0) return false;
    const d2 = f(f(u * u) + f(v * v));
    if (d2 < f(rin * rin) || d2 > f(rout * rout)) return false;
    const angle = f(Math.atan2(v, u));
    return angle >= window[0] && angle <= window[1];
  });
}

/** Share of the pixel in the corner square but beyond radius `rout`. */
function beyond(s: Sampler, x: number, y: number, rout: number): number {
  return share(s, x, y, (u, v) => {
    if (u < 0 || v < 0 || u > rout || v > rout) return false;
    return f(f(u * u) + f(v * v)) > f(rout * rout);
  });
}

type Sink = (r: BorderRect) => void;

/** Draw an anti-aliased quarter ring tangent to a horizontal and a vertical
 * arm, using the horizontal arm's stroke. */
function arc(sink: Sink, a: Arc): void {
  const o = arcOrigin(a);
  const rf = f(a.r);
  let window: [number, number];
  if (a.stroke.style === 'dashed') {
    window = [f(PI_F / 8), f(f(3 * PI_F) / 8)];
  } else if (a.stroke.style === 'dotted') {
    const half = f(f(f(a.hs.t) / 2) / Math.max(rf, 1));
    window = [f(PI_F / 4 - half), f(PI_F / 4 + half)];
  } else {
    window = [0, f(PI_F / 2)];
  }
  const ls = strokeLines(a.stroke, a.hs.t);
  for (const line of ls) {
    const y0 = f(a.hs.lo + line[0]);
    const y1 = f(a.hs.lo + line[1]);
    const rin = Math.min(Math.abs(f(y0 - o.oy)), Math.abs(f(y1 - o.oy)));
    const rout = Math.max(Math.abs(f(y0 - o.oy)), Math.abs(f(y1 - o.oy)));
    const [left, right, top, bottom] = arcBounds(o, rout);
    for (let y = top; y < bottom; y++) {
      let run: number | undefined;
      for (let x = left; x <= right; x++) {
        const alpha = x < right ? coverage(o, x, y, rin, rout, window) : 0;
        if (alpha === 255) {
          run ??= x;
          continue;
        }
        if (run !== undefined) sink(rect(run, y, x - run, 1, { kind: 'stroke', stroke: a.stroke }, 255));
        run = undefined;
        if (alpha !== 0) sink(rect(x, y, 1, 1, { kind: 'stroke', stroke: a.stroke }, alpha));
      }
    }
  }
}

/** Fill the corner a rounded quadrant cuts off: the square between the arc's
 * centre and its outer edge, beyond that edge, clipped to the cell. */
function fill(sink: Sink, a: Arc, outside: BorderColor, w: number, h: number): void {
  const o = arcOrigin(a);
  const edges = [f(a.hs.lo), f(a.hs.lo + a.hs.t)];
  const rout = Math.max(Math.abs(f(edges[0] - o.oy)), Math.abs(f(edges[1] - o.oy)));
  const bounds = arcBounds(o, rout);
  const left = Math.max(bounds[0], 0);
  const right = Math.min(bounds[1], w);
  const top = Math.max(bounds[2], 0);
  const bottom = Math.min(bounds[3], h);
  const paint: BorderPaint = { kind: 'outside', color: outside };
  for (let y = top; y < bottom; y++) {
    let run: number | undefined;
    for (let x = left; x <= right; x++) {
      const alpha = x < right ? beyond(o, x, y, rout) : 0;
      if (alpha === 255) {
        run ??= x;
        continue;
      }
      if (run !== undefined) sink(rect(run, y, x - run, 1, paint, 255));
      run = undefined;
      if (alpha !== 0) sink(rect(x, y, 1, 1, paint, alpha));
    }
  }
}

/** The eight shared-edge rules: the strokes this cell actually draws. */
function resolveSharedEdges(set: BorderSet, n: BorderNeighbors): BorderStroke[] {
  const out = set.strokes.slice(0, 12);
  while (out.length < 12) out.push(EMPTY_STROKE);
  const strokeOf = (s: BorderSet | undefined, bit: number): BorderStroke => (s?.strokes[bit] ?? EMPTY_STROKE);
  const conflict = (a: BorderStroke, b: BorderStroke): boolean => a.width !== 0 && b.width !== 0 && a.centered && b.centered;
  const firstWins = (a: BorderStroke, b: BorderStroke): boolean =>
    a.priority !== b.priority ? a.priority > b.priority : a.width > b.width;
  const right: Array<[number, number]> = [
    [2, 6],
    [3, 7],
  ];
  const below: Array<[number, number]> = [
    [4, 0],
    [5, 1],
  ];
  for (const [own, neighbour] of right) {
    if (n.right) {
      const mine = set.strokes[own] ?? EMPTY_STROKE;
      const theirs = strokeOf(n.right, neighbour);
      if (conflict(mine, theirs) && !firstWins(mine, theirs)) out[own] = EMPTY_STROKE;
    }
    if (n.left) {
      const theirs = strokeOf(n.left, own);
      const mine = set.strokes[neighbour] ?? EMPTY_STROKE;
      if (conflict(theirs, mine) && firstWins(theirs, mine)) out[neighbour] = EMPTY_STROKE;
    }
  }
  for (const [own, neighbour] of below) {
    if (n.below) {
      const mine = set.strokes[own] ?? EMPTY_STROKE;
      const theirs = strokeOf(n.below, neighbour);
      if (conflict(mine, theirs) && !firstWins(mine, theirs)) out[own] = EMPTY_STROKE;
    }
    if (n.above) {
      const theirs = strokeOf(n.above, own);
      const mine = set.strokes[neighbour] ?? EMPTY_STROKE;
      if (conflict(theirs, mine) && firstWins(theirs, mine)) out[neighbour] = EMPTY_STROKE;
    }
  }
  return out;
}

/** Emit the solid rectangles that draw one cell's borders. `raw` is the
 * cell's border set, `drawn` its strokes after shared-edge resolution. */
function emitGeometry(
  sink: Sink,
  raw: BorderSet,
  drawn: BorderStroke[],
  neighbors: BorderNeighbors,
  cellWidth: number,
  cellHeight: number,
): void {
  const w = Math.min(cellWidth, MAX_CELL_PIXELS);
  const h = Math.min(cellHeight, MAX_CELL_PIXELS);
  if (w === 0 || h === 0) return;
  const joints = collect(raw, neighbors, w, h);

  // A rounded quadrant counts only when this cell draws both of its arms.
  const rounded = new Array<number>(9).fill(0);
  JOINT_FLAGS.forEach(([j, q], bit) => {
    if ((raw.joints & (1 << bit)) === 0) return;
    const a = joints[j][q];
    const b = joints[j][nextDirection(q)];
    if (!a || !b || a.own === undefined || b.own === undefined) return;
    if (drawn[a.own].width === 0 || drawn[b.own].width === 0) return;
    rounded[j] |= 1 << q;
  });

  const arcs: Arc[] = [];
  rounded.forEach((mask, j) => {
    for (let qi = 0; qi < 4; qi++) {
      if ((mask >> qi) & 1) {
        const a = planArc(joints, drawn, j, qi, w, h, raw.radius);
        if (a) arcs.push(a);
      }
    }
  });

  drawn.forEach((s, i) => {
    if (s.width === 0) return;
    const t = strokeThickness(s, w);
    const lo = bandStart(i, s, w, h);
    const pa = ARM[i][0];
    const pb = ARM[i][1];
    const d = direction(pa, pb);
    const horiz = isHorizontal(i);
    const axis = horiz ? 0 : 1;
    const size = horiz ? w : h;
    const na = nominal(lattice(pa, axis), size);
    const nb = nominal(lattice(pb, axis), size);
    const ja = pa[1] * 3 + pa[0];
    const jb = pb[1] * 3 + pb[0];
    const ls = strokeLines(s, t);
    const both: readonly number[] = horiz ? [3, 1] : [2, 0];
    for (let k = 0; k < ls.length; k++) {
      const sides = ls.length === 1 ? both : [both[k]];
      let full: [number, number];
      switch (s.style) {
        case 'dashed':
          full = [na + Math.trunc((nb - na) / 4), nb - Math.trunc((nb - na) / 4)];
          break;
        case 'dotted': {
          const a = Math.trunc((na + nb) / 2) - Math.trunc(t / 2);
          full = [a, a + t];
          break;
        }
        default:
          full = [armEnd(joints[ja], d, sides, na), armEnd(joints[jb], (d + 2) % 4, sides, nb)];
      }
      const cut: [number, number] = [full[0], full[1]];
      for (const a of arcs) {
        for (const arm of a.arms) {
          if (!arm.segs.includes(i)) continue;
          if (arm.positive) cut[0] = Math.max(cut[0], arm.cut);
          else cut[1] = Math.min(cut[1], arm.cut);
        }
      }
      if (cut[1] <= cut[0]) continue;
      const across = [lo + ls[k][0], ls[k][1] - ls[k][0]];
      const paint: BorderPaint = { kind: 'stroke', stroke: s };
      if (horiz) sink(rect(cut[0], across[0], cut[1] - cut[0], across[1], paint, 255));
      else sink(rect(across[0], cut[0], across[1], cut[1] - cut[0], paint, 255));
    }
  });

  const outside = raw.outside;
  if (outside && outside.kind !== '' ) {
    for (const a of arcs) fill(sink, a, outside, w, h);
  }
  for (const a of arcs) arc(sink, a);
}

/** Every rectangle that draws one cell's borders, in the engine's emission
 * order (unclipped; see `layerRects`). A zero cell size emits nothing. */
export function borderGeometry(
  set: BorderSet,
  neighbors: BorderNeighbors,
  cellWidth: number,
  cellHeight: number,
): BorderRect[] {
  const out: BorderRect[] = [];
  const drawn = resolveSharedEdges(set, neighbors);
  emitGeometry((r) => out.push(r), set, drawn, neighbors, cellWidth, cellHeight);
  return out;
}

/** The rectangles clipped to the cell and grouped by layer, each group in
 * emission order: the outside fills, the strokes below text, the strokes
 * above text. */
export function layerRects(
  rects: readonly BorderRect[],
  cellWidth: number,
  cellHeight: number,
): Record<BorderLayer, BorderRect[]> {
  const out: Record<BorderLayer, BorderRect[]> = { outside: [], below: [], above: [] };
  for (const r of rects) {
    const x0 = Math.max(r.x, 0);
    const y0 = Math.max(r.y, 0);
    const x1 = Math.min(r.x + r.w, cellWidth);
    const y1 = Math.min(r.y + r.h, cellHeight);
    if (x1 <= x0 || y1 <= y0) continue;
    out[rectLayer(r)].push({ ...r, x: x0, y: y0, w: x1 - x0, h: y1 - y0 });
  }
  return out;
}
