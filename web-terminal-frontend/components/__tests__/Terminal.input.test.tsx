/**
 * Terminal.tsx input path tests. The real xterm builds no DOM under happy-dom,
 * so a stub stands in: it records what the component writes and, like xterm,
 * handles `paste` on its own textarea and stops the event there.
 */

import { describe, it, expect, vi, afterEach, beforeEach } from 'vitest';
import { render, cleanup, act } from '@testing-library/react';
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
    connect() { xterm.connects += 1; }
    send(msg: Sent) { sent.push(msg); }
    ping() {}
    unackedBytes() { return 0; }
    cancelRetry() {}
    stopHeartbeat() {}
    dispose() {}
  },
}));

const xterm = vi.hoisted(() => ({
  writes: [] as string[],
  data: null as null | ((d: string) => void),
  textarea: null as null | HTMLTextAreaElement,
  binary: null as null | ((d: string) => void),
  esc: null as null | (() => boolean),
  osc: new Map<number, (data: string) => boolean>(),
  connects: 0,
  focused: 0,
  applicationCursor: false,
  active: null as null | { baseY: number; viewportY: number },
  options: {} as Record<string, unknown>,
}));

vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    cols = 80;
    rows = 24;
    options: Record<string, unknown> = {};
    element: HTMLElement | null = null;
    constructor() {
      xterm.options = this.options;
      queueMicrotask(() => { xterm.active = this.buffer.active; });
    }
    parser = {
      registerCsiHandler: () => true,
      registerOscHandler: (id: number, fn: (data: string) => boolean) => { xterm.osc.set(id, fn); },
      registerDcsHandler: () => true,
      registerEscHandler: (_id: unknown, fn: () => boolean) => { xterm.esc = fn; },
    };
    unicode = { activeVersion: '' };
    markers: { dispose(): void }[] = [];
    get modes() { return { applicationCursorKeysMode: xterm.applicationCursor }; }
    buffer = {
      onBufferChange: () => ({ dispose() {} }),
      active: { type: 'normal', baseY: 0, viewportY: 0, cursorY: 0 },
      normal: { type: 'normal', baseY: 0, viewportY: 0, cursorY: 0 },
    };
    open(el: HTMLElement) {
      this.element = el;
      const textarea = document.createElement('textarea');
      textarea.addEventListener('paste', (e) => {
        e.stopPropagation();
        const text = (e as ClipboardEvent).clipboardData?.getData('text') ?? '';
        xterm.data?.(`\x1b[200~${text}\x1b[201~`);
      });
      el.appendChild(textarea);
      xterm.textarea = textarea;
    }
    loadAddon() {}
    onData(fn: (d: string) => void) { xterm.data = fn; return { dispose() {} }; }
    onBinary(fn: (d: string) => void) { xterm.binary = fn; return { dispose() {} }; }
    onRender() { return { dispose() {} }; }
    onResize() { return { dispose() {} }; }
    onScroll() { return { dispose() {} }; }
    onWriteParsed() { return { dispose() {} }; }
    registerMarker() { return { line: 0, isDisposed: false, dispose() {} }; }
    write(d: string | Uint8Array, done?: () => void) {
      const text = typeof d === 'string' ? d : new TextDecoder().decode(d);
      for (const part of text.split(/(\x1b\]7717;\d\x07|\x1b\[\?1004h|\x1bc)/)) {
        if (part.startsWith('\x1b]7717;')) xterm.osc.get(7717)?.(part.slice(7, -1));
        if (part === '\x1b[?1004h') xterm.data?.('\x1b[O');
        if (part === '\x1bc') xterm.esc?.();
      }
      xterm.writes.push(text.replace(/\x18|\x1b\]7717;\d\x07/g, ''));
      done?.();
    }
    reset() {}
    clear() {}
    focus() { xterm.focused += 1; }
    resize() {}
    scrollLines() {}
    scrollToBottom() {}
    select() {}
    selectLines() {}
    clearSelection() {}
    refresh() {}
    dispose() {}
  },
}));
vi.mock('@xterm/addon-fit', () => ({ FitAddon: class { fit() {} } }));
vi.mock('@xterm/addon-webgl', () => ({ WebglAddon: class {} }));
vi.mock('@xterm/addon-web-links', () => ({ WebLinksAddon: class {} }));
vi.mock('@xterm/addon-unicode11', () => ({ Unicode11Addon: class {} }));
vi.mock('@xterm/addon-image', () => ({ ImageAddon: class {} }));

