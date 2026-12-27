/**
 * The bundled terminal does not negotiate cell borders. Mouse reporting is
 * xterm.js's own; see Terminal.input.test.tsx.
 */

import { describe, it, expect, vi, afterEach, beforeEach } from 'vitest';
import { render, cleanup, act } from '@testing-library/react';
import { create } from '@bufbuild/protobuf';
import { ConnectedSchema } from '@/lib/proto/terminal_pb';
import type { TerminalConnectionCallbacks } from '@/lib/terminal-connection';

// Capture every TerminalConnectionCallbacks object the component constructs,
// and every ClientMessage it sends, oldest first.
const constructedCallbacks: TerminalConnectionCallbacks[] = [];
type SentMessage = { message: { case?: string; value?: unknown } };
const sentMessages: SentMessage[] = [];

vi.mock('@/lib/terminal-connection', () => {
  class MockTerminalConnection {
    constructor(
      private readonly url: string,
      private readonly callbacks: TerminalConnectionCallbacks,
    ) {
      constructedCallbacks.push(callbacks);
    }
    getUrl(): string {
      return this.url;
    }
    isOpen(): boolean {
      return true;
    }
    connect(): void {}
    send(msg: SentMessage): void {
      sentMessages.push(msg);
    }
    cancelRetry(): void {}
    stopHeartbeat(): void {}
    dispose(): void {}
  }
  return { TerminalConnection: MockTerminalConnection };
});

// The xterm stub: just enough surface for Terminal.tsx's mount effect and
// its mouse handlers. open() records the host div it was given so the test
// can pin the coordinate geometry.
vi.mock('@xterm/xterm', () => {
  const state = { hosts: [] as HTMLElement[] };
  class MockTerminal {
    cols = 80;
    rows = 24;
    options: Record<string, unknown> = {};
    element: HTMLElement | null = null;
    parser = { registerCsiHandler: () => true, registerEscHandler: () => true, registerOscHandler: () => true, registerDcsHandler: () => true };
    unicode = { activeVersion: '' };
    markers: { dispose(): void }[] = [];
    open(el: HTMLElement): void {
      this.element = el;
      state.hosts.push(el);
    }
    loadAddon(): void {}
    onBinary(): { dispose(): void } {
      return { dispose(): void {} };
    }
    onData(): { dispose(): void } {
      return { dispose(): void {} };
    }
    onRender(): { dispose(): void } {
      return { dispose(): void {} };
    }
    onResize(): { dispose(): void } {
      return { dispose(): void {} };
    }
    onScroll(): { dispose(): void } {
      return { dispose(): void {} };
    }
    onWriteParsed(): { dispose(): void } {
      return { dispose(): void {} };
    }
    // The buffer surface the cell border sync reads (Terminal.tsx).
    buffer = {
      onBufferChange: () => ({ dispose(): void {} }),
      active: { type: 'normal', baseY: 0, viewportY: 0, cursorY: 0 },
      normal: { type: 'normal', baseY: 0, viewportY: 0, cursorY: 0 },
    };
    registerMarker(offset = 0): { line: number; isDisposed: boolean; dispose(): void } {
      return { line: offset, isDisposed: false, dispose(): void {} };
    }
    write(): void {}
    reset(): void {}
    clear(): void {}
    focus(): void {}
    resize(c: number, r: number): void {
      this.cols = c;
      this.rows = r;
    }
    scrollLines(): void {}
    scrollToBottom(): void {}
    select(): void {}
    selectLines(): void {}
    clearSelection(): void {}
    refresh(): void {}
    dispose(): void {}
  }
  return { Terminal: MockTerminal, __mockState: state };
});

vi.mock('@xterm/addon-fit', () => ({ FitAddon: class { fit(): void {} } }));
vi.mock('@xterm/addon-webgl', () => ({ WebglAddon: class {} }));
vi.mock('@xterm/addon-web-links', () => ({ WebLinksAddon: class {} }));
vi.mock('@xterm/addon-unicode11', () => ({ Unicode11Addon: class {} }));
vi.mock('@xterm/addon-image', () => ({ ImageAddon: class {} }));

// Imported after the mocks so Terminal.tsx picks them up.
const { default: Terminal } = await import('@/components/Terminal');
const mockState = (
  (await import('@xterm/xterm')) as unknown as {
    __mockState: { hosts: HTMLElement[] };
  }
).__mockState;

beforeEach(() => {
  constructedCallbacks.length = 0;
  sentMessages.length = 0;
  mockState.hosts.length = 0;
  vi.useFakeTimers();
});

afterEach(() => {
  cleanup();
  // The unmount cleanup preserves the terminal and schedules a 100ms
  // delayed dispose that nulls the preservation. On the fake clock that
  // timer never fires otherwise, so the preserved term would leak into the
  // next test's mount, whose restore path never calls open() — advance
  // past it so every test starts with a fresh open().
  vi.advanceTimersByTime(150);
  vi.useRealTimers();
  vi.restoreAllMocks();
});

/** Render, then advance past the 500ms auto-connect timer so connect() runs. */
function renderAndConnect(props: React.ComponentProps<typeof Terminal>) {
  const result = render(<Terminal {...props} />);
  act(() => {
    vi.advanceTimersByTime(500);
  });
  return result;
}

describe('bundled terminal cell borders', () => {
  it('requests a refresh without declaring cell-border support', () => {
    renderAndConnect({ wsUrl: 'ws://localhost:9999/term' });
    const connected = create(ConnectedSchema, { cols: 80, rows: 24, sessionId: 'test' });
    act(() => constructedCallbacks[0].onConnected?.(connected));
    expect(sentMessages.map(({ message }) => message.case)).toContain('refresh');
    expect(sentMessages.map(({ message }) => message.case)).not.toContain('cellBorderSupport');
  });

  it('does not register a renderer for unsolicited border frames', () => {
    renderAndConnect({ wsUrl: 'ws://localhost:9999/term' });
    expect(constructedCallbacks).toHaveLength(1);
    expect(constructedCallbacks[0].onCellBorders).toBeUndefined();
  });
});
