/**
 * What Terminal.tsx does with the session state the server reports: the grid
 * size, read-only access and the window title. xterm is stubbed so the grid
 * size and the written bytes can be read back.
 */

import { describe, it, expect, vi, afterEach, beforeEach } from 'vitest';
import { render, cleanup, act } from '@testing-library/react';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import type { TerminalConnectionCallbacks } from '@/lib/terminal-connection';

const callbacks: TerminalConnectionCallbacks[] = [];
type Sent = { message: { case?: string; value?: unknown } };
const sent: Sent[] = [];

vi.mock('@/lib/terminal-connection', () => ({
  TerminalConnection: class {
    constructor(private readonly url: string, cbs: TerminalConnectionCallbacks) {
      callbacks.push(cbs);
    }
    getUrl() { return this.url; }
    isOpen() { return true; }
    connect() {}
    send(msg: Sent) { sent.push(msg); }
    cancelRetry() {}
    stopHeartbeat() {}
    dispose() {}
  },
}));

const xterm = vi.hoisted(() => ({
  cols: 80,
  rows: 24,
  writes: [] as string[],
  data: null as null | ((d: string) => void),
  binary: null as null | ((d: string) => void),
  textarea: null as null | HTMLTextAreaElement,
}));

vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    options: Record<string, unknown> = {};
    element: HTMLElement | null = null;
    get cols() { return xterm.cols; }
    get rows() { return xterm.rows; }
    parser = {
      registerCsiHandler: () => true,
      registerOscHandler: () => true,
      registerDcsHandler: () => true,
      registerEscHandler: () => true,
    };
    unicode = { activeVersion: '' };
    buffer = {
      onBufferChange: () => ({ dispose() {} }),
      active: { type: 'normal', baseY: 0, viewportY: 0, cursorY: 0 },
      normal: { type: 'normal', baseY: 0, viewportY: 0, cursorY: 0 },
    };
    open(el: HTMLElement) {
      this.element = el;
      xterm.textarea = document.createElement('textarea');
      el.appendChild(xterm.textarea);
    }
    loadAddon() {}
    onData(fn: (d: string) => void) { xterm.data = fn; return { dispose() {} }; }
    onBinary(fn: (d: string) => void) { xterm.binary = fn; return { dispose() {} }; }
    onRender() { return { dispose() {} }; }
    onResize() { return { dispose() {} }; }
    onScroll() { return { dispose() {} }; }
    onWriteParsed() { return { dispose() {} }; }
    registerMarker() { return { line: 0, isDisposed: false, dispose() {} }; }
    write(d: string, done?: () => void) { xterm.writes.push(d); done?.(); }
    resize(cols: number, rows: number) { xterm.cols = cols; xterm.rows = rows; }
    reset() {}
    clear() {}
    focus() {}
    refresh() {}
    scrollToBottom() {}
    scrollLines() {}
    dispose() {}
  },
}));
vi.mock('@xterm/addon-fit', () => ({ FitAddon: class { fit() {} } }));
vi.mock('@xterm/addon-webgl', () => ({ WebglAddon: class {} }));
vi.mock('@xterm/addon-web-links', () => ({ WebLinksAddon: class {} }));
vi.mock('@xterm/addon-unicode11', () => ({ Unicode11Addon: class {} }));
vi.mock('@xterm/addon-image', () => ({ ImageAddon: class {} }));

const { default: Terminal } = await import('@/components/Terminal');

const cb = () => callbacks[0];
const cases = () => sent.map((m) => m.message.case);
const greet = (extra: Record<string, unknown> = {}) =>
  act(() => {
    cb().onConnected?.({ sessionId: 's', cols: 80, rows: 24, graphics: [], ...extra } as never);
  });

beforeEach(() => {
  callbacks.length = 0;
  sent.length = 0;
  xterm.writes.length = 0;
  xterm.cols = 80;
  xterm.rows = 24;
  vi.useFakeTimers();
});

afterEach(() => {
  cleanup();
  vi.advanceTimersByTime(150);
  vi.useRealTimers();
  vi.restoreAllMocks();
});

function mount(props: Partial<React.ComponentProps<typeof Terminal>> = {}) {
  const result = render(<Terminal wsUrl="ws://localhost:9999/ws" {...props} />);
  act(() => { vi.advanceTimersByTime(500); });
  return result;
}

describe('server sizes', () => {
  const resize = (cols: number, rows: number) =>
    act(() => { cb().onServerResize?.({ cols, rows } as never); });

  it('uses the limit the server holds clients to', () => {
    const rust = readFileSync(resolve(process.cwd(), '../src/streaming/server/mod.rs'), 'utf8');
    expect(rust).toContain('pub const MAX_COLS: u16 = 1000;');
    expect(rust).toContain('pub const MAX_ROWS: u16 = 500;');
  });

  it('takes a size at the client limit', () => {
    mount();
    greet();
    resize(1000, 500);
    expect([xterm.cols, xterm.rows]).toEqual([1000, 500]);
  });

  it.each([[1001, 24], [80, 501], [65535, 65535]])(
    'refuses a %ix%i resize with one warning',
    (cols, rows) => {
      const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
      mount();
      greet();
      sent.length = 0;
      resize(cols, rows);
      resize(cols, rows);
      expect([xterm.cols, xterm.rows]).toEqual([80, 24]);
      expect(warn).toHaveBeenCalledTimes(1);
      expect(cases()).toEqual([]);
    },
  );

  it('refuses the size of an oversized screen refresh', () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    mount();
    greet();
    act(() => { cb().onRefresh?.({ cols: 65535, rows: 65535 } as never); });
    expect([xterm.cols, xterm.rows]).toEqual([80, 24]);
    expect(warn).toHaveBeenCalledTimes(1);
  });
});
