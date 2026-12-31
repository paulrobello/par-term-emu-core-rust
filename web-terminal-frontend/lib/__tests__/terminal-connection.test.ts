/**
 * Tests for the framework-free TerminalConnection class (QA-005, targeting
 * the QA-008 extraction).
 *
 * The WebSocket global is replaced with a MockWebSocket whose event emission
 * is driven manually by the tests; fake timers drive the reconnect backoff
 * (500ms doubling to a 5s cap) and the 25s heartbeat with 10s stale-pong
 * timeout.
 */

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { TerminalConnection } from '@/lib/terminal-connection';
import {
  encodeClientMessage,
  createPingMessage,
  createResizeMessage,
  createInputBytesMessage,
} from '@/lib/protocol';
import {
  ClientMessageSchema,
  ServerMessageSchema,
  ErrorSchema,
  ModeChangedSchema,
  OutputSchema,
  PongSchema,
  RefreshSchema,
  ResizeSchema,
  ShutdownSchema,
  TitleSchema,
  BellSchema,
  ConnectedSchema,
  InlineImageSchema,
  CwdChangedSchema,
  HyperlinkAddedSchema,
  SelectionChangedSchema,
  UserVarChangedSchema,
  UploadStartedSchema,
  UploadFinishedSchema,
} from '@/lib/proto/terminal_pb';
import * as pako from 'pako';
import type { ServerMessage } from '@/lib/proto/terminal_pb';

// Schedules mirrored from lib/terminal-connection.ts.
const HEARTBEAT_INTERVAL_MS = 25_000;
const RETRY_DELAY_BASE_MS = 500;
const RETRY_DELAY_MAX_MS = 5_000;

const encoder = new TextEncoder();

// =============================================================================
// Mock WebSocket
// =============================================================================

/** Every socket the connection ever constructed, oldest first. */
const sockets: MockWebSocket[] = [];

class MockWebSocket {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSING = 2;
  static readonly CLOSED = 3;

  /** When set, the next construction throws this (invalid-URL path). */
  static nextConstructionError: Error | null = null;

  readonly url: string;
  readyState = MockWebSocket.CONNECTING;
  binaryType = 'blob';
  closeCalls = 0;
  sent: ArrayBuffer[] = [];
  bufferedAmount = 0;

  onopen: (() => void) | null = null;
  onclose: (() => void) | null = null;
  onerror: (() => void) | null = null;
  onmessage: ((event: { data: ArrayBuffer }) => void) | null = null;

  constructor(url: string) {
    this.url = url;
    if (MockWebSocket.nextConstructionError) {
      const err = MockWebSocket.nextConstructionError;
      MockWebSocket.nextConstructionError = null;
      throw err;
    }
    sockets.push(this);
  }

  send(data: ArrayBuffer): void {
    this.sent.push(data);
    this.bufferedAmount += data.byteLength;
  }

  close(): void {
    this.closeCalls += 1;
    this.readyState = MockWebSocket.CLOSED;
  }

  // --- test-side event controls (the real socket fires these itself) ---

  simulateOpen(): void {
    this.readyState = MockWebSocket.OPEN;
    this.onopen?.();
  }

  simulateClose(): void {
    this.readyState = MockWebSocket.CLOSED;
    this.onclose?.();
  }

  simulateError(): void {
    this.onerror?.();
  }

  simulateMessage(data: ArrayBuffer): void {
    this.onmessage?.({ data });
  }
}

// =============================================================================
// Helpers
// =============================================================================

// Return type is inferred (not TerminalConnectionCallbacks) so the vi.fn()
// Mock types survive for `.mock` access; the object remains structurally
// assignable to TerminalConnectionCallbacks at the constructor.
function createCallbacks() {
  return {
    onStatus: vi.fn(),
    onRetryingChange: vi.fn(),
    onConnectionClosed: vi.fn(),
    onConnectionError: vi.fn(),
    onInvalidUrl: vi.fn(),
    onOpen: vi.fn(),
    onOutput: vi.fn(),
    onConnected: vi.fn(),
    onServerResize: vi.fn(),
    onRefresh: vi.fn(),
    onTitle: vi.fn(),
    onServerError: vi.fn(),
    onShutdown: vi.fn(),
    onModeChanged: vi.fn(),
    onHyperlinkAdded: vi.fn(),
    onUserVarChanged: vi.fn(),
    onSelectionChanged: vi.fn(),
    onInlineImage: vi.fn(),
    onUploadStarted: vi.fn(),
    onUploadFinished: vi.fn(),
    onPong: vi.fn(),
  };
}

/** Wire-format frame (uncompressed) for a server message oneof case. */
function serverFrame(message: ServerMessage['message']): ArrayBuffer {
  const payload = toBinary(
    ServerMessageSchema,
    create(ServerMessageSchema, { message }),
  );
  const frame = new Uint8Array(payload.length + 1);
  frame[0] = 0x00;
  frame.set(payload, 1);
  return frame.buffer;
}

