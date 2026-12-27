/**
 * Limits the counts xterm.js loops over, before it sees them: it repeats,
 * scrolls and tabs as often as told, and 13 bytes of program output then
 * freeze the page.
 *
 * Bytes pass through as they arrive. At the final byte of an oversized count
 * a clamped sequence is put in its place: its ESC aborts the pending one, so
 * nothing is held back and a sequence may span any number of chunks.
 *
 * The states follow xterm.js's parser: ESC and U+009B start over from any
 * state, strings included, C0 controls and DEL do not end a sequence, and a
 * BOM never reaches the parser. CSI with a prefix or an intermediate is left
 * alone.
 */

type Limit = (cols: number, rows: number) => number;

const byRows: Limit = (_, rows) => rows;
const byCols: Limit = (cols) => cols;

// REP, SU, SD, IL, DL, CHT and CBT: a screenful is all that can show.
const LIMITS: Readonly<Record<string, Limit>> = {
  b: (cols, rows) => cols * rows,
  S: byRows,
  T: byRows,
  L: byRows,
  M: byRows,
  I: byCols,
  Z: byCols,
};

// REP is the one count whose cost adds up across sequences: the core allows
// this many screens of repeats per read, then one row each
// (REP_SCREENFULS_PER_READ).
const REP_SCREENS_PER_CALL = 4;

const INTRODUCER = /[\x1b\x9b]/g;
// Past every limit, and far from losing precision.
const COUNT_CAP = 1_000_000_000;

const enum State {
  Idle,
  Escape,
  Csi,
}

export class CsiCountClamp {
  private state = State.Idle;
  private count = 0;
  // Only the first parameter is a count.
  private counted = false;

  /**
   * Whether the last `filter` call repeated less than the server's terminal
   * may have, which leaves the screen to be asked for again.
   */
  shortened = false;

  /** `data` as it may be written to a `cols` x `rows` terminal. */
  filter(data: string, cols: number, rows: number): string {
    let out = '';
    let copied = 0;
    let i = 0;
    let repeated = 0;
    this.shortened = false;
    while (i < data.length) {
      if (this.state === State.Idle) {
        INTRODUCER.lastIndex = i;
        const found = INTRODUCER.exec(data);
        if (!found) break;
        i = found.index;
      }
      const code = data.charCodeAt(i);
      if (code === 0x1b) {
        this.state = State.Escape;
      } else if (code === 0x9b) {
        this.startCsi();
      } else if (code === 0x18 || code === 0x1a) {
        this.state = State.Idle;
      } else if (code < 0x20 || code === 0x7f || code === 0xfeff) {
        // Executed or ignored inside the sequence, which goes on.
      } else if (this.state === State.Escape) {
        if (data[i] === '[') this.startCsi();
        else this.state = State.Idle;
      } else if (code >= 0x30 && code <= 0x39) {
        if (!this.counted) this.count = Math.min(this.count * 10 + code - 0x30, COUNT_CAP);
      } else if (code === 0x3a || code === 0x3b) {
        this.counted = true;
      } else {
        const final = data[i];
        let limit = Object.hasOwn(LIMITS, final) ? LIMITS[final](cols, rows) : null;
        if (limit !== null && final === 'b') {
          const screen = limit;
          limit = Math.min(screen, Math.max(cols, REP_SCREENS_PER_CALL * screen - repeated));
          if (limit < screen && this.count > limit) this.shortened = true;
          repeated += Math.min(this.count || 1, limit);
        }
        if (limit !== null && this.count > limit) {
          out += `${data.slice(copied, i)}\x1b[${limit}${final}`;
          copied = i + 1;
        }
        this.state = State.Idle;
      }
      i += 1;
    }
    return copied === 0 ? data : out + data.slice(copied);
  }

  private startCsi(): void {
    this.state = State.Csi;
    this.count = 0;
    this.counted = false;
  }
}
