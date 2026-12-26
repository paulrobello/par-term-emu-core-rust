/**
 * RC-122: the server's terminal answers every query; a reply from xterm.js
 * arrives at the program a second time.
 */
import { describe, it, expect } from 'vitest';
import { Terminal } from '@xterm/xterm';
import { isColorReply, suppressTerminalReplies } from '@/lib/terminal-replies';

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