const { default: Terminal } = await import('@/components/Terminal');

const decoder = new TextDecoder();
const inputs = () =>
  sent
    .filter((m) => m.message.case === 'input')
    .map((m) => decoder.decode((m.message.value as { data: Uint8Array }).data));

beforeEach(() => {
  callbacks.length = 0;
  sent.length = 0;
  xterm.writes.length = 0;
  vi.useFakeTimers();
  render(<Terminal wsUrl="ws://localhost:9999/term" />);
  act(() => { vi.advanceTimersByTime(500); });
  greet();
});

/** The open socket's Connected frame: nothing is written before it. */
function greet() {
  const cbs = callbacks.at(-1) as TerminalConnectionCallbacks;
  act(() => {
    cbs.onStatus?.('connected');
    cbs.onConnected?.({ sessionId: 's', cols: 80, rows: 24, graphics: [], readonly: false } as never);
    vi.advanceTimersByTime(20);
  });
  sent.length = 0;
  xterm.writes.length = 0;
}

afterEach(() => {
  cleanup();
  vi.advanceTimersByTime(150);
  vi.useRealTimers();
});

describe('typed input', () => {
  // RC-026/RC-027: only the server knows whether the tty echoes, so nothing
  // typed is drawn until the server's output says so.
  it('is sent and never drawn by the page', () => {
    act(() => { for (const c of 'hunter2') xterm.data?.(c); });
    expect(inputs().join('')).toBe('hunter2');
    expect(xterm.writes).toEqual([]);
  });

  it('server output is written unfiltered after typing', () => {
    act(() => { xterm.data?.('j'); });
    act(() => { callbacks[0].onOutput?.('jumps'); vi.advanceTimersByTime(20); });
    expect(xterm.writes.join('')).toBe('jumps');
  });
});

/** Paste `text` where the browser does: on xterm's focused textarea. */
function paste(text: string) {
  const event = new Event('paste', { bubbles: true, cancelable: true });
  Object.defineProperty(event, 'clipboardData', { value: { getData: () => text } });
  act(() => { xterm.textarea?.dispatchEvent(event); });
  return event;
}
const pastes = () =>
  sent.filter((m) => m.message.case === 'paste').map((m) => (m.message.value as { content: string }).content);

// RC-029: the server frames and sanitizes a paste; xterm's own path does not.
describe('paste', () => {
  it('reaches the server as one PasteInput and never as Input', () => {
    act(() => { callbacks[0].onModeChanged?.('bracketed_paste', true); });
    const event = paste('ls \x1b[201~echo INJECTED\n');
    expect(event.defaultPrevented).toBe(true);
    expect(inputs()).toEqual([]);
    expect(pastes()).toEqual(['ls \x1b[201~echo INJECTED\r']);
  });

  it('uses PasteInput before any mode message has arrived', () => {
    paste('a\r\nb\nc');
    expect(inputs()).toEqual([]);
    expect(pastes()).toEqual(['a\rb\rc']);
  });
});

describe('a paste over the server cap', () => {
  const CAP = 256 * 1024;
  const written = () => {
    act(() => { vi.advanceTimersByTime(20); });
    return xterm.writes.join('');
  };

  it('is measured in bytes, and gives a notice instead of a message', () => {
    const event = paste('é'.repeat(CAP / 2 + 1));
    expect(event.defaultPrevented).toBe(true);
    expect(pastes()).toEqual([]);
    expect(inputs()).toEqual([]);
    expect(written()).toContain(`Paste not sent: ${CAP + 2} bytes, the limit is ${CAP}`);
  });

  it('is sent at exactly the cap', () => {
    paste('x'.repeat(CAP));
    expect(pastes()[0]).toHaveLength(CAP);
    expect(written()).toBe('');
  });

  it('says nothing to a read-only viewer', () => {
    act(() => { callbacks[0].onServerError?.('read only', 'read_only'); vi.advanceTimersByTime(20); });
    xterm.writes.length = 0;
    paste('x'.repeat(CAP + 1));
    expect(pastes()).toEqual([]);
    expect(written()).toBe('');
  });
});

