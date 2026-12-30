/** The column after each string, as the server's terminal counts it. */
import { describe, it, expect } from 'vitest';
import { Terminal } from '@xterm/xterm';
import { applyServerWidths } from '@/lib/unicode-widths';
import { endPendingWrapLikeTheServer } from '@/lib/pending-wrap';

async function screen(data: string) {
  const term = new Terminal({ cols: 10, rows: 4, allowProposedApi: true });
  applyServerWidths(term);
  endPendingWrapLikeTheServer(term);
  await new Promise<void>((done) => term.write(data, done));
  const buffer = term.buffer.active;
  return {
    col: buffer.cursorX,
    row: buffer.cursorY,
    lines: [0, 1].map((row) => buffer.getLine(row)?.translateToString(true) ?? ''),
  };
}

describe('column after a string', () => {
  it.each([
    ['plain', 'ab', 2],
    ['CJK', '\u6f22', 2],
    ['flag', '\u{1f1eb}\u{1f1f7}', 2],
    ['warning sign', '\u26a0\ufe0f', 2],
    ['heart', '\u2764\ufe0f', 2],
    ['keycap', '1\ufe0f\u20e3', 2],
    ['skin tone', '\u{1f44d}\u{1f3fd}', 2],
    ['family', '\u{1f468}\u200d\u{1f469}\u200d\u{1f467}', 2],
    ['melting face', '\u{1fae0}', 2],
    ['heart on fire', '\u2764\ufe0f\u200d\u{1f525}', 2],
    ['heart, joiner', '\u2764\u200d\u{1f525}', 2],
    ['three indicators', '\u{1f1eb}\u{1f1f7}\u{1f1eb}', 3],
    ['combining mark', 'e\u0301', 1],
  ])('%s', async (_name, text, col) => {
    expect((await screen(text)).col).toBe(col);
  });
});

// The last column: a character that joins the one before it must not wrap.
describe('in the last column', () => {
  it.each([
    ['U+FE0F', '\ufe0f'],
    ['a skin tone', '\u{1f3fd}'],
    ['a combining mark', '\u0301'],
  ])('%s stays on its row, and the next character wraps', async (_name, mark) => {
    const held = await screen(`012345678\u2764${mark}`);
    expect([held.row, held.lines[1]]).toEqual([0, '']);
    expect(held.lines[0]).toBe(`012345678\u2764${mark}`);
    expect((await screen(`012345678\u2764${mark}Z`)).lines[1]).toBe('Z');
  });

  it('an erase after a joined mark still ends the wrap', async () => {
    const after = await screen('012345678\u2764\ufe0f\x1b[KZ');
    expect([after.lines[0], after.lines[1]]).toEqual(['012345678Z', '']);
  });

  it('a flag moves to the next row whole', async () => {
    const after = await screen('012345678\u{1f1eb}\u{1f1f7}');
    expect(after.lines[1]).toBe('\u{1f1eb}\u{1f1f7}');
  });
});

it('does nothing to a terminal that takes no provider', () => {
  expect(() => applyServerWidths({ unicode: { activeVersion: '' } } as unknown as Terminal)).not.toThrow();
});
