/**
 * What follows a character written in the last column: the real xterm parses,
 * and the expected rows are what the server's terminal does.
 */
import { describe, it, expect } from 'vitest';
import { Terminal } from '@xterm/xterm';
import { endPendingWrapLikeTheServer } from '@/lib/pending-wrap';

const FULL = '0123456789';

/** Where the `Z` written after `data` lands, as [row, column]. */
async function zAfter(data: string): Promise<[number, number]> {
  const term = new Terminal({ cols: 10, rows: 4, allowProposedApi: true });
  endPendingWrapLikeTheServer(term);
  await new Promise<void>((done) => term.write(`${data}Z`, done));
  const buffer = term.buffer.active;
  for (let row = 0; row < term.rows; row++) {
    const col = buffer.getLine(buffer.baseY + row)?.translateToString(true).indexOf('Z') ?? -1;
    if (col >= 0) return [row, col];
  }
  throw new Error('no Z on screen');
}

describe('a pending wrap the server ends', () => {
  it.each([
    ['EL', '\x1b[K', 9],
    ['EL 2', '\x1b[2K', 9],
    ['DECSEL', '\x1b[?K', 9],
    ['DECSEL 2', '\x1b[?2K', 9],
    ['ED', '\x1b[J', 9],
    ['ED 2', '\x1b[2J', 9],
    ['DECSED', '\x1b[?J', 9],
    ['DECSED 2', '\x1b[?2J', 9],
    ['HT', '\t', 9],
    ['CHT', '\x1b[I', 9],
    ['CBT', '\x1b[Z', 8],
    ['DECSTR', '\x1b[!p', 9],
    ['DECAWM off', '\x1b[?7l', 9],
  ])('after %s', async (_name, sequence, col) => {
    expect(await zAfter(FULL + sequence)).toEqual([0, col]);
  });
});

describe('a pending wrap the server keeps', () => {
  it.each([
    ['DCH', `${FULL}\x1b[P`],
    ['ICH', `${FULL}\x1b[@`],
    ['DECRC', `${FULL}\x1b7\r\x1b8`],
    ['SCORC', `${FULL}\x1b[s\r\x1b[u`],
    ['DECRST 1048', `${FULL}\x1b[?1048h\r\x1b[?1048l`],
    ['DECRST 1049', `${FULL}\x1b[?1049h\x1b[H\x1b[?1049l`],
  ])('through %s', async (_name, data) => {
    expect(await zAfter(data)).toEqual([1, 0]);
  });

  it('but not through a restore with autowrap off', async () => {
    expect(await zAfter(`${FULL}\x1b7\r\x1b[?7l\x1b8`)).toEqual([0, 9]);
  });
});

it('does nothing to a terminal without the internals', () => {
  expect(() => endPendingWrapLikeTheServer({} as Terminal)).not.toThrow();
});

async function run(data: string): Promise<Terminal> {
  const term = new Terminal({ cols: 10, rows: 4, allowProposedApi: true });
  endPendingWrapLikeTheServer(term);
  await new Promise<void>((done) => term.write(data, done));
  return term;
}

const rows = (term: Terminal): string[] =>
  Array.from(
    { length: term.rows },
    (_, row) => term.buffer.active.getLine(term.buffer.active.baseY + row)?.translateToString(true) ?? '',
  );

describe.each([
  ['the main screen', ''],
  ['the alternate screen', '\x1b[?1049h'],
])('erasing to the cursor in the last column of %s', (_name, screen) => {
  it.each([
    ['ED 1', '\x1b[1J'],
    ['DECSED 1', '\x1b[?1J'],
  ])('%s at the bottom right corner leaves the page running', async (_form, erase) => {
    const term = await run(`${screen}abc\x1b[4;10H${erase}\x1b[HNEXT`);
    expect(rows(term)).toEqual(['NEXT', '', '', '']);
  });

  it.each([
    ['ED 1', '\x1b[1J'],
    ['DECSED 1', '\x1b[?1J'],
  ])('%s keeps a pending wrap in the corner', async (_form, erase) => {
    const term = await run(`${screen}\x1b[4;1H${FULL}${erase}Z`);
    expect(rows(term)).toEqual(['', '', '', 'Z']);
  });
});

it('unwraps the row below the erase, counted from the screen and not from the history', async () => {
  const history = '\r\n'.repeat(6);
  const term = await run(`${history}\x1b[H${'x'.repeat(25)}\x1b[1;10H\x1b[1J`);
  const buffer = term.buffer.active;
  expect(buffer.baseY).toBeGreaterThan(0);
  expect(buffer.getLine(buffer.baseY + 1)?.isWrapped).toBe(false);
  expect(buffer.getLine(buffer.baseY + 2)?.isWrapped).toBe(true);
});

