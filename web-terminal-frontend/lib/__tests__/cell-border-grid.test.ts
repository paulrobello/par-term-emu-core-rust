import { describe, expect, it } from 'vitest';
import { BorderGrid } from '../cell-border-grid';
import { EMPTY_SET } from '../cell-border-geometry';

const row = (row: number, col: number) => ({ row, runs: [{ col, len: 1, set: 1 }] });
const sets = [{ id: 1, set: EMPTY_SET }];

describe('border grid', () => {
  it('keeps a scrolled-off row with its history and replaces the live row', () => {
    const grid = new BorderGrid();
    grid.replace({ sets, rows: [row(-1, 1), row(0, 2)] }, 2, 5, 8);
    grid.update({ sets: [], rows: [row(0, 3)] }, 3, 6, 8);
    expect(grid.get(1, 1)).toBe(EMPTY_SET);
    expect(grid.get(2, 2)).toBe(EMPTY_SET);
    expect(grid.get(3, 3)).toBe(EMPTY_SET);
    expect(grid.get(3, 2)).toBeUndefined();
  });

  it('replaces the old mapping after resize and clips out-of-range columns', () => {
    const grid = new BorderGrid();
    grid.replace({ sets, rows: [row(0, 5)] }, 2, 5, 8);
    grid.replace({ sets, rows: [row(0, 3), row(1, 2)] }, 1, 3, 3);
    expect(grid.get(2, 5)).toBeUndefined();
    expect(grid.get(1, 3)).toBeUndefined();
    expect(grid.get(2, 2)).toBe(EMPTY_SET);
  });

  it('shifts only on history eviction and clears explicit empty rows', () => {
    const grid = new BorderGrid();
    grid.replace({ sets, rows: [row(-2, 1), row(-1, 2), row(0, 3)] }, 2, 4, 8);
    grid.trim(1);
    grid.update({ sets: [], rows: [{ row: 0, runs: [] }] }, 2, 4, 8);
    expect(grid.get(0, 1)).toBeUndefined();
    expect(grid.get(0, 2)).toBe(EMPTY_SET);
    expect(grid.get(1, 3)).toBe(EMPTY_SET);
    expect(grid.get(2, 3)).toBeUndefined();
  });
});
