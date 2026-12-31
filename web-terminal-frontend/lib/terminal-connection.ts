/**
 * Framework-free terminal WebSocket connection (QA-008).
 *
 * Owns everything connection-shaped that used to live inside
 * components/Terminal.tsx: the WebSocket itself, reconnect/backoff state,
 * the heartbeat timer with dead-connection detection, and binary message
 * decode + dispatch. The component registers UI reactions as callbacks
 * and keeps only xterm wiring and React state.
 *
 * `dispose()` is idempotent, so it is safe under React StrictMode's
 * double-invoked effects.
 */

import type { ConnectionStatus } from '@/types/terminal';
import {
  decodeServerMessage,
  encodeClientMessage,
  createPingMessage,
} from '@/lib/protocol';
import type { ClientMessage, ServerMessage } from '@/lib/protocol';
import { withApiKey } from '@/lib/ws-url';

/** Value carried by a given oneof case of `ServerMessage`. */
export type ServerCase<K extends ServerMessage['message']['case']> =
  Extract<ServerMessage['message'], { case: K }>['value'];

/** How a shutdown reason should be presented; also drives reconnect policy. */
export type ShutdownKind = 'session-ended' | 'idle-timeout' | 'server';

export interface TerminalConnectionCallbacks {
  /** Connection status transitions (connecting/connected/disconnected/error). */
  onStatus?(status: ConnectionStatus): void;
  /** Reconnect-backoff state changed. */
  onRetryingChange?(retrying: boolean): void;
  /** Socket closed (after banner-worthy disconnect). */
  onConnectionClosed?(): void;
  /** Socket errored. */
  onConnectionError?(): void;
  /** A server frame was dropped because it could not be decoded. */
  onDecodeError?(reason: string): void;
  /** The configured URL was rejected by the WebSocket constructor. */
  onInvalidUrl?(url: string): void;
  /** Socket opened (after fitting the terminal, etc.). */
  onOpen?(): void;
  /** The server answered a ping. */
  onPong?(): void;
  /** Decoded terminal output text. */
  onOutput?(data: string): void;
  onConnected?(connected: ServerCase<'connected'>): void;
  onServerResize?(resize: ServerCase<'resize'>): void;
  onCellBorders?(update: ServerCase<'cellBorders'>, snapshot: boolean): void;
  onRefresh?(refresh: ServerCase<'refresh'>): void;
  onTitle?(title: ServerCase<'title'>): void;
  /** The mirrored pane's lifecycle; names the pane the viewer is on. */
  onPaneProcessState?(state: ServerCase<'paneProcessState'>): void;
  onServerError?(message: string, code?: string): void;
  /**
   * Server is shutting down. `kind` mirrors the reason classification:
   * 'session-ended' also stops auto-reconnect (the shell is gone).
   */
  onShutdown?(reason: string, kind: ShutdownKind): void;
  onModeChanged?(mode: string, enabled: boolean): void;
  onHyperlinkAdded?(link: ServerCase<'hyperlinkAdded'>): void;
  onUserVarChanged?(userVar: ServerCase<'userVarChanged'>): void;
  onSelectionChanged?(selection: ServerCase<'selectionChanged'>): void;
  /** OSC 22 pointer shape; `null` restores the client's own pointer. */
  onPointerShapeChanged?(shape: string | null): void;
  /** An inline-image frame (decoded RGBA pixels for a pane graphic). */
  onInlineImage?(frame: ServerCase<'inlineImage'>): void;
  /** A client upload began staging daemon-side (the upload_begin ack). */
  onUploadStarted?(started: ServerCase<'uploadStarted'>): void;
  /** An upload settled: committed (path set) or failed/aborted (error set). */
  onUploadFinished?(finished: ServerCase<'uploadFinished'>): void;
}

const HEARTBEAT_INTERVAL_MS = 25000; // Send ping every 25 seconds
const HEARTBEAT_TIMEOUT_MS = 10000; // A ping unanswered this long is overdue
// More than this leaving the send buffer between two ticks shows the link is
// alive: the pong can be queued behind that data.
const HEARTBEAT_DRAIN_BYTES = 64 * 1024;
const RETRY_DELAY_BASE_MS = 500;
const RETRY_DELAY_MAX_MS = 5000;