it('keeps protected cells through DECSED 1 in the last column', async () => {
  const term = await run('\x1b[1"qP\x1b[0"qab\x1b[2;10H\x1b[1"qQ\x1b[0"q\x1b[2;10H\x1b[?1J');
  expect(rows(term).slice(0, 2)).toEqual(['P', '         Q']);
});

describe('a pending wrap ends on a screen switch', () => {
  it.each([
    ['DECSET 1049', `${FULL}\x1b[?1049h`],
    ['DECSET 47', `${FULL}\x1b[?47h`],
    ['DECSET 1047', `${FULL}\x1b[?1047h`],
    ['DECRST 47', `\x1b[?47h${FULL}\x1b[?47l`],
    ['DECRST 1047', `\x1b[?1047h${FULL}\x1b[?1047l`],
  ])('on %s', async (_name, data) => {
    expect(await zAfter(data)).toEqual([0, 9]);
  });

  it('a second DECSET 1049 clears the alternate screen with the default background', async () => {
    const term = await run('\x1b[?1049habc\x1b[41m\x1b[?1049h');
    expect(rows(term)).toEqual(['', '', '', '']);
    expect(term.buffer.active.getLine(0)?.getCell(0)?.isBgDefault()).toBeTruthy();
  });

  it('DECSET 47 on the alternate screen keeps it', async () => {
    expect(rows(await run('\x1b[?47habc\x1b[?47h'))[0]).toBe('abc');
  });
});

describe('origin mode is saved with the cursor', () => {
  // Region rows 2..3: with origin mode on, CSI H goes to row index 1.
  const on = '\x1b[2;3r\x1b[?6h';
  const pairs = [
    ['DECSC/DECRC', '\x1b7', '\x1b8'],
    ['SCOSC/SCORC', '\x1b[s', '\x1b[u'],
    ['1048', '\x1b[?1048h', '\x1b[?1048l'],
  ];

  it.each(pairs)('%s brings it back', async (_name, save, restore) => {
    const term = await run(`${on}${save}\x1b[?6l${restore}`);
    expect(term.modes.originMode).toBe(true);
    expect(await zAfter(`${on}${save}\x1b[?6l${restore}\x1b[H`)).toEqual([1, 0]);
  });

  it.each(pairs)('%s turns it off again, without clamping the row', async (_name, save, restore) => {
    const data = `\x1b[4;5H${save}${on}${restore}`;
    expect((await run(data)).modes.originMode).toBe(false);
    expect(await zAfter(data)).toEqual([3, 4]);
  });

  it.each(pairs)('%s restore without a save turns it off', async (_name, _save, restore) => {
    expect((await run(`${on}${restore}`)).modes.originMode).toBe(false);
  });

  it('1049 brings it back on leaving the alternate screen', async () => {
    const term = await run(`${on}\x1b[?1049h\x1b[?6l\x1b[?1049l`);
    expect(term.modes.originMode).toBe(true);
  });

  it('keeps one save per screen', async () => {
    const term = await run(`${on}\x1b7\x1b[?47h\x1b[?6l\x1b7\x1b[?47l\x1b8`);
    expect(term.modes.originMode).toBe(true);
    const alternate = await run(`\x1b[?6l\x1b7\x1b[?47h\x1b[?6h\x1b7\x1b[?6l\x1b8`);
    expect(alternate.modes.originMode).toBe(true);
  });

  // xterm.js replaces its mode object on a reset.
  it.each(pairs)('%s still works after a full reset', async (_name, save, restore) => {
    expect((await run(`\x1bc${on}${save}\x1b[?6l${restore}`)).modes.originMode).toBe(true);
    expect((await run(`\x1bc${save}${on}${restore}`)).modes.originMode).toBe(false);
  });

  it('forgets it at DECSTR', async () => {
    expect((await run(`${on}\x1b7\x1b[!p\x1b8`)).modes.originMode).toBe(false);
  });

  it('limits a restored row to the bottom of the region', async () => {
    const data = '\x1b[?6h\x1b[4;1H\x1b7\x1b[1;2r\x1b8';
    expect(await zAfter(data)).toEqual([1, 0]);
  });
});

/** The server's screen after `data`, on a terminal big enough to scroll. */
async function sized(data: string, rowCount = 8): Promise<Terminal> {
  const term = new Terminal({ cols: 10, rows: rowCount, allowProposedApi: true });
  endPendingWrapLikeTheServer(term);
  await new Promise<void>((done) => term.write(data, done));
  return term;
}