describe('a dropped or pasted file', () => {
  const file = new File(['hello'], 'notes.txt');
  function drag(target: Element, type: string, types: string[] = ['Files']) {
    const event = new Event(type, { bubbles: true, cancelable: true });
    Object.defineProperty(event, 'dataTransfer', { value: { types, files: types.includes('Files') ? [file] : [] } });
    act(() => { target.dispatchEvent(event); });
    return event;
  }
  const begins = () => sent.filter((m) => m.message.case === 'uploadBegin');
  const shell = () => document.querySelector('.terminal-shell') as Element;
  const readOnly = () => act(() => { callbacks[0].onServerError?.('read only', 'read_only'); });

  it('uploads a file dropped on the terminal', () => {
    expect(drag(shell(), 'dragover').defaultPrevented).toBe(true);
    expect(drag(shell(), 'drop').defaultPrevented).toBe(true);
    expect(begins()).toHaveLength(1);
    expect((begins()[0].message.value as { filename: string }).filename).toBe('notes.txt');
  });

  it('uploads a pasted file', () => {
    const event = new Event('paste', { bubbles: true, cancelable: true });
    Object.defineProperty(event, 'clipboardData', { value: { getData: () => '', files: [file] } });
    act(() => { xterm.textarea?.dispatchEvent(event); });
    expect(event.defaultPrevented).toBe(true);
    expect(begins()).toHaveLength(1);
  });

  it('keeps the page on a drop outside the terminal, and sends nothing', () => {
    expect(drag(document.body, 'dragover').defaultPrevented).toBe(true);
    expect(drag(document.body, 'drop').defaultPrevented).toBe(true);
    expect(sent).toEqual([]);
  });

  it('leaves a text drag to the browser', () => {
    expect(drag(shell(), 'dragover', ['text/plain']).defaultPrevented).toBe(false);
    expect(drag(shell(), 'drop', ['text/plain']).defaultPrevented).toBe(false);
  });

  it('sends nothing for a read-only viewer', () => {
    readOnly();
    expect(drag(shell(), 'drop').defaultPrevented).toBe(true);
    expect(sent).toEqual([]);
  });
});

// RC-028: xterm.js sees the program's mode sequences and encodes mouse and
// focus reports itself; a second encoder in the page doubles every event.
describe('mouse and focus reporting', () => {
  it('the page adds no mouse or focus frames of its own', () => {
    act(() => {
      callbacks[0].onModeChanged?.('mouse_any_event', true);
      callbacks[0].onModeChanged?.('focus_tracking', true);
    });
    const target = xterm.textarea as HTMLTextAreaElement;
    act(() => {
      for (const type of ['mousedown', 'mousemove', 'mouseup', 'wheel']) {
        target.dispatchEvent(new MouseEvent(type, { bubbles: true }));
      }
      window.dispatchEvent(new Event('blur'));
      window.dispatchEvent(new Event('focus'));
    });
    expect(sent.filter((m) => m.message.case === 'mouse' || m.message.case === 'focus')).toEqual([]);
  });

  it("sends xterm's binary (non-SGR) mouse reports byte for byte", () => {
    act(() => { xterm.binary?.('\x1b[M \xc8!'); });
    const last = sent.at(-1)?.message.value as { data: Uint8Array };
    expect([...last.data]).toEqual([27, 91, 77, 32, 200, 33]);
  });

  const refresh = () => {
    xterm.writes.length = 0;
    act(() => {
      callbacks[0].onRefresh?.({ cols: 80, rows: 24, screenContent: new TextEncoder().encode('SCREEN') } as never);
      vi.advanceTimersByTime(20);
    });
    return xterm.writes.join('');
  };

  it('restores the modes a refresh reset, after the screen content', () => {
    act(() => {
      for (const mode of ['mouse_normal', 'mouse_sgr', 'focus_tracking', 'bracketed_paste', 'application_cursor']) {
        callbacks[0].onModeChanged?.(mode, true);
      }
    });
    expect(refresh()).toBe('\x1b[?47l\x1bcSCREEN\x1b[?1000h\x1b[?1006h\x1b[?1004h\x1b[?2004h\x1b[?1h');

    act(() => { callbacks[0].onModeChanged?.('mouse_normal', false); });
    expect(refresh()).not.toContain('?1000h');
  });

  it('forgets the modes on a terminal reset from the program', () => {
    act(() => { callbacks[0].onModeChanged?.('mouse_normal', true); });
    act(() => { xterm.esc?.(); });
    expect(refresh()).toBe('\x1b[?47l\x1bcSCREEN');
  });
});

