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
  font: (() => 14) as () => number,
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
    markers: { dispose(): void }[] = [];
    modes = { applicationCursorKeysMode: false };
    buffer = {
      onBufferChange: () => ({ dispose() {} }),
      active: { type: 'normal', baseY: 0, viewportY: 0, cursorY: 0 },
      normal: { type: 'normal', baseY: 0, viewportY: 0, cursorY: 0 },
    };
    open(el: HTMLElement) {
      this.element = el;
      // The grid, 0.6 by 1.2 of the font size per cell.
      const screen = el.appendChild(document.createElement('div'));
      screen.className = 'xterm-screen';
      const font = () => (this.options.fontSize as number | undefined) ?? 14;
      Object.defineProperty(screen, 'offsetWidth', { get: () => this.cols * font() * 0.6 });
      Object.defineProperty(screen, 'offsetHeight', { get: () => this.rows * font() * 1.2 });
      xterm.font = font;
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

describe('session access', () => {
  const badge = () => document.querySelector('.terminal-readonly');
  const uploadButton = () => document.querySelector<HTMLButtonElement>('[data-testid="upload-button"]');
  const open = () => act(() => { cb().onStatus?.('connected'); });
  /** Every way the page can write to the session. */
  const writeEveryWay = (onScreen: (d: string) => void) =>
    act(() => {
      xterm.data?.('echo secret\r');
      xterm.binary?.('\x1b[M !!');
      onScreen('k');
      const paste = new Event('paste', { bubbles: true, cancelable: true });
      Object.defineProperty(paste, 'clipboardData', { value: { getData: () => 'pasted' } });
      xterm.textarea?.dispatchEvent(paste);
    });

  function mountWithKeyboard() {
    let onScreen: (d: string) => void = () => {};
    const refit: { run?: (opts?: { resizePane?: boolean }) => void } = {};
    const view = mount({
      onSendInput: (fn) => { onScreen = fn; },
      onRefit: (fn) => { refit.run = fn; },
    });
    return { view, onScreen: (d: string) => onScreen(d), refit };
  }

  it('shows a badge naming the session, sends nothing and disables Upload', () => {
    const { view, onScreen, refit } = mountWithKeyboard();
    open();
    greet({ sessionId: 'pane-3', cols: 100, rows: 30, readonly: true });
    xterm.writes.length = 0;
    writeEveryWay(onScreen);
    act(() => { refit.run?.({ resizePane: true }); vi.advanceTimersByTime(100); });
    view.rerender(<Terminal wsUrl="ws://localhost:9999/ws" fontSize={20} />);

    expect(badge()?.textContent).toBe('Read-only: pane-3');
    expect(cases()).toEqual(['refresh']);
    expect(xterm.writes).toEqual([]);
    expect([xterm.cols, xterm.rows]).toEqual([100, 30]);
    expect(uploadButton()?.disabled).toBe(true);
  });

  it('sends and shows no badge on a read-write session', () => {
    const { onScreen } = mountWithKeyboard();
    open();
    greet({ readonly: false });
    sent.length = 0;
    writeEveryWay(onScreen);
    expect(cases()).toEqual(['input', 'input', 'input', 'paste']);
    expect(badge()).toBeNull();
    expect(uploadButton()?.disabled).toBe(false);
  });

  it('neither sends nor draws what is typed before Connected, and says so', () => {
    const { onScreen } = mountWithKeyboard();
    open();
    writeEveryWay(onScreen);
    expect(cases()).toEqual([]);
    expect(xterm.writes).toEqual([]);
    expect(document.querySelector('.terminal-offline')?.textContent).toMatch(/input is ignored/);
    expect(uploadButton()).toBeNull();
    greet({ readonly: true });
    expect(cases()).toEqual(['refresh']);
  });

  it('forgets the access of the previous socket', () => {
    const { onScreen } = mountWithKeyboard();
    open();
    greet({ readonly: false });
    act(() => { cb().onStatus?.('disconnected'); });
    open();
    sent.length = 0;
    writeEveryWay(onScreen);
    expect(cases()).toEqual([]);
  });

  it('turns read-only when the server refuses a write after a dropped Connected', () => {
    const { onScreen } = mountWithKeyboard();
    open();
    act(() => { cb().onDecodeError?.('too large'); });
    act(() => { cb().onServerError?.('connection is read-only', 'read_only'); });
    sent.length = 0;
    writeEveryWay(onScreen);
    expect(cases()).toEqual([]);
    expect(badge()?.textContent).toBe('Read-only');
  });

  it('renames the badge when the server moves the viewer to another pane', () => {
    const onSessionChange = vi.fn();
    mount({ onSessionChange });
    open();
    greet({ sessionId: 'pane-3', readonly: true });
    act(() => { cb().onPaneProcessState?.({ paneId: '%7', state: 'running' } as never); });
    expect(badge()?.textContent).toBe('Read-only: pane-7');
    expect(onSessionChange).toHaveBeenLastCalledWith('pane-7');
  });
});

describe('window title', () => {
  const PAGE = 'Par Terminal Streamer';
  const title = (text: string) => act(() => { cb().onTitle?.({ title: text } as never); });

  beforeEach(() => { document.title = PAGE; });

  it('falls back to the page title when the session clears its own', () => {
    mount();
    greet();
    title('vim');
    expect(document.title).toBe('vim - Terminal Streaming');
    title('');
    expect(document.title).toBe(PAGE);
  });

  it('drops the previous session title on a new Connected', () => {
    mount();
    greet();
    title('old');
    greet();
    expect(document.title).toBe(PAGE);
  });
});

describe('output a hidden tab cannot draw', () => {
  const MIB = 'x'.repeat(1024 * 1024);
  let hidden = true;
  let frames: FrameRequestCallback[] = [];
  const show = () =>
    act(() => {
      hidden = false;
      document.dispatchEvent(new Event('visibilitychange'));
    });
  const flood = (n: number) =>
    act(() => { for (let i = 0; i < n; i += 1) cb().onOutput?.(MIB); });
  const output = (data: string) => act(() => { cb().onOutput?.(data); });
  const refresh = (content: string) =>
    act(() => {
      cb().onRefresh?.({ cols: 80, rows: 24, screenContent: new TextEncoder().encode(content) } as never);
    });
  /** Run the animation frames held back while the tab was hidden. */
  const drawn = () => {
    act(() => { for (const frame of frames.splice(0)) frame(0); });
    return xterm.writes.join('');
  };

  function start() {
    mount();
    greet();
    vi.stubGlobal('requestAnimationFrame', (fn: FrameRequestCallback) => frames.push(fn));
    sent.length = 0;
    xterm.writes.length = 0;
  }

  beforeEach(() => {
    hidden = true;
    frames = [];
    vi.spyOn(document, 'hidden', 'get').mockImplementation(() => hidden);
  });
  afterEach(() => { vi.unstubAllGlobals(); });

  it('is dropped past a limit, and one refresh is asked for when the tab shows', () => {
    start();
    flood(100);
    expect(cases()).toEqual([]);
    show();
    show();
    expect(cases()).toEqual(['refresh']);
    output('still stale');
    expect(drawn()).toBe('');

    refresh('SCREEN');
    output('after');
    expect(drawn()).toMatch(/SCREEN.*after$/s);
  });

  it('forgets the modes a dropped or discarded reset turned off', () => {
    start();
    act(() => { cb().onModeChanged?.('mouse_normal', true); });
    flood(100);
    output('\x1bc');
    refresh('SCREEN');
    expect(drawn()).not.toContain('?1000h');
  });

  it('asks at once on a visible tab', () => {
    hidden = false;
    start();
    flood(20);
    expect(cases()).toEqual(['refresh']);
  });

  it('keeps only the newest refresh', () => {
    start();
    refresh('FIRST');
    refresh('SECOND');
    expect(drawn()).not.toContain('FIRST');
    expect(xterm.writes.join('')).toContain('SECOND');
  });

  it('does not count the snapshot against the limit', () => {
    start();
    refresh('y'.repeat(1024 * 1024));
    for (let i = 0; i < 3; i += 1) flood(1);
    show();
    expect(cases()).toEqual([]);
    expect(drawn().length).toBeGreaterThan(4 * 1024 * 1024);
  });

  it('draws again after an oversized snapshot is refused', () => {
    vi.spyOn(console, 'error').mockImplementation(() => {});
    start();
    flood(100);
    refresh('a'.repeat(40 * 1024 * 1024 + 1));
    xterm.writes.length = 0;
    output('later');
    expect(drawn()).toBe('later');
  });

  it('still asks after another message is dropped while hidden', () => {
    start();
    flood(100);
    vi.spyOn(console, 'warn').mockImplementation(() => {});
    act(() => { cb().onDecodeError?.('bad frame'); });
    show();
    expect(cases()).toEqual(['refresh']);
  });

  it('starts over on a new connection', () => {
    start();
    flood(100);
    greet();
    xterm.writes.length = 0;
    output('new session');
    expect(drawn()).toBe('new session');
    sent.length = 0;
    show();
    expect(cases()).toEqual([]);
  });
});

describe('a color reply of xterm.js', () => {
  it('is not sent to the session', () => {
    mount();
    greet({ readonly: false });
    sent.length = 0;
    act(() => { xterm.data?.('\x1b]4;2;rgb:0000/c2c2/0000\x1b\\'); });
    expect(cases()).toEqual([]);
  });
});

describe('a grid larger than a desktop window', () => {
  const view = () => {
    mount({ fontSize: 14 });
    const shell = document.querySelector('.terminal-shell') as HTMLElement;
    Object.defineProperty(shell, 'clientWidth', { configurable: true, value: 800 });
    Object.defineProperty(shell, 'clientHeight', { configurable: true, value: 400 });
  };
  const join = (readonly: boolean) => {
    greet({ cols: 200, rows: 24, readonly });
    act(() => { vi.advanceTimersByTime(100); });
  };
  const fitted = (800 - 14) / (200 * 0.6);

  it('is shrunk to fit for a read-only viewer', () => {
    view();
    join(true);
    expect(xterm.font()).toBeCloseTo(fitted);
  });

  it('is shrunk once a write is refused as read-only', () => {
    view();
    join(false);
    xterm.cols = 200; // another client's resize
    act(() => { cb().onServerError?.('read only', 'read_only'); vi.advanceTimersByTime(100); });
    expect(xterm.font()).toBeCloseTo(fitted);
  });

  it('keeps the font of a viewer that can resize it', () => {
    view();
    join(false);
    expect(xterm.font()).toBe(14);
  });

  it('gives the configured font back to a later read-write connection', () => {
    view();
    join(true);
    act(() => { cb().onStatus?.('connecting'); });
    join(false);
    expect(xterm.font()).toBe(14);
  });
});
