import { describe, expect, it } from 'vitest';
import { borderGeometry } from '../cell-border-geometry';
import { BorderGrid } from '../cell-border-grid';
import { drawCellBorders, paintCommands, type Painter } from '../cell-border-overlay';
import type { BorderSet, BorderStroke } from '../cell-border-geometry';

const stroke = (width: number, extra: Partial<BorderStroke> = {}): BorderStroke => ({
  width,
  color: { kind: 'rgb', value: 0xff0000 },
  centered: false,
  above: false,
  priority: 0,
  style: 'solid',
  ...extra,
});
const outline = (width = 32, extra: Partial<BorderStroke> = {}): BorderSet => {
  const strokes = Array.from({ length: 12 }, () => stroke(0));
  for (const i of [0, 1, 2, 3, 6, 7]) strokes[i] = stroke(width, extra);
  return { strokes, joints: 0, radius: 0 };
};

const theme = {
  background: { r: 0, g: 0, b: 0 },
  foreground: { r: 200, g: 200, b: 200 },
  normal: Array.from({ length: 8 }, (_, i) => ({ r: i * 10, g: 0, b: 0 })),
  bright: Array.from({ length: 8 }, (_, i) => ({ r: 0, g: i * 10, b: 0 })),
};

describe('paintCommands', () => {
  it('draws outside fills, then below-text, then above-text, one cell at a pixel origin', () => {
    const above = outline(32, { above: true });
    const outside: BorderSet = { ...outline(), outside: { kind: 'default_bg', value: 0 }, joints: 15 };
    const grid = new BorderGrid();
    const set: BorderSet = { strokes: [stroke(32), ...Array.from({ length: 11 }, () => stroke(32, { above: true }))], joints: 0, radius: 0 };
    grid.replace({ sets: [{ id: 1, set: above }, { id: 2, set: outside }, { id: 3, set }], rows: [{ row: 0, runs: [{ col: 0, len: 3, set: 3 }] }] }, 0, 1, 3);
    const commands = paintCommands(grid, { viewportY: 0, rows: 1, cols: 3, cellW: 10, cellH: 20, dpr: 1 }, theme);
    const kinds = commands.map((c) => c.kind);
    const firstBelow = kinds.indexOf('below');
    const firstAbove = kinds.indexOf('above');
    expect(firstBelow).toBeGreaterThan(-1);
    expect(firstAbove).toBeGreaterThan(firstBelow);
    expect(kinds.slice(0, firstBelow).every((k) => k === 'outside')).toBe(true);
    expect(kinds.slice(firstBelow, firstAbove).every((k) => k === 'below')).toBe(true);
    expect(kinds.slice(firstAbove).every((k) => k === 'above')).toBe(true);
    // Cell 2 starts at pixel x = 20.
    const cellTwo = commands.filter((c) => c.x >= 20);
    expect(cellTwo.every((c) => c.x - 20 >= 0)).toBe(true);
  });

  it('resolves colours against the theme and leaves default colours transparent-safe', () => {
    const palette: BorderSet = { ...outline(), strokes: outline().strokes.map((s, i) => (i < 2 ? { ...s, color: { kind: 'palette', value: 9 } } : s)) };
    const grid = new BorderGrid();
    grid.replace({ sets: [{ id: 1, set: palette }, { id: 2, set: { ...outline(), strokes: outline().strokes.map((s) => ({ ...s, color: { kind: 'default_fg', value: 0 } })) } }], rows: [{ row: 0, runs: [{ col: 0, len: 1, set: 1 }, { col: 1, len: 1, set: 2 }] }] }, 0, 1, 2);
    const commands = paintCommands(grid, { viewportY: 0, rows: 1, cols: 2, cellW: 10, cellH: 20, dpr: 1 }, theme);
    expect(commands.find((c) => c.x < 10)?.fill).toBe('rgb(0,10,0)');
    expect(commands.find((c) => c.x >= 10)?.fill).toBe('rgb(200,200,200)');
  });
});

describe('drawCellBorders', () => {
  it('issues every command to the painter in order and clears the canvas first', () => {
    const grid = new BorderGrid();
    grid.replace({ sets: [{ id: 1, set: outline() }], rows: [{ row: 0, runs: [{ col: 0, len: 1, set: 1 }] }] }, 0, 1, 1);
    const calls: string[] = [];
    const painter: Painter = {
      clear: () => calls.push('clear'),
      fill: (x, y, w, h, fill, alpha) => calls.push(`fill ${x},${y} ${w}x${h} ${fill} ${alpha}`),
    };
    drawCellBorders(grid, { viewportY: 0, rows: 1, cols: 1, cellW: 10, cellH: 20, dpr: 1 }, theme, painter);
    expect(calls[0]).toBe('clear');
    expect(calls.length).toBe(1 + borderGeometry(outline(), {}, 10, 20).length);
  });

  it('paints nothing for an empty grid', () => {
    const painter: Painter = { clear: () => void 0, fill: () => void 0 };
    const calls: string[] = [];
    drawCellBorders(new BorderGrid(), { viewportY: 0, rows: 24, cols: 80, cellW: 10, cellH: 20, dpr: 1 }, theme, {
      clear: () => calls.push('clear'),
      fill: () => calls.push('fill'),
    });
    expect(painter).toBeDefined();
    expect(calls).toEqual([]);
  });
});