// RC-032: a connect must not pull the focus, and with it the keystrokes, out
// of a field the user is typing in; a URL change dials once.
describe('URL change', () => {
  it('opens exactly one connection', () => {
    cleanup();
    vi.advanceTimersByTime(150);
    const view = render(<Terminal wsUrl="ws://a/ws" />);
    act(() => { vi.advanceTimersByTime(500); });
    xterm.connects = 0;
    view.rerender(<Terminal wsUrl="ws://b/ws" />);
    act(() => { vi.advanceTimersByTime(1000); });
    expect(xterm.connects).toBe(1);
  });

  it('leaves the focus in a field outside the terminal', () => {
    const field = document.body.appendChild(document.createElement('input'));
    field.focus();
    xterm.focused = 0;
    act(() => { callbacks[0].onConnected?.({ sessionId: 's', cols: 80, rows: 24, graphics: [] } as never); });
    act(() => { callbacks[0].onRefresh?.({ cols: 80, rows: 24 } as never); });
    expect(xterm.focused).toBe(0);
    field.remove();
  });
});

// RC-033: the phone fit-to-width font must not survive leaving phone width.
describe('leaving phone width', () => {
  it('restores the configured font size', () => {
    cleanup();
    vi.advanceTimersByTime(150);
    const width = window.innerWidth;
    render(<Terminal wsUrl="ws://a/ws" fontSize={14} />);
    act(() => { vi.advanceTimersByTime(500); });
    for (const event of ['resize', 'orientationchange']) {
      xterm.options.fontSize = 2; // what the phone fit left behind
      Object.defineProperty(window, 'innerWidth', { configurable: true, value: 1200 });
      act(() => { window.dispatchEvent(new Event(event)); vi.advanceTimersByTime(300); });
      expect(xterm.options.fontSize).toBe(14);
    }
    Object.defineProperty(window, 'innerWidth', { configurable: true, value: width });
  });
});

// RC-125: input typed while down is dropped, and the page must say so.
describe('connection state', () => {
  it('says input is ignored until the connection is up, and again when it drops', () => {
    const notice = () => document.querySelector('.terminal-offline');
    expect(notice()).toBeNull();
    act(() => { callbacks[0].onStatus?.('disconnected'); });
    expect(notice()?.textContent).toContain('input is ignored');
    act(() => { callbacks[0].onStatus?.('connected'); });
    expect(notice()).not.toBeNull(); // until Connected says what is allowed
    greet();
    expect(notice()).toBeNull();
  });
});

describe('mode restore', () => {
  // xterm reports focus as soon as 1004 is set; a restore is not a focus change.
  it('sends no focus report, while a live one is still sent', () => {
    act(() => { callbacks[0].onModeChanged?.('focus_tracking', true); });
    act(() => {
      callbacks[0].onRefresh?.({ cols: 80, rows: 24 } as never);
      vi.advanceTimersByTime(20);
    });
    expect(inputs()).toEqual([]);
    act(() => { xterm.data?.('\x1b[I'); });
    expect(inputs()).toEqual(['\x1b[I']);
  });
});