const debugLog = (...args: unknown[]): void => {
  if (process.env.NODE_ENV !== 'production') {
    console.log(...args);
  }
};

export class TerminalConnection {
  private ws: WebSocket | null = null;
  private retryTimeout: ReturnType<typeof setTimeout> | null = null;
  private retryDelay = RETRY_DELAY_BASE_MS;
  private isRetrying = false;
  private retryCancelled = false;
  private heartbeatInterval: ReturnType<typeof setInterval> | null = null;
  // When the outstanding ping was sent; null once any frame has arrived since.
  private pingSentAt: number | null = null;
  // Bytes given to the current socket, and how many of them had left its
  // buffer at the last heartbeat tick.
  private sentBytes = 0;
  private drainedBytes = 0;
  // `sentBytes` as each unanswered ping went out, and up to where the server
  // has answered: it reads one connection in order, so a pong acknowledges
  // everything sent before its ping.
  private pingMarks: number[] = [];
  private ackedBytes = 0;
  private disposed = false;
  // Output is a byte stream whose frames can split a character: one streaming
  // decoder per socket holds the partial sequence.
  private decoder = new TextDecoder();
  // The server gives each `?preset=` connection without a session one of its
  // own; reconnects name it, or each would start the program again.
  private presetSession = '';

  constructor(
    private readonly url: string,
    private readonly callbacks: TerminalConnectionCallbacks,
    // Kept out of `url`, which is reported and displayed.
    private readonly apiKey?: string,
  ) {}

  /** The URL this connection was created for. */
  getUrl(): string {
    return this.url;
  }

  /** Whether the underlying socket is currently open. */
  isOpen(): boolean {
    return this.ws?.readyState === WebSocket.OPEN;
  }

  /**
   * Open the connection, replacing any socket it already holds. Only the
   * current socket is listened to: a replaced one's late events are dropped.
   */
  connect(): void {
    if (this.disposed) return;

    if (this.retryTimeout) {
      clearTimeout(this.retryTimeout);
      this.retryTimeout = null;
    }
    this.stopHeartbeat();
    if (this.ws) {
      debugLog('Closing existing connection before reconnecting');
      this.ws.close();
      this.ws = null;
    }

    // Reset cancelled flag when manually connecting
    this.retryCancelled = false;
    this.callbacks.onStatus?.('connecting');

    let ws: WebSocket;
    try {
      ws = new WebSocket(this.dialUrl());
    } catch {
      // The error names the dialed URL, key included.
      console.error('Invalid WebSocket URL:', this.url);
      this.callbacks.onStatus?.('error');
      this.callbacks.onInvalidUrl?.(this.url);
      return;
    }

    ws.binaryType = 'arraybuffer'; // Use binary protocol
    this.ws = ws;
    this.decoder = new TextDecoder();
    this.sentBytes = 0;
    this.drainedBytes = 0;
    this.pingMarks = [];
    this.ackedBytes = 0;

    ws.onopen = () => {
      if (this.ws !== ws) return;
      debugLog('WebSocket connected');
      this.callbacks.onStatus?.('connected');
      this.isRetrying = false;
      this.callbacks.onRetryingChange?.(false);

      // Start heartbeat for stale connection detection
      this.startHeartbeat();

      this.callbacks.onOpen?.();
      // Note: resize and refresh are sent after receiving 'connected' message
    };

    ws.onmessage = (event) => {
      if (this.ws !== ws) return;
      this.pingSentAt = null;
      try {
        const msg = decodeServerMessage(event.data);
        this.dispatch(msg);
      } catch (err) {
        console.error('Failed to decode message:', err);
        this.callbacks.onDecodeError?.(err instanceof Error ? err.message : String(err));
      }
    };

    ws.onerror = () => {
      if (this.ws !== ws) return;
      // The event holds the socket, and so the dialed URL with the key.
      console.error('WebSocket error');
      this.stopHeartbeat();
      this.callbacks.onStatus?.('error');
      this.callbacks.onConnectionError?.();
    };

    ws.onclose = () => {
      if (this.ws !== ws) return;
      debugLog('WebSocket disconnected');
      this.stopHeartbeat();
      this.ws = null;
      this.callbacks.onStatus?.('disconnected');
      this.callbacks.onConnectionClosed?.();
      // Auto-reconnect unless cancelled
      if (!this.retryCancelled) {
        this.scheduleRetry();
      }
    };
  }

