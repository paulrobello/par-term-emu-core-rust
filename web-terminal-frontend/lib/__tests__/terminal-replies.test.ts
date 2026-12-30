/**
 * RC-122: the server's terminal answers every query; a reply from xterm.js
 * arrives at the program a second time.
 */
import { describe, it, expect } from 'vitest';
import { Terminal } from '@xterm/xterm';
import {
  ignoreServerIgnored,
  isColorReply,
  suppressTerminalReplies,
  watchServerOnly,
} from '@/lib/terminal-replies';

const write = (term: Terminal, data: string) => new Promise<void>((done) => term.write(data, done));

describe('suppressTerminalReplies', () => {
  it('silences the queries the real xterm.js answers', async () => {
    const term = new Terminal({ allowProposedApi: true });
    const replies: string[] = [];
    term.onData((d) => replies.push(d));
    suppressTerminalReplies(term.parser);
    await write(term, '\x1b[c\x1b[>c\x1b[=c\x1b[5n\x1b[6n\x1b[?6n\x1b[4$p\x1b[?25$p\x1bP$qm\x1b\\\x1bP$q"p\x1b\\');
    expect(replies).toEqual([]);
    term.dispose();
  });

  it('swallows color queries and leaves color sets to xterm.js', () => {
    const osc = new Map<number, (data: string) => boolean | Promise<boolean>>();
    suppressTerminalReplies({
      registerCsiHandler: () => ({ dispose() {} }),
      registerDcsHandler: () => ({ dispose() {} }),
      registerOscHandler: (id: number, fn: (data: string) => boolean | Promise<boolean>) => {
        osc.set(id, fn);
        return { dispose() {} };
      },
    } as never);
    expect(osc.get(4)?.('1;?')).toBe(true);
    expect(osc.get(4)?.('1;#ff0000')).toBe(false);
    for (const id of [10, 11, 12]) {
      expect(osc.get(id)?.('?')).toBe(true);
      expect(osc.get(id)?.('?;?')).toBe(true);
      expect(osc.get(id)?.('#000000')).toBe(false);
    }
  });
});

// Terminal.tsx closes its restore bracket behind CAN, so content cut off in
// the middle of a sequence cannot swallow the closing marker.
describe('CAN before a marker', () => {
  it('ends an unterminated sequence in the real xterm.js', async () => {
    for (const cut of ['\x1b]0;title', '\x1bP$q', '\x1b[?10', '\x1b']) {
      const term = new Terminal({ allowProposedApi: true });
      const seen: string[] = [];
      term.parser.registerOscHandler(7717, (data) => { seen.push(data); return true; });
      await write(term, `\x1b]7717;1\x07abc${cut}`);
      await write(term, '\x18\x1b]7717;0\x07');
      expect(seen, JSON.stringify(cut)).toEqual(['1', '0']);
      term.dispose();
    }
  });
});

// One OSC may set a color and query another. The set must reach xterm.js, so
// its reply is dropped on the way out. Only an opened terminal answers.
describe('color replies of a mixed sequence', () => {
  it('are all recognized, and typed input is not', async () => {
    const term = new Terminal({ allowProposedApi: true });
    const host = document.body.appendChild(document.createElement('div'));
    term.open(host);
    const data: string[] = [];
    term.onData((d) => data.push(d));
    suppressTerminalReplies(term.parser);
    await write(term, '\x1b]4;1;#ff0000;2;?\x07\x1b]10;#00ff00;?\x07\x1b]11;#000000;?\x07\x1b]12;#ffffff;?\x07');

    expect(data.length).toBe(3);
    expect(data.filter((d) => !isColorReply(d))).toEqual([]);
    for (const typed of ['a', '\x1b]', '\x1b[A', '\x1bOP', 'ls\r']) expect(isColorReply(typed)).toBe(false);
    term.dispose();
    host.remove();
  });
});

// The server's terminal ignores these, so the page must too.
describe('what the server ignores', () => {
  const screenAfter = async (data: string) => {
    const term = new Terminal({ cols: 20, rows: 3, allowProposedApi: true });
    ignoreServerIgnored(term.parser);
    await write(term, data);
    const text = [0, 1, 2].map((i) => term.buffer.active.getLine(i)?.translateToString(true) ?? '');
    term.dispose();
    return text;
  };

  it.each([
    ['DECIC', "\x1b['}"],
    ['DECDC', "\x1b['~"],
    ['SL', '\x1b[ @'],
    ['SR', '\x1b[ A'],
  ])('leaves the screen alone on %s', async (_name, sequence) => {
    expect(await screenAfter(`abcdef\r\nghij\x1b[1;2H${sequence}`)).toEqual(['abcdef', 'ghij', '']);
  });

  it.each(['A', '4', 'C', '5', 'R', 'Q', 'K', 'Y', 'E', '6', 'Z', 'H', '7', '='])(
    'keeps ASCII after designating the set %s',
    async (final) => {
      expect((await screenAfter(`\x1b(${final}#@[\\]{|}~\x1b)${final}\x0e#@[`))[0]).toBe('#@[\\]{|}~#@[');
    },
  );

  it('keeps line drawing', async () => {
    expect((await screenAfter('\x1b(0qqq\x1b(Bq'))[0]).toBe('───q');
  });
});

describe('what only the server runs', () => {
  const seenFor = async (data: string) => {
    const term = new Terminal({ allowProposedApi: true });
    let seen = 0;
    watchServerOnly(term.parser, () => { seen += 1; });
    await write(term, data);
    term.dispose();
    return seen;
  };

  it.each(['$v', '$x', '$z', '${', '$r', '$t'])('reports CSI %s', async (tail) => {
    expect(await seenFor(`\x1b[1;1;2;2${tail}`)).toBe(1);
  });

  // The server restores what xterm.js keeps: pushed colours and the palette.
  it.each([['XTPOPCOLORS', '\x1b[#Q'], ['a full reset', '\x1bc']])('reports %s', async (_name, data) => {
    expect(await seenFor(data)).toBe(1);
  });

  it('reports DECLRMM among other modes, and no other mode', async () => {
    expect(await seenFor('\x1b[?69h\x1b[?25;69l\x1b[?25h\x1b[?1049l\x1b[$p')).toBe(2);
  });
});