const cursor = (term: Terminal): [number, number] => [term.buffer.active.cursorY, term.buffer.active.cursorX];

const history = (term: Terminal): string[] =>
  Array.from(
    { length: term.buffer.active.baseY },
    (_, row) => term.buffer.active.getLine(row)?.translateToString(true) ?? '',
  );

/** The background of each screen row's first cell, `-` for the default one. */
const backgrounds = (term: Terminal): (number | '-')[] =>
  Array.from({ length: term.rows }, (_, row) => {
    const cell = term.buffer.active.getLine(term.buffer.active.baseY + row)?.getCell(0);
    return !cell || cell.isBgDefault() ? '-' : cell.getBgColor();
  });

describe('a restored cursor keeps its screen row when the screen scrolled', () => {
  it.each([
    ['DECSC/DECRC', '\x1b7', '\x1b8'],
    ['SCOSC/SCORC', '\x1b[s', '\x1b[u'],
    ['1048', '\x1b[?1048h', '\x1b[?1048l'],
  ])('%s after one and three line feeds', async (_name, save, restore) => {
    for (const feeds of [1, 3]) {
      const term = await sized(`\x1b[4;1Hlast${save}${'\r\nnew'.repeat(feeds)}${restore}X`, 4);
      expect(cursor(term)).toEqual([3, 5]);
      expect(rows(term)[3]).toBe('new X');
    }
  });

  it('1049, with a scroll before the switch', async () => {
    const term = await sized('\x1b[4;1H\x1b7\r\nnew\x1b[4;5H\x1b[?1049h\x1b[?1049lX', 4);
    expect(cursor(term)).toEqual([3, 5]);
    const scrolled = await sized('\x1b[4;5H\x1b[?1049h\x1b[?47l\r\n\n\x1b[?1049lX', 4);
    expect(cursor(scrolled)).toEqual([3, 5]);
  });

  it('without a save, goes to the first row', async () => {
    expect(cursor(await sized('\r\n\r\n\x1b8', 4))).toEqual([0, 0]);
  });
});


describe('the margins belong to the screen, not the buffer', () => {
  const margins = (term: Terminal) => {
    const { buffer } = (term as unknown as { _core: { _bufferService: { buffer: { scrollTop: number; scrollBottom: number } } } })
      ._core._bufferService;
    return [buffer.scrollTop, buffer.scrollBottom];
  };

  it.each([47, 1047, 1049])('mode %i carries them both ways', async (mode) => {
    expect(margins(await sized(`\x1b[2;4r\x1b[?${mode}h`))).toEqual([1, 3]);
    expect(margins(await sized(`\x1b[2;4r\x1b[?${mode}h\x1b[3;6r\x1b[?${mode}l`))).toEqual([2, 5]);
    expect(margins(await sized(`\x1b[2;4r\x1b[?${mode}h\x1b[r\x1b[?${mode}l`))).toEqual([0, 7]);
  });

  it('limits a row restored by 1049 to the carried margin', async () => {
    const term = await sized('\x1b[?6h\x1b[8;1H\x1b[?1049h\x1b[1;4r\x1b[?1049l');
    expect(cursor(term)).toEqual([3, 0]);
  });
});


describe('the alternate screen is entered with the default background', () => {
  it.each([47, 1047, 1049])('mode %i', async (mode) => {
    const enter = `\x1b[44m\x1b[?${mode}h`;
    expect(backgrounds(await sized(enter))).toEqual(Array(8).fill('-'));
    expect(backgrounds(await sized(`${enter}text`))[0]).toBe(4);
    const back = await sized(`\x1b[41m\x1b[?${mode}h\x1b[42m\x1b[?${mode}l\x1b[Htext`);
    // 1049 restores the pen it saved; the others keep the one in force.
    expect(backgrounds(back)[0]).toBe(mode === 1049 ? 1 : 2);
  });

  it('keeps the row under origin mode', async () => {
    // Above the region, where clearing the screen would pull it down.
    const data = '\x1b[3;6r\x1b[?6h\x1b[?47h\x1b[?6l\x1b[1;4H\x1b[?47l\x1b7\x1b[?6h\x1b[?47h';
    expect(cursor(await sized(data))[0]).toBe(2);
  });
});


