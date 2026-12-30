/**
 * Character widths as the server's terminal counts them: its single-character
 * widths, and its grouping of a flag pair, a skin tone, U+FE0F and a ZWJ
 * sequence into the cell before (crates/par-term-emu-core/src/terminal/write.rs).
 */
import type { Terminal } from '@xterm/xterm';
import { MARKS_WITH_WIDTH, WIDE, ZERO } from './unicode-widths-table';

const VERSION = 'par-term';

// What xterm.js hands back with the next character: state, width, joined.
const REGIONAL = 1;
const EMOJI = 2;
const ZWJ = 4;
const value = (state: number, width: number, join = false): number =>
  (state << 3) | (width << 1) | (join ? 1 : 0);

// Sorted [first, last] pairs, flat.
const inTable = (table: readonly number[], cp: number): boolean => {
  let low = 0;
  let high = table.length / 2 - 1;
  while (low <= high) {
    const mid = (low + high) >> 1;
    if (cp < table[2 * mid]) high = mid - 1;
    else if (cp > table[2 * mid + 1]) low = mid + 1;
    else return true;
  }
  return false;
};

const wcwidth = (cp: number): 0 | 1 | 2 => {
  if (cp >= 0x20 && cp < 0x7f) return 1;
  if (inTable(ZERO, cp)) return 0;
  return inTable(WIDE, cp) ? 2 : 1;
};

const isRegional = (cp: number): boolean => cp >= 0x1f1e6 && cp <= 0x1f1ff;
const isEmoji = (cp: number): boolean => (cp >= 0x2600 && cp <= 0x27bf) || (cp >= 0x1f000 && cp <= 0x1ffff);

export function applyServerWidths(term: Terminal): void {
  if (typeof term.unicode?.register !== 'function') return;
  // A cluster widens only while the column after its first cell is free.
  const columnFree = (): boolean => term.buffer.active.cursorX < term.cols;
  term.unicode.register({
    version: VERSION,
    wcwidth,
    charProperties(cp: number, preceding: number): number {
      const width = wcwidth(cp);
      if (cp >= 0x20 && cp < 0x7f) return value(0, width);
      const before = (preceding >> 1) & 3;
      const state = preceding >> 3;
      if (isRegional(cp)) {
        // A pair may wrap: xterm.js then moves its first half along.
        return before && state & REGIONAL ? value(EMOJI, 2, true) : value(REGIONAL | EMOJI, width);
      }
      if (width === 0 || inTable(MARKS_WITH_WIDTH, cp)) {
        if (!before) return value(0, width);
        const zwj = cp === 0x200d;
        const widens = cp === 0xfe0f || before + width >= 2 || (zwj && (state & EMOJI) !== 0);
        const next = (state & EMOJI) | (zwj ? ZWJ : 0);
        return value(next, before === 1 && widens && columnFree() ? 2 : before, true);
      }
      if (before && state & ZWJ && state & EMOJI && isEmoji(cp)) {
        return value(EMOJI, before === 1 && columnFree() ? 2 : before, true);
      }
      return value(isEmoji(cp) ? EMOJI : 0, width);
    },
  });
  term.unicode.activeVersion = VERSION;
}