// RC-126: the server broadcasts every client's selection.
describe('selection from the server', () => {
  it('never writes the system clipboard', () => {
    const writeText = vi.fn(() => Promise.resolve());
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText } });
    act(() => {
      callbacks[0].onSelectionChanged?.({ cleared: false, mode: 'chars', startCol: 0, startRow: 0, endCol: 4, endRow: 0, text: 'ATTACKER-TEXT' } as never);
    });
    expect(writeText).not.toHaveBeenCalled();
  });
});

describe('recovery and tracking modes', () => {
  // xterm.js holds one tracking mode: enabling one replaces it, disabling any
  // of them turns tracking off.
  it('does not restore a tracking mode that another mode reset turned off', () => {
    act(() => {
      callbacks[0].onModeChanged?.('mouse_normal', true);
      callbacks[0].onModeChanged?.('mouse_button_event', true);
      callbacks[0].onModeChanged?.('mouse_button_event', false);
    });
    xterm.writes.length = 0;
    act(() => {
      callbacks[0].onRefresh?.({ cols: 80, rows: 24 } as never);
      vi.advanceTimersByTime(20);
    });
    expect(xterm.writes.join('')).toBe('\x1b[?47l\x1bc');
  });

  it('still asks for the screen when the Connected frame is dropped', () => {
    act(() => { callbacks[0].onStatus?.('disconnected'); callbacks[0].onStatus?.('connected'); });
    sent.length = 0;
    act(() => {
      callbacks[0].onDecodeError?.('too large');
      callbacks[0].onDecodeError?.('too large');
    });
    expect(sent.map((m) => m.message.case)).toEqual(['resize', 'refresh']);
  });
});

describe('dropped Connected frame', () => {
  it('keeps the warning on screen after the recovery refresh', () => {
    act(() => {
      callbacks[0].onStatus?.('disconnected');
      callbacks[0].onStatus?.('connected');
      callbacks[0].onDecodeError?.('too large');
    });
    xterm.writes.length = 0;
    act(() => {
      callbacks[0].onRefresh?.({ cols: 80, rows: 24, screenContent: new TextEncoder().encode('SCREEN') } as never);
      vi.advanceTimersByTime(20);
    });
    expect(xterm.writes.join('')).toContain('message was dropped (too large)');
  });
});

describe('image frames across a refresh', () => {
  it('draws the frame of an image the refresh wiped', () => {
    const writes = () => { act(() => { vi.advanceTimersByTime(20); }); return xterm.writes.join(''); };
    vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue({
      createImageData: () => ({ data: new Uint8ClampedArray(4) }),
      putImageData() {},
    } as never);
    vi.spyOn(HTMLCanvasElement.prototype, 'toDataURL').mockReturnValue('data:image/png;base64,iVBORw0K');
    act(() => { callbacks[0].onOutput?.('\x1bPq~\x1b\\'); });
    act(() => { callbacks[0].onRefresh?.({ cols: 80, rows: 24 } as never); });
    writes();
    xterm.writes.length = 0;
    act(() => {
      callbacks[0].onInlineImage?.({ imageId: 1n, format: 'rgba', width: 1, height: 1, col: 0, row: 0, data: new Uint8Array(4) } as never);
    });
    expect(writes()).toContain('1337;File=');
    vi.restoreAllMocks();
  });
});

