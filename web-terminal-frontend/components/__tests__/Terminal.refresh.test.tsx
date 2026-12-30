/**
 * What a refresh or a new Connected leaves on screen. The real xterm parses
 * the writes (never opened, so nothing renders): only it can show which
 * buffer and which text survive.
 */

import { describe, it, expect, vi, afterEach, beforeEach } from 'vitest';
import { render, cleanup, act } from '@testing-library/react';
import type { Terminal as XTermType } from '@xterm/xterm';
import type { TerminalConnectionCallbacks } from '@/lib/terminal-connection';

const callbacks: TerminalConnectionCallbacks[] = [];
const terms: XTermType[] = [];
const sent: (string | undefined)[] = [];

vi.mock('@/lib/terminal-connection', () => ({
  TerminalConnection: class {
    constructor(private readonly url: string, cbs: TerminalConnectionCallbacks) {
      callbacks.push(cbs);
    }
    getUrl() { return this.url; }
    isOpen() { return true; }
    connect() {}
    send(msg: { message: { case?: string } }) { sent.push(msg.message.case); }
    cancelRetry() {}
    stopHeartbeat() {}
    dispose() {}
  },
}));

vi.mock('@xterm/xterm', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@xterm/xterm')>();
  return {
    Terminal: class extends actual.Terminal {
      constructor(options: ConstructorParameters<typeof actual.Terminal>[0]) {
        super(options);
        terms.push(this);
      }
      override open() {}
      // The addon stubs have no `activate`; the real Unicode one does.
      override loadAddon(addon: Parameters<InstanceType<typeof actual.Terminal>['loadAddon']>[0]) {
        if ('activate' in addon) super.loadAddon(addon);
      }
      override focus() {}
      override refresh() {}
    },
  };
});
vi.mock('@xterm/addon-fit', () => ({ FitAddon: class { fit() {} } }));
vi.mock('@xterm/addon-webgl', () => ({ WebglAddon: class {} }));
vi.mock('@xterm/addon-web-links', () => ({ WebLinksAddon: class {} }));
vi.mock('@xterm/addon-image', () => ({ ImageAddon: class {} }));

const { default: Terminal } = await import('@/components/Terminal');

const cb = () => callbacks[0];
const term = () => terms.at(-1) as XTermType;
const run = () => act(() => { vi.advanceTimersByTime(100); });
const lines = () => {
  const buffer = term().buffer.active;
  return Array.from({ length: buffer.length }, (_, i) => buffer.getLine(i)?.translateToString(true) ?? '')
    .join('\n')
    .trimEnd();
};
const refresh = (content: string) =>
  act(() => {
    cb().onRefresh?.({ cols: 80, rows: 24, screenContent: new TextEncoder().encode(content) } as never);
  });
const output = (data: string) => act(() => { cb().onOutput?.(data); });
const greet = () =>
  act(() => { cb().onConnected?.({ sessionId: 's', cols: 80, rows: 24, graphics: [] } as never); });

beforeEach(() => {
  callbacks.length = 0;
  terms.length = 0;
  vi.useFakeTimers();
  render(<Terminal wsUrl="ws://localhost:9999/ws" />);
  act(() => { vi.advanceTimersByTime(500); });
  run();
  greet();
  run();
});

