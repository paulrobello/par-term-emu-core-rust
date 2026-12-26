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

vi.mock('@/lib/terminal-connection', () => ({
  TerminalConnection: class {
    constructor(private readonly url: string, cbs: TerminalConnectionCallbacks) {
      callbacks.push(cbs);
    }
    getUrl() { return this.url; }
    isOpen() { return true; }
    connect() {}
    send() {}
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
    refresh(`a\x9b${HUGE}b`);
    run();

    expect(seen).toEqual([80 * 24, 80 * 24, 80 * 24]);
  });
});