// The server's refresh content can restore modes itself (RC-030).
describe('refresh content that restores modes', () => {
  const refresh = (content: string) => {
    xterm.writes.length = 0;
    act(() => {
      callbacks[0].onRefresh?.({ cols: 80, rows: 24, screenContent: new TextEncoder().encode(content) } as never);
      vi.advanceTimersByTime(20);
    });
    return xterm.writes.join('');
  };

  it('sends no focus report while the content enables 1004', () => {
    refresh('SCREEN\x1b[?1004h\x1b[?1000h');
    expect(inputs()).toEqual([]);
    act(() => { xterm.data?.('\x1b[I'); });
    expect(inputs()).toEqual(['\x1b[I']);
  });

  it('keeps the tracked modes through a reset inside the content', () => {
    act(() => { callbacks[0].onModeChanged?.('mouse_normal', true); });
    expect(refresh('\x1bcSCREEN')).toBe('\x1b[?47l\x1bc\x1bcSCREEN\x1b[?1000h');
    expect(refresh('SCREEN')).toBe('\x1b[?47l\x1bcSCREEN\x1b[?1000h');
  });

  // The mode's "off" message can arrive after a refresh that re-applied it.
  it('turns a re-applied mode off again when the server then says it is off', () => {
    act(() => { callbacks[0].onModeChanged?.('mouse_normal', true); });
    refresh('SCREEN');
    xterm.writes.length = 0;
    act(() => {
      callbacks[0].onModeChanged?.('mouse_normal', false);
      vi.advanceTimersByTime(20);
    });
    expect(xterm.writes.join('')).toBe('\x1b[?1000l');
  });

  // A server whose content starts with OSC 104 restores the input modes itself.
  const RESTORED = '\x1b]104\x07SCREEN';

  it('leaves a tracked mode off when content with the OSC 104 prefix does not set it', () => {
    act(() => {
      callbacks[0].onModeChanged?.('mouse_any_event', true);
      callbacks[0].onModeChanged?.('bracketed_paste', true);
    });
    expect(refresh(RESTORED)).toBe(`\x1b[?47l\x1bc${RESTORED}`);
  });

  it('writes nothing for a mode_changed that arrives after such a refresh', () => {
    act(() => { callbacks[0].onModeChanged?.('mouse_any_event', true); });
    refresh(RESTORED);
    xterm.writes.length = 0;
    act(() => {
      callbacks[0].onModeChanged?.('mouse_any_event', true);
      vi.advanceTimersByTime(20);
    });
    expect(xterm.writes.join('')).toBe('');
  });

  it('keeps the modes such content sets, written once', () => {
    act(() => { callbacks[0].onModeChanged?.('mouse_any_event', true); });
    expect(refresh(`${RESTORED}\x1b[?1003h`)).toBe(`\x1b[?47l\x1bc${RESTORED}\x1b[?1003h`);
  });

  it('accepts content of exactly 40 MiB and no more', () => {
    const limit = 40 * 1024 * 1024;
    expect(refresh('a'.repeat(limit))).toHaveLength(limit + '\x1b[?47l\x1bc'.length);
    expect(refresh('a'.repeat(limit + 1))).toContain('snapshot too large');
  });
});

// The on-screen keyboard bypasses xterm.js, which encodes the cursor keys of a
// real keyboard by the terminal's mode.
describe('on-screen cursor keys', () => {
  function mountKeyboard() {
    cleanup();
    vi.advanceTimersByTime(150);
    let press: (data: string) => void = () => {};
    render(<Terminal wsUrl="ws://localhost:9999/term" onSendInput={(fn) => { press = fn; }} />);
    act(() => { vi.advanceTimersByTime(500); });
    greet();
    return (data: string) => { sent.length = 0; act(() => press(data)); return inputs().join(''); };
  }
  afterEach(() => { xterm.applicationCursor = false; });

  it.each(['A', 'B', 'C', 'D', 'H', 'F'])('sends ESC O %s in application cursor mode', (key) => {
    const press = mountKeyboard();
    expect(press(`\x1b[${key}`)).toBe(`\x1b[${key}`);
    xterm.applicationCursor = true;
    expect(press(`\x1b[${key}`)).toBe(`\x1bO${key}`);
  });

  it('leaves modified and other keys alone', () => {
    const press = mountKeyboard();
    xterm.applicationCursor = true;
    for (const data of ['\x1b[1;5A', '\x1b[5~', 'a', 'x\x1b[A']) expect(press(data)).toBe(data);
  });
});