const outputFrame = (text: string) =>
  serverFrame({ case: 'output', value: create(OutputSchema, { data: encoder.encode(text) }) });
const pongFrame = () => serverFrame({ case: 'pong', value: create(PongSchema, {}) });
const shutdownFrame = (reason: string) =>
  serverFrame({ case: 'shutdown', value: create(ShutdownSchema, { reason }) });

type Callbacks = ReturnType<typeof createCallbacks>;

function makeConnection(url = 'ws://test/socket'): { conn: TerminalConnection; cbs: Callbacks } {
  const cbs = createCallbacks();
  const conn = new TerminalConnection(url, cbs);
  return { conn, cbs };
}

/** connect() and open the first socket. */
function openConnection(): { conn: TerminalConnection; cbs: Callbacks; ws: MockWebSocket } {
  const { conn, cbs } = makeConnection();
  conn.connect();
  const ws = sockets[0];
  ws.simulateOpen();
  return { conn, cbs, ws };
}

beforeEach(() => {
  vi.useFakeTimers({
    toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'],
  });
  vi.stubGlobal('WebSocket', MockWebSocket);
  sockets.length = 0;
  MockWebSocket.nextConstructionError = null;
  vi.spyOn(console, 'log').mockImplementation(() => {});
  vi.spyOn(console, 'error').mockImplementation(() => {});
  vi.spyOn(console, 'warn').mockImplementation(() => {});
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

// =============================================================================
// connect / send basics
// =============================================================================

describe('connect', () => {
  it('constructs the socket with binary framing and reports connecting -> connected', () => {
    const { conn, cbs } = makeConnection('ws://test/terminal');

    expect(conn.isOpen()).toBe(false);
    conn.connect();

    expect(sockets).toHaveLength(1);
    expect(sockets[0].url).toBe('ws://test/terminal');
    expect(sockets[0].binaryType).toBe('arraybuffer');
    expect(cbs.onStatus).toHaveBeenCalledWith('connecting');
    expect(cbs.onOpen).not.toHaveBeenCalled();

    sockets[0].simulateOpen();

    expect(conn.isOpen()).toBe(true);
    expect(cbs.onStatus).toHaveBeenCalledWith('connected');
    expect(cbs.onOpen).toHaveBeenCalledTimes(1);
    expect(cbs.onRetryingChange).toHaveBeenCalledWith(false);
  });

  it('reports an error and skips socket assignment when the URL is rejected', () => {
    MockWebSocket.nextConstructionError = new Error('Invalid URL');
    const { conn, cbs } = makeConnection('not-a-url');

    conn.connect();

    expect(sockets).toHaveLength(0);
    expect(cbs.onStatus).toHaveBeenCalledWith('error');
    expect(cbs.onInvalidUrl).toHaveBeenCalledWith('not-a-url');
    expect(conn.isOpen()).toBe(false);
  });

  it('maps a socket error to onConnectionError and error status', () => {
    const { conn, cbs } = makeConnection();
    conn.connect();

    sockets[0].simulateError();

    expect(cbs.onStatus).toHaveBeenCalledWith('error');
    expect(cbs.onConnectionError).toHaveBeenCalledTimes(1);
  });

  it('drops undecodable frames without disrupting the connection', () => {
    const { cbs } = openConnection();

    sockets[0].simulateMessage(new ArrayBuffer(0)); // decodeServerMessage throws
    sockets[0].simulateMessage(outputFrame('still alive'));

    expect(cbs.onOutput).toHaveBeenCalledTimes(1);
    expect(cbs.onOutput).toHaveBeenCalledWith('still alive');
  });
});

describe('send', () => {
  it('encodes messages onto the open socket only', () => {
    const { conn } = makeConnection();
    conn.connect();

    // Not open yet: silently dropped.
    conn.send(createResizeMessage(80, 24));
    expect(sockets[0].sent).toHaveLength(0);

    sockets[0].simulateOpen();
    conn.send(createResizeMessage(120, 30));

    expect(sockets[0].sent).toHaveLength(1);
    const decoded = fromBinary(
      ClientMessageSchema,
      new Uint8Array(sockets[0].sent[0]).slice(1),
    );
    expect(decoded.message.case).toBe('resize');
    if (decoded.message.case === 'resize') {
      expect(decoded.message.value.cols).toBe(120);
      expect(decoded.message.value.rows).toBe(30);
    }
  });
});

// =============================================================================
// Reconnect backoff
// =============================================================================

describe('reconnect backoff', () => {
  it('doubles from 500ms and caps at 5s between reconnect attempts', () => {
    const { conn, cbs } = makeConnection();
    conn.connect();

    sockets[0].simulateClose();
    expect(cbs.onRetryingChange).toHaveBeenCalledWith(true);
    expect(cbs.onStatus).toHaveBeenCalledWith('disconnected');
    expect(cbs.onConnectionClosed).toHaveBeenCalledTimes(1);

    const expectedDelays = [
      RETRY_DELAY_BASE_MS,
      1000,
      2000,
      4000,
      RETRY_DELAY_MAX_MS,
      RETRY_DELAY_MAX_MS,
    ];
    for (const delay of expectedDelays) {
      const before = sockets.length;
      vi.advanceTimersByTime(delay - 1);
      expect(sockets.length).toBe(before); // not a millisecond early
      vi.advanceTimersByTime(1);
      expect(sockets.length).toBe(before + 1);
      sockets[sockets.length - 1].simulateClose();
    }

    expect(sockets.length).toBe(1 + expectedDelays.length);
  });

  it('keeps backing off while the server opens the socket and refuses the session', () => {
    const { conn } = makeConnection();
    conn.connect();

    for (const delay of [500, 1000, 2000, 4000, 5000, 5000]) {
      const ws = sockets[sockets.length - 1];
      const before = sockets.length;
      ws.simulateOpen();
      ws.simulateClose();
      vi.advanceTimersByTime(delay - 1);
      expect(sockets.length, `before ${delay}ms`).toBe(before);
      vi.advanceTimersByTime(1);
      expect(sockets.length, `at ${delay}ms`).toBe(before + 1);
    }
  });

  it('resets the backoff to 500ms after a successful connection', () => {
    const { conn } = makeConnection();
    conn.connect();

    sockets[0].simulateClose();
    vi.advanceTimersByTime(500); // first retry (backoff now 1000ms)
    expect(sockets).toHaveLength(2);
    sockets[1].simulateOpen();
    sockets[1].simulateMessage(
      serverFrame({ case: 'connected', value: create(ConnectedSchema, { sessionId: 's' }) }),
    ); // resets the delay

    sockets[1].simulateClose();
    vi.advanceTimersByTime(499);
    expect(sockets).toHaveLength(2); // base delay again, not the doubled one
    vi.advanceTimersByTime(1);
    expect(sockets).toHaveLength(3);
  });

  it('stops reconnecting after cancelRetry()', () => {
    const { conn, cbs } = makeConnection();
    conn.connect();

    sockets[0].simulateClose();
    conn.cancelRetry();
    expect(cbs.onRetryingChange).toHaveBeenCalledWith(false);

    vi.advanceTimersByTime(120_000);
    expect(sockets).toHaveLength(1);
  });
});

// =============================================================================
// Heartbeat
// =============================================================================

describe('heartbeat', () => {
  it('sends a ping every 25s while pongs keep arriving', () => {
    const { ws } = openConnection();

    expect(ws.sent).toHaveLength(0);
    vi.advanceTimersByTime(HEARTBEAT_INTERVAL_MS);
    expect(ws.sent).toHaveLength(1);
    expect(new Uint8Array(ws.sent[0])).toEqual(
      new Uint8Array(encodeClientMessage(createPingMessage())),
    );

    ws.simulateMessage(pongFrame());
    vi.advanceTimersByTime(HEARTBEAT_INTERVAL_MS);
    expect(ws.sent).toHaveLength(2);
    expect(ws.closeCalls).toBe(0);
  });

  it('closes the socket when no pong arrives within the stale window', () => {
    const { ws } = openConnection();

    vi.advanceTimersByTime(HEARTBEAT_INTERVAL_MS); // ping sent, no pong
    expect(ws.sent).toHaveLength(1);

    vi.advanceTimersByTime(HEARTBEAT_INTERVAL_MS); // 50s since open -> stale
    expect(ws.closeCalls).toBe(1);
    expect(ws.readyState).toBe(MockWebSocket.CLOSED);

    // Heartbeat is stopped with the socket: nothing further is sent.
    vi.advanceTimersByTime(120_000);
    expect(ws.sent).toHaveLength(1);
  });

  // A tick of a background tab: the clock has moved a minute, one timer runs.
  const throttledTick = () => {
    vi.setSystemTime(Date.now() + 60_000 - HEARTBEAT_INTERVAL_MS);
    vi.advanceTimersByTime(HEARTBEAT_INTERVAL_MS);
  };

  it('keeps a connection whose pings are answered while ticks are 60s apart', () => {
    const { ws } = openConnection();

    for (let i = 0; i < 5; i += 1) {
      throttledTick();
      ws.simulateMessage(pongFrame());
    }

    expect(ws.closeCalls).toBe(0);
    expect(ws.sent).toHaveLength(5);
  });

  it('closes on the tick after an unanswered ping', () => {
    const { ws } = openConnection();

    throttledTick();
    expect(ws.sent).toHaveLength(1);
    expect(ws.closeCalls).toBe(0);
    throttledTick();
    expect(ws.closeCalls).toBe(1);
  });

  it('takes any frame as the answer, not only a pong', () => {
    const { ws } = openConnection();

    vi.advanceTimersByTime(HEARTBEAT_INTERVAL_MS);
    ws.simulateMessage(outputFrame('busy'));
    vi.advanceTimersByTime(HEARTBEAT_INTERVAL_MS);

    expect(ws.closeCalls).toBe(0);
    expect(ws.sent).toHaveLength(2);
  });

  it('credits each pong with what was sent before its ping', () => {
    const { conn, cbs, ws } = openConnection();
    const input = () => conn.send(createInputBytesMessage(new Uint8Array([1, 2, 3])));
    const size = (i: number) => ws.sent[i].byteLength;

    input();
    vi.advanceTimersByTime(HEARTBEAT_INTERVAL_MS); // the heartbeat's ping
    input();
    conn.ping();
    input();
    const total = ws.sent.reduce((sum, data) => sum + data.byteLength, 0);
    expect(conn.unackedBytes()).toBe(total);

    ws.simulateMessage(pongFrame());
    expect(conn.unackedBytes()).toBe(total - size(0) - size(1));
    ws.simulateMessage(pongFrame());
    expect(conn.unackedBytes()).toBe(size(4));
    expect(cbs.onPong).toHaveBeenCalledTimes(2);
    ws.simulateClose();
    expect(conn.unackedBytes()).toBe(0);
  });

  it('waits while the send buffer drains, and closes once it stops', () => {
    const { conn, ws } = openConnection();
    // Random bytes: the frame must not compress away.
    const data = Uint8Array.from({ length: 400 * 1024 }, () => Math.floor(Math.random() * 256));
    conn.send(createInputBytesMessage(data));

    vi.advanceTimersByTime(HEARTBEAT_INTERVAL_MS); // ping, behind the data
    expect(ws.sent).toHaveLength(2);
    ws.bufferedAmount -= 100 * 1024;
    vi.advanceTimersByTime(HEARTBEAT_INTERVAL_MS);
    expect(ws.closeCalls).toBe(0);
    expect(ws.sent).toHaveLength(2); // no second ping

    ws.bufferedAmount -= 1024; // too little to count
    vi.advanceTimersByTime(HEARTBEAT_INTERVAL_MS);
    expect(ws.closeCalls).toBe(1);
  });
});

// =============================================================================
// Dispatch routing
// =============================================================================

describe('dispatch routing', () => {
  it('routes each decoded message type to its callback', () => {
    const { cbs, ws } = openConnection();

    ws.simulateMessage(outputFrame('hello \x1b[31mworld\x1b[0m'));
    expect(cbs.onOutput).toHaveBeenCalledWith('hello \x1b[31mworld\x1b[0m');

    ws.simulateMessage(
      serverFrame({
        case: 'connected',
        value: create(ConnectedSchema, { cols: 80, rows: 24, sessionId: 'sess-1' }),
      }),
    );
    expect(cbs.onConnected).toHaveBeenCalledTimes(1);
    expect(cbs.onConnected.mock.calls[0][0]).toMatchObject({
      cols: 80,
      rows: 24,
      sessionId: 'sess-1',
    });

    ws.simulateMessage(
      serverFrame({ case: 'resize', value: create(ResizeSchema, { cols: 100, rows: 30 }) }),
    );
    expect(cbs.onServerResize.mock.calls[0][0]).toMatchObject({ cols: 100, rows: 30 });

    ws.simulateMessage(
      serverFrame({
        case: 'refresh',
        value: create(RefreshSchema, { cols: 100, rows: 30, screenContent: encoder.encode('scr') }),
      }),
    );
    expect(cbs.onRefresh).toHaveBeenCalledTimes(1);

    ws.simulateMessage(
      serverFrame({ case: 'title', value: create(TitleSchema, { title: 'my tab' }) }),
    );
    expect(cbs.onTitle.mock.calls[0][0]).toMatchObject({ title: 'my tab' });

    ws.simulateMessage(
      serverFrame({ case: 'error', value: create(ErrorSchema, { message: 'boom' }) }),
    );
    expect(cbs.onServerError).toHaveBeenCalledWith('boom', undefined);

    ws.simulateMessage(
      serverFrame({
        case: 'modeChanged',
        value: create(ModeChangedSchema, { mode: 'cursor_visible', enabled: false }),
      }),
    );
    expect(cbs.onModeChanged).toHaveBeenCalledWith('cursor_visible', false);
  });

  it('ignores bell frames without touching any callback', () => {
    const { cbs, ws } = openConnection();

    ws.simulateMessage(serverFrame({ case: 'bell', value: create(BellSchema, {}) }));

    expect(cbs.onOutput).not.toHaveBeenCalled();
    expect(cbs.onStatus).not.toHaveBeenCalledWith('disconnected');
    expect(cbs.onServerError).not.toHaveBeenCalled();
  });

  it('routes an inlineImage frame to onInlineImage with its payload intact', () => {
    const { cbs, ws } = openConnection();

    ws.simulateMessage(
      serverFrame({
        case: 'inlineImage',
        value: create(InlineImageSchema, {
          imageId: 42n,
          paneId: 7,
          format: 'rgba',
          width: 2,
          height: 2,
          data: new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]),
        }),
      }),
    );

    expect(cbs.onInlineImage).toHaveBeenCalledTimes(1);
    const frame = cbs.onInlineImage.mock.calls[0][0];
    expect(frame.imageId).toBe(42n);
    expect(frame.paneId).toBe(7);
    expect(frame.format).toBe('rgba');
    expect(frame.width).toBe(2);
    expect(frame.height).toBe(2);
    expect(Array.from(frame.data)).toEqual([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
  });

  it('routes upload events to the upload callbacks', () => {
    const { cbs, ws } = openConnection();

    ws.simulateMessage(
      serverFrame({
        case: 'uploadStarted',
        value: create(UploadStartedSchema, { uploadId: 7n }),
      }),
    );
    expect(cbs.onUploadStarted).toHaveBeenCalledTimes(1);
    expect(cbs.onUploadStarted.mock.calls[0][0].uploadId).toBe(7n);

    ws.simulateMessage(
      serverFrame({
        case: 'uploadFinished',
        value: create(UploadFinishedSchema, {
          uploadId: 7n,
          path: '/tmp/par-mux-uploads/upload-1-file.txt',
          error: undefined,
        }),
      }),
    );
    expect(cbs.onUploadFinished).toHaveBeenCalledTimes(1);
    expect(cbs.onUploadFinished.mock.calls[0][0]).toMatchObject({
      uploadId: 7n,
      path: '/tmp/par-mux-uploads/upload-1-file.txt',
    });
  });
});

// =============================================================================
// Shutdown classification and reconnect policy
// =============================================================================

describe('shutdown classification', () => {
  it.each(['Shell exited with code 0', 'session dead: DEAD SESSION'])(
    'classifies %s as session-ended and stops auto-reconnect',
    (reason) => {
      const { cbs, ws } = openConnection();

      ws.simulateMessage(shutdownFrame(reason));
      expect(cbs.onShutdown).toHaveBeenCalledWith(reason, 'session-ended');

      ws.simulateClose();
      vi.advanceTimersByTime(120_000);
      expect(sockets).toHaveLength(1); // no reconnect attempt
    },
  );

  it('classifies idle timeout as idle-timeout but still reconnects', () => {
    const { cbs } = openConnection();

    sockets[0].simulateMessage(shutdownFrame('Idle timeout reached'));
    expect(cbs.onShutdown).toHaveBeenCalledWith('Idle timeout reached', 'idle-timeout');

    sockets[0].simulateClose();
    vi.advanceTimersByTime(RETRY_DELAY_BASE_MS);
    expect(sockets).toHaveLength(2); // reconnect allowed
  });

  it('classifies other reasons as server shutdown and still reconnects', () => {
    const { cbs } = openConnection();

    sockets[0].simulateMessage(shutdownFrame('server restarting'));
    expect(cbs.onShutdown).toHaveBeenCalledWith('server restarting', 'server');

    sockets[0].simulateClose();
    vi.advanceTimersByTime(RETRY_DELAY_BASE_MS);
    expect(sockets).toHaveLength(2);
  });
});

// =============================================================================
// dispose
// =============================================================================

describe('dispose', () => {
  it('closes the socket exactly once and is idempotent', () => {
    const { conn } = openConnection();

    conn.dispose();
    expect(sockets[0].closeCalls).toBe(1);

    conn.dispose(); // second call must be a no-op
    expect(sockets[0].closeCalls).toBe(1);
  });

  it('stops the heartbeat (no pings after dispose)', () => {
    const { conn, ws } = openConnection();

    conn.dispose();
    vi.advanceTimersByTime(120_000);
    expect(ws.sent).toHaveLength(0);
  });

  it('does not reconnect after a deliberate disconnect, but stays observable', () => {
    const { conn, cbs } = openConnection();

    conn.dispose();
    sockets[0].simulateClose(); // the real close event arriving

    expect(cbs.onStatus).toHaveBeenCalledWith('disconnected');
    expect(cbs.onConnectionClosed).toHaveBeenCalledTimes(1);

    vi.advanceTimersByTime(120_000);
    expect(sockets).toHaveLength(1);
  });

  it('makes later connect() calls a no-op', () => {
    const { conn } = openConnection();

    conn.dispose();
    conn.connect();

    expect(sockets).toHaveLength(1);
  });
});

// =============================================================================
// Decode + dispatch: remaining routed cases, compressed frames, ignored cases
// =============================================================================

describe('decode and dispatch edge cases', () => {
  it('routes hyperlink, user-var, and selection messages to their callbacks', () => {
    const { cbs, ws } = openConnection();

    ws.simulateMessage(
      serverFrame({
        case: 'hyperlinkAdded',
        value: create(HyperlinkAddedSchema, { url: 'https://example.com', row: 3, col: 7 }),
      }),
    );
    expect(cbs.onHyperlinkAdded).toHaveBeenCalledTimes(1);
    expect(cbs.onHyperlinkAdded.mock.calls[0][0]).toMatchObject({
      url: 'https://example.com',
      row: 3,
      col: 7,
    });

    ws.simulateMessage(
      serverFrame({
        case: 'userVarChanged',
        value: create(UserVarChangedSchema, { name: 'branch', value: 'main', oldValue: 'dev' }),
      }),
    );
    expect(cbs.onUserVarChanged.mock.calls[0][0]).toMatchObject({
      name: 'branch',
      value: 'main',
      oldValue: 'dev',
    });

    ws.simulateMessage(
      serverFrame({
        case: 'selectionChanged',
        value: create(SelectionChangedSchema, { startCol: 1, startRow: 2, endCol: 5, endRow: 2 }),
      }),
    );
    expect(cbs.onSelectionChanged.mock.calls[0][0]).toMatchObject({
      startCol: 1,
      startRow: 2,
      endCol: 5,
      endRow: 2,
    });
  });

  it('inflates a zlib-compressed frame before dispatching it', () => {
    const { cbs, ws } = openConnection();
    const text = 'x'.repeat(4096);
    const payload = toBinary(
      ServerMessageSchema,
      create(ServerMessageSchema, {
        message: { case: 'output', value: create(OutputSchema, { data: encoder.encode(text) }) },
      }),
    );
    const compressed = pako.deflate(payload);
    const frame = new Uint8Array(compressed.length + 1);
    frame[0] = 0x01; // compressed flag
    frame.set(compressed, 1);

    ws.simulateMessage(frame.buffer);

    expect(cbs.onOutput).toHaveBeenCalledWith(text);
  });

  it('decodes multi-byte UTF-8 output into the original string', () => {
    const { cbs, ws } = openConnection();

    ws.simulateMessage(outputFrame('héllo — 世界 🌍'));

    expect(cbs.onOutput).toHaveBeenCalledWith('héllo — 世界 🌍');
  });

  it('drops message types with no handler without invoking any callback', () => {
    const { cbs, ws } = openConnection();
    const before = Object.fromEntries(
      Object.entries(cbs).map(([name, cb]) => [name, cb.mock.calls.length]),
    );

    ws.simulateMessage(
      serverFrame({ case: 'cwdChanged', value: create(CwdChangedSchema, { newCwd: '/tmp' }) }),
    );

    for (const [name, cb] of Object.entries(cbs)) {
      expect(cb.mock.calls.length, name).toBe(before[name]);
    }
  });
});

// =============================================================================
// Reconnect: edge cases beyond the backoff schedule
// =============================================================================

describe('reconnect edge cases', () => {
  it('closes an already-open socket before opening a new one on connect()', () => {
    const { conn, ws } = openConnection();

    conn.connect();

    expect(ws.closeCalls).toBe(1);
    expect(sockets).toHaveLength(2);
    expect(conn.isOpen()).toBe(false); // new socket not yet open
    sockets[1].simulateOpen();
    expect(conn.isOpen()).toBe(true);
  });

  it('cancelRetry() before the timer fires prevents the pending reconnect', () => {
    const { conn } = makeConnection();
    conn.connect();

    sockets[0].simulateClose();
    vi.advanceTimersByTime(RETRY_DELAY_BASE_MS - 1);
    conn.cancelRetry();
    vi.advanceTimersByTime(RETRY_DELAY_MAX_MS * 10);

    expect(sockets).toHaveLength(1);
  });

  it('a manual connect() after cancelRetry() re-arms auto-reconnect', () => {
    const { conn } = makeConnection();
    conn.connect();
    sockets[0].simulateClose();
    conn.cancelRetry();

    conn.connect(); // manual reconnect clears the cancelled flag
    expect(sockets).toHaveLength(2);

    sockets[1].simulateClose();
    vi.advanceTimersByTime(RETRY_DELAY_BASE_MS);
    expect(sockets).toHaveLength(3);
  });

  it('cancelRetry() resets the backoff so the next schedule starts at the base delay', () => {
    const { conn } = makeConnection();
    conn.connect();

    // Grow the backoff to 2s.
    sockets[0].simulateClose();
    vi.advanceTimersByTime(500);
    sockets[1].simulateClose();
    vi.advanceTimersByTime(1000);
    expect(sockets).toHaveLength(3);

    conn.cancelRetry();
    conn.connect();
    expect(sockets).toHaveLength(4);
    sockets[3].simulateClose();
    vi.advanceTimersByTime(RETRY_DELAY_BASE_MS - 1);
    expect(sockets).toHaveLength(4);
    vi.advanceTimersByTime(1);
    expect(sockets).toHaveLength(5);
  });

  it('a session-ended shutdown suppresses reconnect even after an error then close', () => {
    const { cbs, ws } = openConnection();

    ws.simulateMessage(shutdownFrame('shell exited'));
    ws.simulateError();
    ws.simulateClose();
    vi.advanceTimersByTime(120_000);

    expect(cbs.onConnectionError).toHaveBeenCalledTimes(1);
    expect(sockets).toHaveLength(1);
  });

  it('a pong arriving late in the window defers the stale close', () => {
    const { ws } = openConnection();

    vi.advanceTimersByTime(HEARTBEAT_INTERVAL_MS); // ping 1, no pong yet
    vi.advanceTimersByTime(HEARTBEAT_INTERVAL_MS - 1);
    ws.simulateMessage(pongFrame()); // lands just before the next tick
    vi.advanceTimersByTime(1); // 50s since open, but 1ms since pong

    expect(ws.closeCalls).toBe(0);
    expect(ws.sent).toHaveLength(2);
  });
});

// RC-024: one connection owns at most one socket, and only that socket is heard.
describe('TerminalConnection socket replacement', () => {
  beforeEach(() => {
    sockets.length = 0;
    vi.useFakeTimers();
    vi.stubGlobal('WebSocket', MockWebSocket);
  });
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it('ignores the replaced socket: no retry, no second socket, no output', () => {
    const cbs = createCallbacks();
    const conn = new TerminalConnection('ws://x/ws', cbs);
    conn.connect();
    sockets[0].simulateOpen();
    conn.connect();
    sockets[1].simulateOpen();
    cbs.onStatus.mockClear();

    sockets[0].simulateClose();
    sockets[0].simulateError();
    sockets[0].simulateMessage(pongFrame());
    vi.advanceTimersByTime(10_000);

    expect(sockets).toHaveLength(2);
    expect(conn.isOpen()).toBe(true);
    expect(cbs.onStatus).not.toHaveBeenCalled();
    expect(cbs.onConnectionClosed).not.toHaveBeenCalled();
  });

  it('closes a socket that is still dialing', () => {
    const conn = new TerminalConnection('ws://x/ws', createCallbacks());
    conn.connect();
    conn.connect();
    expect(sockets[0].closeCalls).toBe(1);
  });

  it('a manual connect during backoff cancels the pending retry', () => {
    const conn = new TerminalConnection('ws://x/ws', createCallbacks());
    conn.connect();
    sockets[0].simulateClose();
    conn.connect();
    vi.advanceTimersByTime(10_000);
    expect(sockets).toHaveLength(2);
  });
});

describe('TerminalConnection dropped frames', () => {
  beforeEach(() => {
    sockets.length = 0;
    vi.stubGlobal('WebSocket', MockWebSocket);
  });
  afterEach(() => vi.unstubAllGlobals());

  it('reports a frame it cannot decode instead of only logging it', () => {
    vi.spyOn(console, 'error').mockImplementation(() => {});
    const onDecodeError = vi.fn();
    const conn = new TerminalConnection('ws://x/ws', { onDecodeError });
    conn.connect();
    sockets[0].simulateOpen();
    sockets[0].simulateMessage(new ArrayBuffer(0));
    expect(onDecodeError).toHaveBeenCalledWith('Empty message');
    conn.dispose();
    vi.restoreAllMocks();
  });
});

// RC-121: Output.data is a byte stream; frames split characters.
describe('TerminalConnection output decoding', () => {
  beforeEach(() => {
    sockets.length = 0;
    vi.stubGlobal('WebSocket', MockWebSocket);
  });
  afterEach(() => vi.unstubAllGlobals());

  const bytesFrame = (bytes: number[]) =>
    serverFrame({ case: 'output', value: create(OutputSchema, { data: new Uint8Array(bytes) }) });

  it('joins a character split across frames, and forgets it on a new socket', () => {
    const seen: string[] = [];
    const conn = new TerminalConnection('ws://x/ws', { onOutput: (d) => seen.push(d) });
    conn.connect();
    sockets[0].simulateOpen();
    sockets[0].simulateMessage(bytesFrame([0xe2, 0x94]));
    sockets[0].simulateMessage(bytesFrame([0x80]));
    expect(seen.join('')).toBe('─');

    sockets[0].simulateMessage(bytesFrame([0xe2]));
    conn.connect();
    sockets[1].simulateOpen();
    seen.length = 0;
    sockets[1].simulateMessage(bytesFrame([0x41]));
    expect(seen.join('')).toBe('A');
    conn.dispose();
  });
});

// sb-05: the server gives each `?preset=` connection without a session its own.
describe('TerminalConnection preset session', () => {
  beforeEach(() => {
    sockets.length = 0;
    vi.useFakeTimers();
    vi.stubGlobal('WebSocket', MockWebSocket);
  });
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  const connected = (sessionId: string) =>
    serverFrame({ case: 'connected', value: create(ConnectedSchema, { cols: 80, rows: 24, sessionId }) });

  /** Open `url`, be told a session id, drop, and return the retry's URL. */
  const retryUrl = (url: string, sessionId = 'preset-abc') => {
    const conn = new TerminalConnection(url, createCallbacks());
    conn.connect();
    sockets[0].simulateOpen();
    sockets[0].simulateMessage(connected(sessionId));
    sockets[0].simulateClose();
    vi.advanceTimersByTime(10_000);
    expect(conn.getUrl()).toBe(url);
    conn.dispose();
    return sockets[1].url;
  };

  it('returns to its session on an automatic reconnect, still naming the preset', () => {
    expect(retryUrl('ws://x/ws?preset=vim')).toBe('ws://x/ws?preset=vim&session=preset-abc');
  });

  it('replaces an empty session parameter', () => {
    expect(retryUrl('ws://x/ws?session=&preset=vim')).toBe(
      'ws://x/ws?session=&preset=vim&session=preset-abc',
    );
  });

  it('keeps the id through a failed retry', () => {
    const conn = new TerminalConnection('ws://x/ws?preset=vim', createCallbacks());
    conn.connect();
    sockets[0].simulateMessage(connected('preset-abc'));
    sockets[0].simulateClose();
    vi.advanceTimersByTime(10_000);
    sockets[1].simulateClose();
    vi.advanceTimersByTime(10_000);
    expect(sockets[2].url).toBe('ws://x/ws?preset=vim&session=preset-abc');
    conn.dispose();
  });

  it.each(['ws://x/ws', 'ws://x/ws?session=mine&preset=vim', 'ws://x/ws?readonly=1'])(
    'leaves %s as it was',
    (url) => {
      expect(retryUrl(url)).toBe(url);
    },
  );

  it('does not carry the id to another connection', () => {
    retryUrl('ws://x/ws?preset=vim');
    const next = new TerminalConnection('ws://x/ws?preset=vim', createCallbacks());
    next.connect();
    expect(sockets[2].url).toBe('ws://x/ws?preset=vim');
    next.dispose();
  });
});

describe('TerminalConnection refused fixed pane', () => {
  const refusal = (message: string, code = 'session_refused') =>
    serverFrame({ case: 'error', value: create(ErrorSchema, { message, code }) });

  /** Connect to `url`, be answered with `frame`, lose the socket, wait. */
  const answeredWith = (url: string, frame: ArrayBuffer) => {
    const { conn, cbs } = makeConnection(url);
    conn.connect();
    sockets[0].simulateOpen();
    sockets[0].simulateMessage(frame);
    sockets[0].simulateClose();
    vi.advanceTimersByTime(60_000);
    return { conn, cbs };
  };

  it.each(['ws://x/ws?session=pane-3', 'ws://x/ws?readonly=1&session=pane-3'])(
    'stops dialing %s once the pane does not exist',
    (url) => {
      const { conn, cbs } = answeredWith(url, refusal('mux pane does not exist'));
      expect(sockets).toHaveLength(1);
      expect(cbs.onShutdown).toHaveBeenCalledWith('mux pane does not exist', 'session-ended');
      expect(cbs.onServerError).not.toHaveBeenCalled();
      conn.connect();
      expect(sockets).toHaveLength(2);
      conn.dispose();
    },
  );

  it.each([
    ['ws://x/ws?session=bad%20id', 'invalid session id'],
    ['ws://x/ws?session=pane-x', 'session id is not valid or out of range'],
    ['ws://x/ws?session=workspace-99999999999999999999', 'session id is not valid or out of range'],
  ])('stops dialing %s after "%s"', (url, message) => {
    const { conn, cbs } = answeredWith(url, refusal(message));
    expect(sockets).toHaveLength(1);
    expect(cbs.onShutdown).toHaveBeenCalledWith(message, 'session-ended');
    expect(cbs.onServerError).not.toHaveBeenCalled();
    conn.dispose();
  });

  it.each([
    ['ws://x/ws?preset=vim', 'unknown preset', 'session_refused'],
    ['ws://x/ws?session=bad%20id', 'invalid session id', ''],
    ['ws://x/ws?session=workspace-active', 'mux pane does not exist', 'session_refused'],
    ['ws://x/ws', 'mux pane does not exist', 'session_refused'],
    ['ws://x/ws?session=pane-3', 'mux daemon unreachable', 'session_refused'],
    ['ws://x/ws?session=pane-3', 'mux connection lost', 'session_refused'],
    ['ws://x/ws?session=pane-3', 'mux pane does not exist', ''],
  ])('keeps retrying %s after "%s" (%s)', (url, message, code) => {
    const { conn, cbs } = answeredWith(url, refusal(message, code));
    expect(sockets.length).toBeGreaterThan(1);
    expect(cbs.onServerError).toHaveBeenCalledWith(message, code);
    conn.dispose();
  });
});

describe('API key', () => {
  it('is added when dialing and appears in no report or log', () => {
    const logged: unknown[] = [];
    for (const level of ['log', 'warn', 'error'] as const) {
      vi.spyOn(console, level).mockImplementation((...args) => { logged.push(...args); });
    }
    const cbs = createCallbacks();
    const conn = new TerminalConnection('ws://h/ws?preset=vim', cbs, 's3cret');
    conn.connect();
    expect(sockets[0].url).toBe('ws://h/ws?preset=vim&api_key=s3cret');
    sockets[0].simulateError();

    MockWebSocket.nextConstructionError = new Error("'ws://h/ws?api_key=s3cret' is invalid");
    conn.connect();
    expect(cbs.onInvalidUrl).toHaveBeenCalledWith('ws://h/ws?preset=vim');
    expect(logged.map(String).join(' ')).not.toContain('s3cret');
  });
});
