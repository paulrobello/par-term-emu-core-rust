/**
 * The clamp is checked against the real xterm.js parser. A recording handler
 * stands in front of xterm's own, so no unclamped count ever runs.
 */

import { describe, it, expect } from 'vitest';
import { Terminal } from '@xterm/xterm';
import { CsiCountClamp } from '@/lib/clamp-csi-counts';

const HUGE = 2147483647;
const LIMITS: Record<string, number> = { b: 80 * 24, S: 24, T: 24, L: 24, M: 24, I: 80, Z: 80 };

/** The counts xterm.js dispatches for `chunks` filtered in order. */
async function dispatched(final: string, chunks: string[]): Promise<number[]> {
  const term = new Terminal({ cols: 80, rows: 24, allowProposedApi: true });
  const seen: number[] = [];
  term.parser.registerCsiHandler({ final }, (params) => {
    seen.push(params[0] as number);
    return true;
  });
  const clamp = new CsiCountClamp();
  for (const chunk of chunks) {
    await new Promise<void>((done) => term.write(clamp.filter(chunk, 80, 24), done));
  }
  term.dispose();
  return seen;
}

const filtered = (data: string) => new CsiCountClamp().filter(data, 80, 24);

describe.each(Object.entries(LIMITS))('CSI %s', (final, limit) => {
  it.each([
    ['ESC [', `a\x1b[${HUGE}${final}z`],
    ['U+009B', `a\x9b${HUGE}${final}z`],
  ])('is limited however %s is split over two chunks', async (_, data) => {
    for (let at = 0; at <= data.length; at += 1) {
      expect(await dispatched(final, [data.slice(0, at), data.slice(at)]), `split at ${at}`).toEqual([limit]);
    }
  });

  it.each([
    ['one byte per chunk', `\x1b[${HUGE}${final}`.split('')],
    ['a C0 control inside', [`\x1b[21474\n83647${final}`]],
    ['a C0 control after ESC', [`\x1b\n[${HUGE}${final}`]],
    ['DEL inside', [`\x1b[\x7f${HUGE}${final}`]],
    ['a BOM inside', [`\x1b\ufeff[${HUGE}\ufeff${final}`]],
    ['leading zeros', [`\x1b[000000000000${HUGE}${final}`]],
    ['further parameters', [`\x1b[${HUGE};1${final}`]],
    ['subparameters', [`\x1b[${HUGE}:1${final}`]],
    ['an OSC before it', [`\x1b]0;title\x1b[${HUGE}${final}`]],
    ['a DCS before it', [`\x1bP$q\x1b[${HUGE}${final}`]],
    ['an APC before it', [`\x1b_x\x9b${HUGE}${final}`]],
    ['an aborted one before it', [`\x1b[5\x18\x1b[${HUGE}${final}`]],
  ])('is limited with %s', async (_, chunks) => {
    expect(await dispatched(final, chunks)).toEqual([limit]);
  });

  it.each([
    ['no count', `\x1b[${final}`],
    ['a zero count', `\x1b[0${final}`],
    ['the limit itself', `\x1b[${limit}${final}`],
    ['a large second parameter', `\x1b[1;${HUGE}${final}`],
    ['a prefix', `\x1b[?${HUGE}${final}`],
    ['another prefix', `\x1b[>${HUGE}${final}`],
    ['an intermediate', `\x1b[${HUGE} ${final}`],
    ['text in an OSC string', `\x1b]0;[${HUGE}${final}\x07`],
    ['text in a DCS string', `\x1bPq[${HUGE}${final}\x1b\\`],
    ['text in an APC string', `\x1b_[${HUGE}${final}\x1b\\`],
    ['an aborted sequence', `\x1b[\x18${HUGE}${final}`],
    ['an ESC intermediate', `\x1b([${HUGE}${final}`],
    ['non-ASCII inside', `\x1b[é${HUGE}${final}`],
  ])('leaves %s alone', (_, data) => {
    expect(filtered(data)).toBe(data);
  });
});

describe('CSI b', () => {
  it('still repeats the preceding character, a screenful at most', async () => {
    const term = new Terminal({ cols: 4, rows: 2, allowProposedApi: true });
    const clamp = new CsiCountClamp();
    for (const chunk of ['é\x1b[21474', '83647b']) {
      await new Promise<void>((done) => term.write(clamp.filter(chunk, 4, 2), done));
    }
    const lines = Array.from({ length: term.buffer.active.length }, (_, i) =>
      term.buffer.active.getLine(i)?.translateToString(true));
    expect(lines.join('')).toBe('é'.repeat(1 + 4 * 2));
    term.dispose();
  });
});

describe('output frames', () => {
  it('limits a count after a character whose UTF-8 bytes were split over frames', async () => {
    const bytes = new TextEncoder().encode(`é€😀\x1b[${HUGE}b`);
    for (let at = 0; at <= bytes.length; at += 1) {
      const decoder = new TextDecoder();
      const chunks = [bytes.slice(0, at), bytes.slice(at)].map((part) => decoder.decode(part, { stream: true }));
      expect(await dispatched('b', chunks), `split at byte ${at}`).toEqual([80 * 24]);
    }
  });
});

// Each repeat is a cell xterm.js writes, so a screen per sequence adds up.
describe('REP over many sequences', () => {
  const screen = 80 * 24;
  const counts = (data: string, clamp: CsiCountClamp) =>
    [...clamp.filter(data, 80, 24).matchAll(/\x1b\[(\d+)b/g)].map((m) => Number(m[1]));

  it('totals four screens plus one row each, and starts over next call', () => {
    const clamp = new CsiCountClamp();
    const first = counts(`a\x1b[${HUGE}b`.repeat(1000), clamp);
    expect(first.slice(0, 5)).toEqual([screen, screen, screen, screen, 80]);
    expect(first.reduce((sum, n) => sum + n, 0)).toBe(4 * screen + 996 * 80);
    expect(clamp.shortened).toBe(true);
    expect(counts(`a\x1b[${HUGE}b`, clamp)).toEqual([screen]);
    expect(clamp.shortened).toBe(false);
  });

  it('counts repeats that needed no cut', () => {
    const clamp = new CsiCountClamp();
    expect(counts(`a\x1b[${screen}b`.repeat(4) + 'a\x1b[500b', clamp).at(-1)).toBe(80);
    expect(clamp.shortened).toBe(true);
    expect(counts(`a\x1b[${screen}b`.repeat(4) + 'a\x1b[80b', clamp).at(-1)).toBe(80);
    expect(clamp.shortened).toBe(false);
  });
});