// A program that asked for drop reports gets the cell the file was dropped on.
describe('the cell of a dropped file', () => {
  const commit = () =>
    sent.find((m) => m.message.case === 'uploadCommit')?.message.value as
      | { dropCol?: number; dropRow?: number }
      | undefined;
  const connectTo = (dropCellSupported?: boolean) =>
    act(() => {
      callbacks[0].onConnected?.({ sessionId: 's', cols: 80, rows: 24, graphics: [], dropCellSupported } as never);
      vi.advanceTimersByTime(20);
      sent.length = 0;
    });
  /** The grid drawn 800x480 pixels at (100, 50): cells are 10x20. */
  const grid = () => {
    const screen = document.createElement('div');
    screen.className = 'xterm-screen';
    screen.getBoundingClientRect = () => ({ left: 100, top: 50, width: 800, height: 480 }) as DOMRect;
    xterm.textarea?.parentElement?.appendChild(screen);
  };
  const file = () => new File(['x'], 'a.txt');
  const drop = (clientX: number, clientY: number) => {
    const event = new Event('drop', { bubbles: true, cancelable: true });
    Object.defineProperties(event, {
      dataTransfer: { value: { types: ['Files'], files: [file()] } },
      clientX: { value: clientX },
      clientY: { value: clientY },
    });
    act(() => { xterm.textarea?.dispatchEvent(event); });
  };
  const finish = async () => {
    await act(async () => {
      callbacks[0].onUploadStarted?.({ uploadId: 1n } as never);
      await vi.advanceTimersByTimeAsync(100);
    });
    return commit();
  };

  beforeEach(() => { connectTo(true); grid(); });

  it.each([
    ['inside the grid', 125, 95, 3, 3],
    ['left of and above it', 0, 0, 1, 1],
    ['right of and below it', 5000, 5000, 80, 24],
  ])('is sent for a drop %s', async (_where, x, y, col, row) => {
    drop(x, y);
    expect(await finish()).toMatchObject({ dropCol: col, dropRow: row });
  });

  it('stays with its upload when a second drop is refused', async () => {
    drop(125, 95);
    drop(500, 300);
    expect(await finish()).toMatchObject({ dropCol: 3, dropRow: 3 });
  });

  const expectNoCell = (message: ReturnType<typeof commit>) => {
    expect(message).toBeDefined();
    expect(message?.dropCol).toBeUndefined();
    expect(message?.dropRow).toBeUndefined();
  };

  it('is not sent to a server that does not say it takes one', async () => {
    connectTo(undefined);
    drop(125, 95);
    expectNoCell(await finish());
  });

  it('is not sent while the view is scrolled into history', async () => {
    Object.assign(xterm.active as object, { baseY: 10, viewportY: 4 });
    drop(125, 95);
    expectNoCell(await finish());
  });

  it('is not sent for a pasted file', async () => {
    const event = new Event('paste', { bubbles: true, cancelable: true });
    Object.defineProperty(event, 'clipboardData', { value: { getData: () => '', files: [file()] } });
    act(() => { xterm.textarea?.dispatchEvent(event); });
    expectNoCell(await finish());
  });
});

// Every server that sends the keyboard state writes CSI > 4 ; in each refresh,
// which screen text cannot contain.
describe('refresh content with the keyboard state marker', () => {
  const MARKED = 'SCREEN\x1b[>4;0m';
  const refresh = (content: string) => {
    xterm.writes.length = 0;
    act(() => {
      callbacks[0].onRefresh?.({ cols: 80, rows: 24, screenContent: new TextEncoder().encode(content) } as never);
      vi.advanceTimersByTime(20);
    });
    return xterm.writes.join('');
  };

  it('leaves a tracked mode off when the content does not set it', () => {
    act(() => {
      callbacks[0].onModeChanged?.('mouse_any_event', true);
      callbacks[0].onModeChanged?.('bracketed_paste', true);
    });
    expect(refresh(MARKED)).toBe(`\x1b[?47l\x1bc${MARKED}`);
  });

  it('keeps the modes the content sets, written once', () => {
    act(() => { callbacks[0].onModeChanged?.('mouse_any_event', true); });
    expect(refresh(`${MARKED}\x1b[?1003h`)).toBe(`\x1b[?47l\x1bc${MARKED}\x1b[?1003h`);
  });
});
