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

const isSkinTone = (cp: number): boolean => cp >= 0x1f3fb && cp <= 0x1f3ff;
const isRegional = (cp: number): boolean => cp >= 0x1f1e6 && cp <= 0x1f1ff;
const isEmoji = (cp: number): boolean => (cp >= 0x2600 && cp <= 0x27bf) || (cp >= 0x1f000 && cp <= 0x1ffff);

interface Core {
  _bufferService?: { cols: number; buffer: { x: number } };
  _inputHandler?: {
    print(data: Uint32Array, start: number, end: number): void;
    _parser?: {
      precedingJoinState: number;
      setPrintHandler(handler: (data: Uint32Array, start: number, end: number) => void): void;
    };
  };
}

const isMark = (cp: number): boolean => wcwidth(cp) === 0 || inTable(MARKS_WITH_WIDTH, cp);

/**
 * Returns what charProperties calls for a character that takes cells of its own.
 *
 * A wide character that does not fit makes xterm.js clear the rest of the row
 * before it wraps; the server, like xterm, keeps the last cell. With the cursor
 * already past it there is nothing to clear.
 *
 * Also, xterm.js forgets the character before the cursor at every escape sequence, so
 * a mark printed after one gets a column of its own. The server attaches it to
 * the cell before the cursor whatever came between, and drops it in column 0.
 */
function patchPrint(term: Terminal): (width: number) => void {
  // Set only while printing: the WebGL renderer asks for widths too.
  let printing = false;
  const core = (term as unknown as { _core?: Core })._core;
  const service = core?._bufferService;
  const input = core?._inputHandler;
  const parser = input?._parser;
  const skipLastColumn = (width: number): void => {
    if (printing && width === 2 && service && service.buffer.x === service.cols - 1 && term.modes.wraparoundMode) {
      service.buffer.x = service.cols;
    }
  };
  if (!service?.buffer || typeof input?.print !== 'function' || typeof parser?.setPrintHandler !== 'function') {
    return skipLastColumn;
  }

  // What charProperties would have handed on after the cell before the cursor.
  const stateBefore = (): number => {
    const buffer = term.buffer.active;
    const line = buffer.getLine(buffer.baseY + buffer.cursorY);
    let cell = line?.getCell(buffer.cursorX - 1);
    if (cell?.getWidth() === 0) cell = line?.getCell(buffer.cursorX - 2);
    if (!cell) return 0;
    const cps = [...cell.getChars()].map((c) => c.codePointAt(0) ?? 0);
    if (cps.length === 0) return value(0, cell.getWidth());
    const state =
      (isEmoji(cps[0]) ? EMOJI : 0) |
      (cps.length === 1 && isRegional(cps[0]) ? REGIONAL : 0) |
      (cps[cps.length - 1] === 0x200d ? ZWJ : 0);
    return value(state, cell.getWidth());
  };

  const print = (data: Uint32Array, start: number, end: number): void => {
    printing = true;
    try {
      input.print(data, start, end);
    } finally {
      printing = false;
    }
  };

  // REP: the server repeats the last code point only, and nothing when that one
  // joins the cell before it. xterm.js repeats the whole cluster.
  let last = 0;
  term.parser.registerCsiHandler({ final: 'b' }, (params) => {
    // Nothing right before it, or ASCII, which the built-in maps to the charset.
    if (!parser.precedingJoinState) return true;
    if (last < 0x80) return false;
    if (!isMark(last) && !isSkinTone(last)) {
      const count = Number(params[0]) || 1;
      print(new Uint32Array(count).fill(last), 0, count);
    }
    return true;
  });

  const onRightHalf = (): boolean => {
    const buffer = term.buffer.active;
    const line = buffer.getLine(buffer.baseY + buffer.cursorY);
    return line?.getCell(buffer.cursorX - 1)?.getWidth() === 2;
  };

  // With the cursor on the right half of a wide character, xterm.js blanks that
  // character before it looks at what comes. The server attaches a mark to it
  // and stays, and wraps before a wide character that does not fit. Returns
  // where the rest of the text starts.
  const printOnRightHalf = (data: Uint32Array, start: number, end: number): number => {
    let rest = start;
    while (rest < end && isMark(data[rest])) rest++;
    if (rest > start) {
      parser.precedingJoinState = stateBefore();
      service.buffer.x++;
      print(data, start, rest);
      service.buffer.x--;
      parser.precedingJoinState = 0;
    }
    if (rest < end && wcwidth(data[rest]) === 2 && service.buffer.x === service.cols - 1) {
      if (term.modes.wraparoundMode) service.buffer.x = service.cols;
      else rest++;
    }
    return rest;
  };

  parser.setPrintHandler((data, start, end) => {
    if (end > start) last = data[end - 1];
    if (parser.precedingJoinState === 0 && data[start] >= 0x80) {
      if (service.buffer.x === 0) while (start < end && isMark(data[start])) start++;
      else if (onRightHalf()) start = printOnRightHalf(data, start, end);
      else parser.precedingJoinState = stateBefore();
    }
    if (start < end) print(data, start, end);
  });
  return skipLastColumn;
}

export function applyServerWidths(term: Terminal): void {
  const skipLastColumn = patchPrint(term);
  const own = (state: number, width: number): number => {
    skipLastColumn(width);
    return value(state, width);
  };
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
        return before && state & REGIONAL ? value(EMOJI, 2, true) : own(REGIONAL | EMOJI, width);
      }
      if (isMark(cp)) {
        if (!before) return value(0, width);
        const zwj = cp === 0x200d;
        const widens = cp === 0xfe0f || before + width >= 2 || (zwj && (state & EMOJI) !== 0);
        const next = (state & EMOJI) | (zwj ? ZWJ : 0);
        return value(next, before === 1 && widens && columnFree() ? 2 : before, true);
      }
      if (before && state & ZWJ && state & EMOJI && isEmoji(cp)) {
        return value(EMOJI, before === 1 && columnFree() ? 2 : before, true);
      }
      return own(isEmoji(cp) ? EMOJI : 0, width);
    },
  });
  term.unicode.activeVersion = VERSION;
}
