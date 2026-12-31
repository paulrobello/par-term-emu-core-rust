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

describe('a joining character after an escape sequence', () => {
  const SGR = '\x1b[31m';
  it.each([
    ['a combining mark', 'e', '\u0301', 1],
    ['a mark on a wide character', '\u6f22', '\u0301', 2],
    ['a skin tone', '\u{1f44d}', '\u{1f3fd}', 2],
    ['U+FE0F', '\u26a0', '\ufe0f', 2],
    ['the second half of a flag', '\u{1f1eb}', '\u{1f1f7}', 2],
    ['an emoji after a joiner', '\u{1f468}\u200d', '\u{1f469}', 2],
  ])('%s joins the cell before the cursor', async (_name, first, second, col) => {
    const after = await screen(`${first}${SGR}${second}`);
    expect([after.col, after.lines[0]]).toEqual([col, first + second]);
  });

  it('joins the last cell of a full line', async () => {
    const after = await screen(`012345678e${SGR}\u0301`);
    expect([after.row, after.lines]).toEqual([0, ['012345678e\u0301', '']]);
  });

  it('a third indicator does not join a flag', async () => {
    expect((await screen(`\u{1f1eb}\u{1f1f7}${SGR}\u{1f1eb}`)).col).toBe(3);
  });

  it.each([
    ['nothing', '\u0301', 0, ''],
    ['text after it', '\u0301\u0301a', 1, 'a'],
  ])('a mark in column 0 is dropped, with %s', async (_name, text, col, line) => {
    const after = await screen(SGR + text);
    expect([after.col, after.lines[0]]).toEqual([col, line]);
  });
});

it('a wide character from the last column keeps the cell it skips', async () => {
  const after = await screen('0123456789\r\x1b[9C\u6f22');
  expect(after.lines).toEqual(['0123456789', '\u6f22']);
});

it('a wide character in the last column with autowrap off is left to the page', async () => {
  const after = await screen('0123456789\x1b[?7l\r\x1b[9C\u6f22');
  expect(after.row).toBe(0);
});

// Only the last code point repeats, and one that joins the cell before does not.
describe('REP', () => {
  it.each([
    ['a letter', 'a', 'aaaa|'],
    ['a wide character', '\u6f22', '\u6f22\u6f22\u6f22\u6f22|'],
    ['an accented letter', 'e\u0301', 'e\u0301|'],
    ['a skin tone', '\u{1f44d}\u{1f3fd}', '\u{1f44d}\u{1f3fd}|'],
    ['a flag', '\u{1f1eb}\u{1f1f7}', '\u{1f1eb}\u{1f1f7}\u{1f1f7}\u{1f1f7}\u{1f1f7}|'],
  ])('after %s', async (_name, text, line) => {
    expect((await screen(`${text}\x1b[3b|`)).lines[0]).toBe(line);
  });

  it('does nothing after an escape sequence', async () => {
    expect((await screen('\u6f22\x1b[31m\x1b[3b|')).lines[0]).toBe('\u6f22|');
  });

  it('keeps the line drawing charset', async () => {
    expect((await screen('\x1b(0q\x1b[2b')).lines[0]).toBe('\u2500\u2500\u2500');
  });
});

// The server writes on the right half of a wide character without blanking it first.
describe('the cursor on the right half of a wide character', () => {
  const WIDE = '\u6f22';
  const back = `${WIDE}\x1b[D`;
  // From a wait to wrap, CSI D goes to the left half.
  const lastColumn = `01234567${WIDE}\x1b[10G`;

  it('a mark joins the wide character and the cursor stays', async () => {
    const after = await screen(`${back}\u0301`);
    expect([after.col, after.lines[0]]).toEqual([1, `${WIDE}\u0301`]);
  });

  it('the next character lands there and blanks it', async () => {
    const after = await screen(`${back}\u0301X`);
    expect([after.col, after.lines[0]]).toEqual([2, ' X']);
  });

  it('a mark in the last column stays on its row', async () => {
    const after = await screen(`${lastColumn}\u0301`);
    expect([after.row, after.col, after.lines[0]]).toEqual([0, 9, `01234567${WIDE}\u0301`]);
  });

  it.each([
    ['', ''],
    [' after a mark', '\u0301'],
  ])('a wide character in the last column wraps first%s', async (_name, mark) => {
    const after = await screen(`${lastColumn}${mark}\u5b57`);
    expect(after.lines).toEqual([`01234567${WIDE}${mark}`, '\u5b57']);
  });

  it('a wide character in the last column is dropped with autowrap off', async () => {
    const after = await screen(`\x1b[?7l${lastColumn}\u5b57`);
    expect([after.col, after.lines]).toEqual([9, [`01234567${WIDE}`, '']]);
  });

  it('an ordinary character still blanks it', async () => {
    expect((await screen(`${back}X`)).lines[0]).toBe(' X');
  });
});
