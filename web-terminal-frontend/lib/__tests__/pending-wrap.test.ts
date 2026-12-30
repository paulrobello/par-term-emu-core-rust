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