  private dialUrl(): string {
    // Appended, not re-serialized: the server takes the last `session`, and
    // URLSearchParams would rewrite the other values.
    const url = withApiKey(this.url, this.apiKey);
    return this.presetSession
      ? `${url}&session=${encodeURIComponent(this.presetSession)}`
      : url;
  }

  /**
   * A session id the server rejects by its form is rejected every time, and a
   * daemon that says a fixed pane does not exist is up and has restored its
   * panes. Every other refusal can change on retry.
   */
  private isFinalRefusal(message: string, code: string | undefined): boolean {
    if (code !== 'session_refused') return false;
    if (message === 'invalid session id' || message === 'session id is not valid or out of range') return true;
    const session = new URLSearchParams(this.url.split('?')[1] ?? '').get('session');
    return message === 'mux pane does not exist' && session !== null && session.startsWith('pane-');
  }

  private rememberPresetSession(sessionId: string): void {
    const query = new URLSearchParams(this.url.split('?')[1] ?? '');
    if (query.get('preset') && !query.get('session')) {
      this.presetSession = sessionId;
    }
  }

  /** Send a client message (no-op unless the socket is open). */
  send(msg: ClientMessage): void {
    if (this.ws?.readyState === WebSocket.OPEN) {
      const data = encodeClientMessage(msg);
      this.sentBytes += data.byteLength;
      this.ws.send(data);
    }
  }

  /** Send a ping; its pong acknowledges what was sent before it. */
  ping(): void {
    if (this.ws?.readyState !== WebSocket.OPEN) return;
    this.send(createPingMessage());
    this.pingMarks.push(this.sentBytes);
  }

  /**
   * Bytes sent that no pong has acknowledged. `bufferedAmount` cannot say:
   * WebKit reports 0 while it holds megabytes.
   */
  unackedBytes(): number {
    return this.ws ? this.sentBytes - this.ackedBytes : 0;
  }

  /** Stop reconnecting and reset the backoff (does not close the socket). */
  cancelRetry(): void {
    if (this.retryTimeout) {
      clearTimeout(this.retryTimeout);
      this.retryTimeout = null;
    }
    this.isRetrying = false;
    this.retryCancelled = true;
    this.retryDelay = RETRY_DELAY_BASE_MS;
    this.callbacks.onRetryingChange?.(false);
  }

  /** Stop the heartbeat timer (does not close the socket). */
  stopHeartbeat(): void {
    if (this.heartbeatInterval) {
      clearInterval(this.heartbeatInterval);
      this.heartbeatInterval = null;
    }
  }

