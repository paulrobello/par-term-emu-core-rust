/**
 * The client's border state, keyed by xterm buffer row.
 *
 * The server names rows relative to the viewport (0 the top screen row,
 * negative for scrollback). A row is stored once the bytes it describes are
 * applied, at `baseY + row` of the buffer the rows belong to, so a line
 * keeps its key as the screen scrolls it into scrollback. xterm.js evicts
 * the oldest scrollback line one ring step at a time once the buffer is
 * full, and every remaining line moves up one buffer row: `trim` shifts the
 * key space by the same amount, so a line keeps its key across eviction too.
 * A snapshot (`replace`) follows every screen replacement (refresh, lag
 * resync): the buffer rows it was keyed by no longer exist.
 */
import type { BorderSet } from './cell-border-geometry';

interface BorderRun { col: number; len: number; set: number }
interface CellBorderUpdate {
  sets: readonly { id: number; set?: BorderSet }[];
  rows: readonly { row: number; runs: BorderRun[] }[];
}

/** One row's bordered cells, as the wire lists them. */
export type Runs = BorderRun[];

export class BorderGrid {
  private readonly table = new Map<number, BorderSet>();
  private readonly rows = new Map<number, Runs>();
  /** How many buffer rows xterm evicted in front of the stored keys. */
  private offset = 0;

  /** Install a snapshot: every earlier row is forgotten. */
  replace(update: CellBorderUpdate, baseY: number, rows: number, cols: number): void {
    this.rows.clear();
    this.offset = 0;
    this.apply(update, baseY, rows, cols);
  }

  /** Apply a row update on top of the stored rows. */
  update(update: CellBorderUpdate, baseY: number, rows: number, cols: number): void {
    this.apply(update, baseY, rows, cols);
  }

  /** Forget everything (a reset, a buffer switch). */
  clear(): void {
    this.rows.clear();
    this.offset = 0;
  }

  /** xterm evicted `count` scrollback lines from the top of the buffer. */
  trim(count: number): void {
    if (count <= 0) return;
    this.offset += count;
    for (const key of this.rows.keys()) if (key < this.offset) this.rows.delete(key);
  }

  /** The border set of the cell at buffer `row` and `col`, if any. */
  get(row: number, col: number): BorderSet | undefined {
    const runs = this.rows.get(row + this.offset);
    if (!runs) return undefined;
    for (const run of runs) {
      if (col >= run.col && col < run.col + run.len) return this.table.get(run.set);
    }
    return undefined;
  }

  /** Whether any stored row is bordered. */
  get isEmpty(): boolean {
    return this.rows.size === 0;
  }

  private apply(update: CellBorderUpdate, baseY: number, rows: number, cols: number): void {
    for (const entry of update.sets) this.table.set(entry.id, entry.set ?? { strokes: [], joints: 0, radius: 0 });
    for (const row of update.rows) {
      // A row outside the buffer (scrollback the client no longer holds, or
      // a row past the screen) has nothing to attach to.
      if (row.row >= rows || baseY + row.row < 0) continue;
      const key = baseY + row.row + this.offset;
      const runs = row.runs
        .map((run) => clipRun(run, cols))
        .filter((run): run is BorderRun => run !== null);
      if (runs.length === 0) this.rows.delete(key);
      else this.rows.set(key, runs);
    }
  }
}

/** A run cut to the screen width; `null` when nothing remains. */
function clipRun(run: BorderRun, cols: number): BorderRun | null {
  const end = Math.min(run.col + run.len, cols);
  if (run.col >= cols || end <= run.col) return null;
  return run.col + run.len <= cols ? run : { ...run, len: end - run.col };
}