describe('a relative move under origin mode', () => {
  // Region rows 3..6 and the cursor on row 4, column 3 (indexes 3 and 2).
  const start = '\x1b[3;6r\x1b[?6h\x1b[2;3H';
  it.each([
    ['CUU', '\x1b[A', [2, 2]],
    ['CUU past the top', '\x1b[9A', [2, 2]],
    ['CUD', '\x1b[B', [4, 2]],
    ['CUD past the bottom', '\x1b[9B', [5, 2]],
    ['CUF', '\x1b[2C', [3, 4]],
    ['CUB', '\x1b[D', [3, 1]],
    ['CNL', '\x1b[E', [4, 0]],
    ['CPL', '\x1b[F', [2, 0]],
    ['CHA', '\x1b[7G', [3, 6]],
    ['VPR', '\x1b[e', [4, 2]],
    ['HPR', '\x1b[2a', [3, 4]],
    ['HPA', '\x1b[7`', [3, 6]],
  ])('%s', async (_name, move, where) => {
    const term = await sized(start + move);
    expect(cursor(term)).toEqual(where);
    expect(term.modes.originMode).toBe(true);
  });
});


describe('VPR stops at the bottom margin', () => {
  it.each([
    ['from the margin', '\x1b[4;1H\x1b[e', 3],
    ['with a count', '\x1b[2;1H\x1b[9e', 3],
    ['from below the region', '\x1b[6;1H\x1b[9e', 7],
  ])('%s', async (_name, data, row) => {
    expect(cursor(await sized(`\x1b[2;4r${data}`))[0]).toBe(row);
  });
});


describe('CSI S sends the top lines to the history', () => {
  const lines = 'one\r\ntwo\r\nthree';

  it.each([
    ['the whole screen', ''],
    ['margins 1-3', '\x1b[1;3r'],
  ])('with %s', async (_name, margins) => {
    const term = await sized(`${lines}${margins}\x1b[2;2H\x1b[2S`);
    expect(history(term)).toEqual(['one', 'two']);
    expect(rows(term)[0]).toBe('three');
    expect(cursor(term)).toEqual([1, 1]);
  });

  it('counts no more than the region has rows', async () => {
    expect((await sized(`${lines}\x1b[1;3r\x1b[99S`)).buffer.active.baseY).toBe(3);
  });

  it('keeps the background of the pen on the new lines', async () => {
    expect(backgrounds(await sized('\x1b[44m\x1b[2S', 4))).toEqual(['-', '-', 4, 4]);
  });

  it('leaves no history from the alternate screen or a lower region', async () => {
    expect((await sized(`\x1b[?1049h${lines}\x1b[2S`)).buffer.active.baseY).toBe(0);
    const term = await sized(`${lines}\x1b[2;4r\x1b[2S`);
    expect(term.buffer.active.baseY).toBe(0);
    expect(rows(term).slice(0, 4)).toEqual(['one', '', '', '']);
  });

  it('does not move a reader who has scrolled up', async () => {
    const term = await sized(`${'x\r\n'.repeat(20)}`);
    term.scrollLines(-5);
    const top = term.buffer.active.viewportY;
    await new Promise<void>((done) => term.write('\x1b[2S', done));
    expect(term.buffer.active.viewportY).toBe(top);
    expect(term.buffer.active.baseY).toBeGreaterThan(top + 5);
  });
});


describe('CSI T fills the new lines with the background of the pen', () => {
  const lines = 'one\r\ntwo\r\nthree\r\nfour\r\nfive';

  it.each([
    ['the whole screen', '\x1b[2T', [4, 4, '-', '-', '-'], ['', '', 'one', 'two', 'three']],
    ['margins 2-4', '\x1b[2;4r\x1b[T', ['-', 4, '-', '-', '-'], ['one', '', 'two', 'three', 'five']],
    ['a count above the region', '\x1b[2;4r\x1b[9T', ['-', 4, 4, 4, '-'], ['one', '', '', '', 'five']],
  ])('%s', async (_name, scroll, colours, text) => {
    const term = await sized(`${lines}\x1b[44m\x1b[3;2H${scroll}`, 5);
    expect(backgrounds(term)).toEqual(colours);
    expect(rows(term)).toEqual(text);
  });

  it('gives each new row its own line', async () => {
    const term = await sized('\x1b[44m\x1b[2T\x1b[HA', 4);
    expect(rows(term).slice(0, 2)).toEqual(['A', '']);
  });
});


describe('reverse wraparound is ignored', () => {
  it('a backspace does not go to the row above', async () => {
    expect(cursor(await sized('\x1b[?45h0123456789a\b\b\b'))).toEqual([1, 0]);
  });

  it('a backspace after a full line is as before', async () => {
    expect(cursor(await sized('\x1b[?45h0123456789\b'))).toEqual([0, 8]);
  });

  it('a list that holds it still turns autowrap off', async () => {
    expect((await sized('\x1b[?45;7l')).modes.wraparoundMode).toBe(false);
  });
});