  /**
   * Tear the connection down: cancels retries, stops the heartbeat, and
   * closes the socket. The close still fires the usual disconnected
   * status/banner callbacks (deliberate disconnects are observable too,
   * matching the previous inline behavior). Idempotent — safe to call
   * from cleanup paths that may run more than once (React StrictMode).
   */
  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    this.cancelRetry();
    this.stopHeartbeat();
    if (this.ws) {
      this.ws.close();
    }
  }

  private scheduleRetry(): void {
    if (this.retryCancelled) return;

    this.isRetrying = true;
    this.callbacks.onRetryingChange?.(true);

    const delay = this.retryDelay;
    debugLog(`Scheduling reconnect in ${delay}ms`);

    this.retryTimeout = setTimeout(() => {
      if (!this.retryCancelled) {
        // Increase delay for next retry (max 5 seconds)
        this.retryDelay = Math.min(this.retryDelay * 2, RETRY_DELAY_MAX_MS);
        this.connect();
      }
    }, delay);
  }

  private startHeartbeat(): void {
    this.stopHeartbeat(); // Clear any existing heartbeat
    this.pingSentAt = null;

    this.heartbeatInterval = setInterval(() => {
      const ws = this.ws;
      if (!ws || ws.readyState !== WebSocket.OPEN) {
        this.stopHeartbeat();
        return;
      }

      const drained = this.sentBytes - ws.bufferedAmount;
      const progress = drained - this.drainedBytes;
      this.drainedBytes = drained;

      // Measured from the ping, not from the last reply: a background tab's
      // timers run once a minute, and no ping is sent in between.
      if (this.pingSentAt !== null) {
        const waited = Date.now() - this.pingSentAt;
        if (waited <= HEARTBEAT_TIMEOUT_MS || progress > HEARTBEAT_DRAIN_BYTES) return;
        console.warn(`Connection stale: no reply in ${waited}ms, closing`);
        this.stopHeartbeat();
        ws.close();
        return;
      }

      try {
        this.ping();
        this.pingSentAt = Date.now();
        debugLog('Heartbeat ping sent');
      } catch (err) {
        console.error('Failed to send heartbeat ping:', err);
        this.stopHeartbeat();
        ws.close();
      }
    }, HEARTBEAT_INTERVAL_MS);
  }

  private dispatch(msg: ServerMessage): void {
    switch (msg.message.case) {
      case 'output': {
        const output = msg.message.value;
        this.callbacks.onOutput?.(this.decoder.decode(output.data, { stream: true }));
        break;
      }

      case 'cellBorders':
      case 'cellBorderRows':
        this.callbacks.onCellBorders?.(msg.message.value, msg.message.case === 'cellBorders');
        break;

      case 'connected':
        // Only now is there a session: a refusal opens the socket too.
        this.retryDelay = RETRY_DELAY_BASE_MS;
        this.rememberPresetSession(msg.message.value.sessionId);
        this.callbacks.onConnected?.(msg.message.value);
        break;

      case 'resize':
        this.callbacks.onServerResize?.(msg.message.value);
        break;

      case 'refresh':
        this.callbacks.onRefresh?.(msg.message.value);
        break;

      case 'title':
        this.callbacks.onTitle?.(msg.message.value);
        break;

      case 'paneProcessState':
        this.callbacks.onPaneProcessState?.(msg.message.value);
        break;

      case 'bell':
        debugLog('Bell received');
        break;

      case 'error': {
        const { message, code } = msg.message.value;
        if (this.isFinalRefusal(message, code)) {
          this.retryCancelled = true;
          this.callbacks.onShutdown?.(message, 'session-ended');
        } else {
          this.callbacks.onServerError?.(message, code);
        }
        break;
      }

      case 'shutdown': {
        const shutdown = msg.message.value;
        const reason = shutdown.reason || '';
        debugLog('Server shutdown:', shutdown.reason);

        let kind: ShutdownKind;
        if (reason.toLowerCase().includes('shell exited') || reason.toLowerCase().includes('dead session')) {
          kind = 'session-ended';
          this.retryCancelled = true; // Don't auto-reconnect
        } else if (reason.toLowerCase().includes('idle timeout')) {
          kind = 'idle-timeout';
          // Allow reconnect — will create new session
        } else {
          kind = 'server';
          // Allow reconnect for server restarts
        }
        this.callbacks.onShutdown?.(reason, kind);
        break;
      }

      case 'modeChanged':
        this.callbacks.onModeChanged?.(msg.message.value.mode, msg.message.value.enabled);
        break;

      case 'pong':
        this.ackedBytes = this.pingMarks.shift() ?? this.ackedBytes;
        this.callbacks.onPong?.();
        debugLog('Heartbeat pong received');
        break;

      case 'hyperlinkAdded':
        this.callbacks.onHyperlinkAdded?.(msg.message.value);
        break;

      case 'userVarChanged':
        this.callbacks.onUserVarChanged?.(msg.message.value);
        break;

      case 'selectionChanged':
        this.callbacks.onSelectionChanged?.(msg.message.value);
        break;

      case 'pointerShapeChanged':
        this.callbacks.onPointerShapeChanged?.(msg.message.value.shape ?? null);
        break;

      case 'inlineImage':
        this.callbacks.onInlineImage?.(msg.message.value);
        break;

      case 'uploadStarted':
        this.callbacks.onUploadStarted?.(msg.message.value);
        break;

      case 'uploadFinished':
        this.callbacks.onUploadFinished?.(msg.message.value);
        break;

      default:
        // Silently ignore other message types (cwdChanged, triggerMatched, etc.)
        break;
    }
  }
}