afterEach(() => {
  cleanup();
  vi.advanceTimersByTime(150);
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe('output still queued when the screen is replaced', () => {
  it('does not show under a refresh', () => {
    output('long line of build output');
    refresh('ok');
    run();
    expect(lines()).toBe('ok');
  });

  it('does not leave the page on the alternate screen', () => {
    output('\x1b[?1049hvim');
    refresh('shell$ ');
    run();
    expect(term().buffer.active.type).toBe('normal');
    expect(lines()).toBe('shell$');
  });

  it('does not keep the main screen from a full-screen snapshot', () => {
    output('stale\x1b[?1049h');
    refresh('main\x1b[?1049happ');
    run();
    expect(term().buffer.active.type).toBe('alternate');
    output('\x1b[?1049l');
    run();
    expect(lines()).toBe('main');
  });

  it('survives an unfinished sequence', () => {
    output('stale\x1b]0;half a title');
    refresh('ok');
    run();
    expect(lines()).toBe('ok');
  });

  it('does not show on a new connection', () => {
    output('\x1b[?1049hold session');
    greet();
    run();
    expect(term().buffer.active.type).toBe('normal');
    expect(lines()).toBe('');
  });
});

// A recording handler runs before xterm's own, which must never see a huge count.
describe('counts that xterm.js would loop over', () => {
  const HUGE = 2147483647;
  const countsFor = (final: string) => {
    const seen: number[] = [];
    term().parser.registerCsiHandler({ final }, (params) => {
      seen.push(params[0] as number);
      return true;
    });
    return seen;
  };

  it('limits CSI b in live output, split over frames, and in a snapshot', () => {
    const seen = countsFor('b');
    output(`a\x1b[${HUGE}b`);
    run();
    output('a\x1b[21474');
    run();
    output('83647b');
    run();
    refresh(`a\x1b[${HUGE}b`);
    run();

    expect(seen).toEqual([80 * 24, 80 * 24, 80 * 24]);
  });
});

// A large grid of 24-bit colours is over 1 MiB on screen alone.
describe('a snapshot over 1 MiB', () => {
  // xterm.js refuses a write once 50,000,000 characters wait, and a throw inside
  // the queue's drain would stop all drawing.
  it('leaves the rest of a huge write to the last one, under what xterm.js takes', async () => {
    const lengths: number[] = [];
    vi.spyOn(term(), 'write').mockImplementation((data, done) => {
      lengths.push(data.length);
      done?.();
    });
    output('x'.repeat(60_000_000));
    await act(() => vi.advanceTimersByTimeAsync(100));

    const before = lengths.slice(0, -1).reduce((sum, length) => sum + length, 0);
    expect(before).toBeLessThanOrEqual(50_000_000);
    expect(before + (lengths.at(-1) as number)).toBe(60_000_000);
    output('next');
    await act(() => vi.advanceTimersByTimeAsync(100));
    expect(lengths.at(-1)).toBe(4);
  });

  it('is shown, handed to xterm.js in pieces', async () => {
    const writes = vi.spyOn(term(), 'write');
    refresh(`${'\x1b[38;2;200;100;50;48;2;10;20;30mx\r'.repeat(50_000)}\x1b[0mshown`);
    await act(() => vi.advanceTimersByTimeAsync(2000));

    expect(lines()).toBe('shown');
    expect(writes.mock.calls.length).toBeGreaterThan(1);
    expect(Math.max(...writes.mock.calls.map(([data]) => data.length))).toBeLessThanOrEqual(128 * 1024);
  });
});

describe('notices keep their place in the output', () => {
  const inOrder = (...parts: string[]) => {
    const at = parts.map((part) => lines().indexOf(part));
    expect(at, lines()).toEqual([...at].sort((a, b) => a - b));
    expect(at, lines()).not.toContain(-1);
  };

  it.each([
    ['session end', () => cb().onShutdown?.('Shell exited', 'session-ended'), 'Session ended: Shell exited'],
    ['server error', () => cb().onServerError?.('boom'), 'Error: boom'],
    ['disconnect', () => cb().onConnectionClosed?.(), 'Disconnected from server'],
    ['connection error', () => cb().onConnectionError?.(), 'Connection error'],
    ['dropped message', () => cb().onDecodeError?.('bad'), 'message was dropped (bad)'],
  ])('draws a %s after the output of the same frame', async (_, notify, text) => {
    output('FINAL-LINE\r\n');
    act(() => { notify(); });
    output('LATER\r\n');
    await act(() => vi.advanceTimersByTimeAsync(100));

    inOrder('FINAL-LINE', text, 'LATER');
  });

  it('keeps a session end that arrives after output was dropped', async () => {
    vi.spyOn(document, 'hidden', 'get').mockReturnValue(true);
    output('x'.repeat(3 * 1024 * 1024));
    act(() => { cb().onServerError?.('early'); });
    output('y'.repeat(3 * 1024 * 1024));
    act(() => { cb().onShutdown?.('Shell exited', 'session-ended'); });
    await act(() => vi.advanceTimersByTimeAsync(100));

    inOrder('Error: early', 'Session ended: Shell exited');
  });

  it('keeps a notice still queued when a refresh replaces the screen', async () => {
    act(() => { cb().onServerError?.('boom'); });
    refresh('SCREEN\r\n');
    await act(() => vi.advanceTimersByTimeAsync(100));

    inOrder('SCREEN', 'Error: boom');
  });
});

describe('a session the server keeps refusing', () => {
  const refused = () =>
    act(() => {
      cb().onStatus?.('connecting');
      cb().onStatus?.('connected');
      cb().onServerError?.('session unavailable');
      cb().onStatus?.('disconnected');
      cb().onConnectionClosed?.();
    });
  const count = (text: string) => lines().split(text).length - 1;

  it('says so once, and again after a session was had', async () => {
    act(() => { cb().onStatus?.('disconnected'); });
    refused();
    refused();
    refused();
    await act(() => vi.advanceTimersByTimeAsync(100));
    expect(count('Error: session unavailable')).toBe(1);
    expect(count('Disconnected from server')).toBe(1);

    greet();
    await run();
    refused();
    await act(() => vi.advanceTimersByTimeAsync(100));
    expect(count('Error: session unavailable')).toBe(1);
  });

  it('repeats an error of a live session', async () => {
    act(() => { cb().onServerError?.('again'); cb().onServerError?.('again'); });
    await act(() => vi.advanceTimersByTimeAsync(100));
    expect(count('Error: again')).toBe(2);
  });
});

describe('a mode name that Object.prototype has', () => {
  it.each(['constructor', 'toString', 'hasOwnProperty'])('is ignored: %s', async (mode) => {
    act(() => { cb().onModeChanged?.(mode, true); });
    refresh('AFTER');
    await act(() => vi.advanceTimersByTimeAsync(100));
    expect(lines()).toBe('AFTER');
  });
});

// xterm.js keeps an OSC 8 link for as long as a marker on its line lives.
describe('a screen replacement', () => {
  const links = () =>
    (term() as unknown as { _core: { _oscLinkService: { _dataByLinkId: Map<number, unknown> } } })
      ._core._oscLinkService._dataByLinkId.size;
  const link = (n: number) => `\x1b]8;;http://host/${n}\x07link ${n}\x1b]8;;\x07\r\n`;

  it.each([['normal', ''], ['alternate', '\x1b[?1049h']])(
    'frees the links of the %s screen it replaces',
    (_name, enter) => {
      for (let i = 0; i < 20; i += 1) {
        output(`${enter}${link(2 * i)}${link(2 * i + 1)}`);
        run();
        expect(links()).toBe(2);
        refresh('ok');
        run();
        expect(links()).toBe(0);
      }
    },
  );
});

// xterm.js shows these differently from the server's terminal.
describe('output the page asks the screen for', () => {
  const settle = () => act(() => { vi.advanceTimersByTime(2000); });
  const refreshesAfter = (act_: () => void) => {
    settle();
    sent.length = 0;
    act_();
    run();
    settle();
    return sent.filter((c) => c === 'refresh').length;
  };

  it('asks once for repeats cut short', () => {
    expect(refreshesAfter(() => output('a\x1b[2147483647b'.repeat(10)))).toBe(1);
  });

  it('does not ask for repeats cut to one screen', () => {
    expect(refreshesAfter(() => output('a\x1b[2147483647b'))).toBe(0);
  });

  it('asks once for rectangle commands and margins', () => {
    expect(refreshesAfter(() => output('\x1b[?69h\x1b[65;1;1;5;5$x\x1b[1;1;2;2$z'))).toBe(1);
  });

  it('asks within 250 ms, then at most once a second', () => {
    settle();
    sent.length = 0;
    output('\x1b[1;1;2;2$z');
    act(() => { vi.advanceTimersByTime(250); });
    expect(sent).toEqual(['refresh']);
    output('\x1b[1;1;2;2$z');
    act(() => { vi.advanceTimersByTime(500); });
    expect(sent).toEqual(['refresh']);
    act(() => { vi.advanceTimersByTime(600); });
    expect(sent).toEqual(['refresh', 'refresh']);
  });

  it('does not ask for what refresh content carries', () => {
    expect(refreshesAfter(() => refresh('\x1b[?69h\x1b[1;1;2;2$z'))).toBe(0);
  });

  it.each([['XTPOPCOLORS', '\x1b[#Q'], ['a full reset', '\x1bc']])('asks once for %s, and not for one in refresh content', (_name, data) => {
    expect(refreshesAfter(() => output(data))).toBe(1);
    expect(refreshesAfter(() => refresh(`${data}SCREEN`))).toBe(0);
  });

  it('ignores C1 controls', () => {
    output('a\x9b2Jb\x85c\x90d');
    run();
    expect(lines()).toBe('a2Jbcd');
  });
});

// xterm.js keeps new line mode through a full reset; the server's terminal does
// not, and sends CSI 20 h with a screen only while the mode is on.
describe('new line mode', () => {
  const lf = () => {
    output('\x1b[Habc\ndef');
    run();
    return lines();
  };

  it.each([
    ['a program reset', () => output('\x1bc')],
    ['refresh content', () => refresh('')],
  ])('ends at %s', (_name, reset) => {
    output('\x1b[20h');
    run();
    expect(term().options.convertEol).toBe(true);
    reset();
    run();
    expect(lf()).toBe('abc\n   def');
  });

  it('stays on when refresh content turns it on', () => {
    refresh('\x1b[20h');
    run();
    expect(lf()).toBe('abc\ndef');
  });
});

// The server counts selection rows from the top of the screen. The terminal is
// never opened, so it keeps no selection: the rows handed to it are read back.
describe('a selection the server reports', () => {
  it.each([
    ['chars', { startCol: 0, startRow: 0, endCol: 6, endRow: 0 }, 'line 7'],
    ['line', { startCol: 0, startRow: 0, endCol: 0, endRow: 1 }, 'line 7\nline 8'],
  ])('lands on the screen row in %s mode, below scrollback', (mode, range, text) => {
    output(Array.from({ length: 30 }, (_, i) => `line ${i + 1}`).join('\r\n'));
    run();
    expect(term().buffer.active.baseY).toBe(6);
    const select = vi.spyOn(term(), 'select').mockImplementation(() => {});
    const selectLines = vi.spyOn(term(), 'selectLines').mockImplementation(() => {});
    act(() => { cb().onSelectionChanged?.({ cleared: false, mode, ...range } as never); });
    const [first, last] = mode === 'line'
      ? (selectLines.mock.calls[0] as [number, number])
      : [select.mock.calls[0][1], select.mock.calls[0][1]];
    const rows = Array.from({ length: last - first + 1 }, (_, i) =>
      term().buffer.active.getLine(first + i)?.translateToString(true));
    expect(rows.join('\n')).toBe(text);
  });
});

// The pane removes images and sizes them by its own cells; only a refresh shows both.
describe('images in the output', () => {
  const settle = () => act(() => { vi.advanceTimersByTime(3000); });
  const refreshes = () => sent.filter((c) => c === 'refresh').length;
  const after = (act_: () => void) => {
    settle();
    sent.length = 0;
    act_();
    settle();
    return refreshes();
  };
  const kitty = (keys: string, payload = '') => `\x1b_G${keys}${payload && `;${payload}`}\x1b\\`;
  const sixel = '\x1bPq#1;2;100;0;100#1!40~\x1b\\';
  const frame = () =>
    act(() => {
      cb().onInlineImage?.({ imageId: 1n, format: 'rgba', width: 1, height: 1, col: 0, row: 0, data: new Uint8Array(4) } as never);
    });
  // A 3 MiB image: two of them are past what the page holds for output.
  const mockCanvas = () => {
    vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue({
      createImageData: () => ({ data: new Uint8ClampedArray(4) }),
      putImageData: () => {},
    } as never);
    vi.spyOn(HTMLCanvasElement.prototype, 'toDataURL').mockReturnValue(`data:image/png;base64,${'A'.repeat(3 * 1024 * 1024)}`);
  };

  it.each([
    ['a Kitty delete', [kitty('a=d,d=A')]],
    ['a Kitty delete split over two chunks', ['\x1b_Ga=', 'd,d=A\x1b\\']],
    ['a delete split inside its introducer', ['text\x1b', '_Ga=d\x1b\\']],
    ['a Kitty image', [kitty('a=T,f=24,s=1,v=1', '/wD/')]],
    ['a Kitty placement', [kitty('a=p,i=1')]],
    ['a Sixel image', [sixel]],
    ['an iTerm2 image', ['\x1b]1337;File=inline=1;size=4:AAAA\x07']],
    ['a burst of images and deletes', Array(20).fill(sixel + kitty('a=d'))],
  ])('asks once for %s', (_, chunks) => {
    expect(after(() => chunks.forEach(output))).toBe(1);
  });

  it('asks once, at the end, for an image sent in many chunks', () => {
    settle();
    sent.length = 0;
    output(kitty('a=T,f=24,s=1,v=1,m=1', 'AA'));
    settle();
    output(kitty('m=1', 'AA'));
    settle();
    expect(refreshes()).toBe(0);
    output(kitty('m=0', 'AA'));
    settle();
    expect(refreshes()).toBe(1);
  });

  it('asks when a Sixel image ends, not while it arrives', () => {
    settle();
    sent.length = 0;
    output('\x1bPq#1;2;100;0;100#1');
    output('!40~');
    settle();
    expect(refreshes()).toBe(0);
    output('!40~\x1b\\');
    settle();
    expect(refreshes()).toBe(1);
  });

  it.each(['a=q,i=1,s=1,v=1', 'a=f,i=1', 'a=a,i=1,s=3', 'a=c,i=1'])('does not ask for %s', (keys) => {
    expect(after(() => output(kitty(keys, 'AAAA')))).toBe(0);
  });

  it('does not ask again for a refresh or the frames that follow it', () => {
    mockCanvas();
    settle();
    sent.length = 0;
    refresh('SCREEN');
    frame();
    frame();
    frame();
    output('after');
    for (let i = 0; i < 8; i += 1) settle();
    expect(refreshes()).toBe(0);
    expect(lines()).toContain('after');
  });
});
