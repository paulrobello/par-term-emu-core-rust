'use client';

import { useEffect, useRef, useCallback, useState } from 'react';
import { Terminal as XTerm } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import { WebglAddon } from '@xterm/addon-webgl';
import { WebLinksAddon } from '@xterm/addon-web-links';
import { Unicode11Addon } from '@xterm/addon-unicode11';
import { ImageAddon } from '@xterm/addon-image';
import type { ConnectionStatus } from '@/types/terminal';
import {
  createInputMessage,
  createResizeMessage,
  createRefreshMessage,
  createInputBytesMessage,
  createPasteMessage,
  themeToXtermOptions,
  type DropCell,
  type ClientMessage,
} from '@/lib/protocol';
import { TerminalConnection } from '@/lib/terminal-connection';
import { PaneUploader } from '@/lib/pane-upload';
import type { UploadUiState } from '@/lib/pane-upload';
import { toUploadFile, UploadSurface } from '@/components/UploadSurface';
import { cursorForPointerShape } from '@/lib/pointer-shape';
import { inlineImageSequence, LiveImages } from '@/lib/inline-image';
import { applyArmedModifiers } from '@/lib/armed-modifiers';
import {
  ignoreServerIgnored,
  isColorReply,
  suppressTerminalReplies,
  watchServerOnly,
} from '@/lib/terminal-replies';
import { endPendingWrapLikeTheServer } from '@/lib/pending-wrap';
import { applyServerWidths } from '@/lib/unicode-widths';
import type { InlineImage } from '@/lib/proto/terminal_pb';
import type { IMarker } from '@xterm/xterm';
import { BorderGrid } from '@/lib/cell-border-grid';
import { drawCellBorders, type BorderTheme } from '@/lib/cell-border-overlay';
import { WriteQueue, type QueueItem } from '@/lib/terminal-write-queue';
import { CsiCountClamp } from '@/lib/clamp-csi-counts';
import {
  clamp,
  clampPan,
  fitViewFontSize,
  fitWidthFontSize,
  pinchPan,
  surplusStrips,
  MAX_ZOOM_FONT_SIZE,
  MIN_ZOOM_FONT_SIZE,
  type Point,
  type Rect,
} from '@/lib/viewport';

interface TerminalProps {
  wsUrl: string;
  /** Percent-encoded API key, added to `wsUrl` only when dialing. */
  apiKey?: string;
  fontSize?: number;
  onStatusChange?: (status: ConnectionStatus) => void;
  onThemeChange?: (backgroundColor: string) => void;
  // `resizePane: true` also sends the fitted size to the server. Phones only
  // resize the shared pane on that deliberate request (see `sendsResizeOnFit`).
  onRefit?: (refitFn: (opts?: { resizePane?: boolean }) => void) => void;
  onFocus?: (focusFn: () => void) => void;
  // A phone's zoom step, from the size on screen; returns the new size.
  onZoomStep?: (stepFn: (delta: number) => number) => void;
  onRetryingChange?: (isRetrying: boolean) => void;
  onConnectControl?: (control: { connect: () => void; disconnect: () => void; cancelRetry: () => void }) => void;
  onSendInput?: (sendFn: (data: string) => void) => void;
  onHyperlinkAdded?: (url: string, row: number, col: number, id?: string) => void;
  onUserVarChanged?: (name: string, value: string, oldValue?: string) => void;
  onSelectionChanged?: (text: string | undefined, cleared: boolean) => void;
  onPointerShapeChanged?: (shape: string | null) => void;
  /** The session the server attached this page to (Connected.session_id). */
  onSessionChange?: (sessionId: string) => void;
}

// Module-level storage to preserve terminal across StrictMode unmount/remount
// StrictMode: mount -> cleanup -> remount. We keep the terminal alive during the brief cleanup.
let preservedTerminal: XTerm | null = null;
let preservedFitAddon: FitAddon | null = null;

// Detect if running on mobile device
const isMobile = (): boolean => {
  if (typeof window === 'undefined') return false;
  return window.innerWidth < 640 || /Android|webOS|iPhone|iPad|iPod|BlackBerry|IEMobile|Opera Mini/i.test(navigator.userAgent);
};

// Whether fitting xterm to its container also resizes the server-side
// terminal. A shared pane has one size and the latest resize wins, so a phone
// that sent its size on every connect or rotation would steal the pane from
// the desktop just by looking. Phones send a size only on a deliberate action
// (the Fit button, or opening the keyboard: `onRefit` with `resizePane`).
const sendsResizeOnFit = (): boolean => !isMobile();

// The server's client limit: MAX_COLS and MAX_ROWS in
// src/streaming/server/mod.rs (par-mux caps a client size at the same values).
// A larger grid can run the browser out of memory.
const MAX_SERVER_COLS = 1000;
const MAX_SERVER_ROWS = 500;
// MAX_PASTE_PAYLOAD_BYTES in src/streaming/server/mod.rs. The server answers a
// paste over it, but one over the WebSocket message limit closes the socket.
const MAX_PASTE_BYTES = 256 * 1024;

// What the server lets this socket do. 'unknown' until Connected says: nothing
// is written to the session then.
type Access = 'unknown' | 'readonly' | 'readwrite';

const WRITE_PIECE_CHARS = 128 * 1024;
// xterm.js throws on a write once 50,000,000 characters wait. One write of any
// size is taken, so past this many the rest goes in the last one.
const MAX_PIECED_CHARS = 45_000_000;

// Each xterm's clamp follows its parser state, so it lives and dies with it.
const clamps = new WeakMap<XTerm, CsiCountClamp>();

// xterm.js runs a C1 control; the server's terminal ignores all of them.
const C1_CONTROLS = /[\x80-\x9f]/g;

// The only way into xterm.js. True when a count was cut further than the
// server's terminal cuts it, so the screen should be asked for again.
const writeTerm = (term: XTerm, data: string, done?: () => void): boolean => {
  let clamp = clamps.get(term);
  if (!clamp) {
    clamp = new CsiCountClamp();
    clamps.set(term, clamp);
  }
  const safe = clamp.filter(data.replace(C1_CONTROLS, ''), term.cols, term.rows);
  // xterm.js yields between writes, not inside one. All pieces are handed
  // over at once, so no other write can land between them.
  let from = 0;
  for (; safe.length - from > WRITE_PIECE_CHARS && from < MAX_PIECED_CHARS; from += WRITE_PIECE_CHARS) {
    term.write(safe.slice(from, from + WRITE_PIECE_CHARS));
  }
  term.write(from === 0 ? safe : safe.slice(from), done);
  return clamp.shortened;
};

// Resize xterm to a size the server reported, without echoing it back. Returns
// false for a size over the limit, which leaves the grid as it is.
const applyServerSize = (
  term: XTerm,
  cols: number,
  rows: number,
  applying: { current: boolean },
  warned: { current: boolean },
): boolean => {
  if (cols > MAX_SERVER_COLS || rows > MAX_SERVER_ROWS) {
    if (!warned.current) {
      console.warn(`Refused server size ${cols}x${rows}: the limit is ${MAX_SERVER_COLS}x${MAX_SERVER_ROWS}`);
      warned.current = true;
    }
    return false;
  }
  if (cols <= 0 || rows <= 0 || (term.cols === cols && term.rows === rows)) return true;
  applying.current = true;
  try {
    term.resize(cols, rows);
  } finally {
    applying.current = false;
  }
  return true;
};

// xterm's scrollbar overlays the right edge of the viewport (FitAddon reserves
// this width when scrollback is on), so it is not surplus to dot-fill.
const SCROLLBAR_RESERVE_PX = 14;

// Show a strip of dim dots (tmux's unused-area fill) aligned to the grid's
// cells, or hide the element when there is no strip.
const paintDots = (
  el: HTMLDivElement | null,
  strip: Rect | null,
  grid: Rect,
  cellW: number,
  cellH: number,
): void => {
  if (!el) return;
  if (!strip || cellW <= 0 || cellH <= 0) {
    el.style.display = 'none';
    return;
  }
  el.style.display = 'block';
  el.style.left = `${strip.left}px`;
  el.style.top = `${strip.top}px`;
  el.style.width = `${strip.width}px`;
  el.style.height = `${strip.height}px`;
  el.style.backgroundSize = `${cellW}px ${cellH}px`;
  el.style.backgroundPosition = `${grid.left - strip.left}px ${grid.top - strip.top}px`;
};

// Get responsive font size based on screen dimensions
const getResponsiveFontSize = (): number => {
  if (typeof window === 'undefined') return 14;
  const width = window.innerWidth;
  const height = window.innerHeight;
  // Use smaller dimension to detect mobile in any orientation
  const minDim = Math.min(width, height);

  // Mobile device detection by smaller dimension
  if (minDim < 500) {
    // Phone in any orientation - use height-based sizing for landscape
    if (height < width) {
      // Landscape - limited height, use smaller font
      return height < 400 ? 4 : 5;
    }
    // Portrait
    return 4;
  }
  if (minDim < 768) return 6;    // Small tablets
  if (width < 1024) return 10;   // Tablets
  return 14;                      // Desktop
};

// Debug-only logger - gated on NODE_ENV so verbose connection/lifecycle
// logs don't ship to production consoles. console.error/console.warn calls
// are left ungated since they surface real diagnostics.
const debugLog = (...args: unknown[]): void => {
  if (process.env.NODE_ENV !== 'production') {
    console.log(...args);
  }
};

// Shared TextDecoder instance - reuse instead of creating per message
const sharedDecoder = new TextDecoder();

// The server trims history to 1 MiB but sends the visible screen whole. With
// every attribute and three 24-bit colours a cell takes about 82 bytes, 41 MB
// on a MAX_SERVER_COLS x MAX_SERVER_ROWS grid. xterm.js refuses writes once
// 50,000,000 characters wait, so this stays under that.
const MAX_SNAPSHOT_SIZE = 40 * 1024 * 1024;

// Most output held for the next frame. A hidden tab gets no animation frames,
// so without a limit the queue grows with whatever the pane prints.
const MAX_QUEUED_CHARS = 4 * 1024 * 1024;
// The same for image frames. The images of one refresh are under half of it.
const MAX_QUEUED_FRAME_CHARS = 32 * 1024 * 1024;

// A screen asked for because xterm.js shows it differently: soon after the
// output that did it, then at most once a second.
const RESYNC_DELAY_MS = 200;
const RESYNC_INTERVAL_MS = 1000;

// Border colours until the server's theme arrives: the initial xterm theme
// above, as a border theme.
const DEFAULT_BORDER_THEME: BorderTheme = {
  background: { r: 10, g: 10, b: 10 },
  foreground: { r: 224, g: 224, b: 224 },
  normal: [
    { r: 26, g: 26, b: 26 }, { r: 248, g: 113, b: 113 }, { r: 74, g: 222, b: 128 }, { r: 251, g: 191, b: 36 },
    { r: 96, g: 165, b: 250 }, { r: 192, g: 132, b: 252 }, { r: 34, g: 211, b: 238 }, { r: 224, g: 224, b: 224 },
  ],
  bright: [
    { r: 136, g: 136, b: 136 }, { r: 252, g: 165, b: 165 }, { r: 134, g: 239, b: 172 }, { r: 253, g: 224, b: 71 },
    { r: 147, g: 197, b: 253 }, { r: 216, g: 180, b: 254 }, { r: 103, g: 232, b: 249 }, { r: 245, g: 245, b: 245 },
  ],
};

// Modes that change how xterm.js encodes input, by their modeChanged names, as
// the DECSET that turns each on. A screen refresh resets xterm, and content from
// an older server carries no modes, so the page re-applies them after it.
// xterm.js does its own mouse and focus reporting from these; the page must not
// add a second encoder.
const INPUT_MODE_SEQUENCES: Readonly<Record<string, string>> = {
  mouse_x10: '\x1b[?9h',
  mouse_normal: '\x1b[?1000h',
  mouse_button_event: '\x1b[?1002h',
  mouse_any_event: '\x1b[?1003h',
  mouse_utf8: '\x1b[?1005h',
  mouse_sgr: '\x1b[?1006h',
  mouse_urxvt: '\x1b[?1015h',
  focus_tracking: '\x1b[?1004h',
  bracketed_paste: '\x1b[?2004h',
  application_cursor: '\x1b[?1h',
  application_keypad: '\x1b=',
};

const MOUSE_TRACKING_MODES: readonly string[] = [
  'mouse_x10',
  'mouse_normal',
  'mouse_button_event',
  'mouse_any_event',
];

// Private OSC bracketing a mode restore, so the focus report xterm.js sends on
// seeing 1004 is not passed on: nothing about this viewer's focus changed.
const MODE_RESTORE_OSC = 7717;
// Refresh content that starts with this (OSC 104) restores the input modes
// itself: build_refresh_replies writes it first.
const SERVER_RESTORES_MODES = '\x1b]104\x07';
// xterm.js lists only the active buffer's markers, so a reset of the page's own
// leaves the alternate screen first: that clears its markers.
const SCREEN_RESET = '\x1b[?47l\x1bc';
const RESTORE_BEGIN = `\x1b]${MODE_RESTORE_OSC};1\x07`;
// CAN first: content cut off inside a sequence must not swallow the marker.
const RESTORE_END = `\x18\x1b]${MODE_RESTORE_OSC};0\x07`;
const modeResetSequence = (mode: string): string =>
  mode === 'application_keypad' ? '\x1b>' : INPUT_MODE_SEQUENCES[mode].replace(/h$/, 'l');

// A frame drawn at its cell, cut to the screen's right and bottom edges.
const frameSequence = (term: XTerm, frame: InlineImage): string | null => {
  const screen = term.element?.querySelector('.xterm-screen');
  const rows = term.rows - frame.row;
  const cols = term.cols - frame.col;
  const pixels = (size: number | undefined, cells: number, left: number) =>
    size ? Math.floor((left * size) / cells) : undefined;
  return inlineImageSequence(
    frame,
    pixels(screen?.clientHeight, term.rows, rows),
    rows,
    pixels(screen?.clientWidth, term.cols, cols),
    cols,
  );
};

export default function Terminal({ wsUrl, apiKey, fontSize, onStatusChange, onThemeChange, onRefit, onFocus, onZoomStep, onRetryingChange, onConnectControl, onSendInput, onHyperlinkAdded, onUserVarChanged, onSelectionChanged, onPointerShapeChanged, onSessionChange }: TerminalProps) {
  const terminalRef = useRef<HTMLDivElement>(null);
  const containerRef = useRef<HTMLDivElement>(null);
  const xtermRef = useRef<XTerm | null>(null);
  const connectionRef = useRef<TerminalConnection | null>(null);
  const dialedKeyRef = useRef<string | undefined>(undefined);
  const fitAddonRef = useRef<FitAddon | null>(null);

  // RAF-batched, ordered apply queue: writes coalesce and flush once per
  // animation frame (60fps = 16ms batches); a cell border update applies
  // in the callback of the write before it, never beside it.
  const writeQueueRef = useRef<WriteQueue | null>(null);
  if (writeQueueRef.current === null) writeQueueRef.current = new WriteQueue();
  const rafIdRef = useRef<number | null>(null);
  // Queued output was dropped: the screen is out of date until a refresh.
  const staleRef = useRef(false);
  // A hidden tab asks for that refresh when it shows again.
  const refreshDueRef = useRef(false);
  const applyBorderItemRef = useRef<(item: Extract<QueueItem, { kind: 'borders' }>) => void>(() => {});

  // Cell borders (lib/cell-border-grid.ts): one grid per xterm buffer,
  // keyed by buffer row. `borderMarkerRef` tracks scrollback eviction.
  const normalBordersRef = useRef<BorderGrid | null>(null);
  if (normalBordersRef.current === null) normalBordersRef.current = new BorderGrid();
  const altBordersRef = useRef<BorderGrid | null>(null);
  if (altBordersRef.current === null) altBordersRef.current = new BorderGrid();
  const borderCanvasRef = useRef<HTMLCanvasElement | null>(null);
  const borderMarkerRef = useRef<IMarker | null>(null);
  const borderMarkerLineRef = useRef(0);
  const borderThemeRef = useRef<BorderTheme | null>(null);
  const borderPaintedRef = useRef(false);

  // Late-joiner replay: Connected seeds the frames already on screen; they
  // render once the post-connect screen restore lands, then the stash is
  // cleared so resize-triggered refreshes never re-draw them.
  const pendingGraphicsRef = useRef<InlineImage[]>([]);
  const liveImagesRef = useRef<LiveImages | null>(null);
  if (liveImagesRef.current === null) liveImagesRef.current = new LiveImages();

  // Reconnect/backoff and heartbeat/stale-pong state live inside
  // TerminalConnection (QA-008).

  // Viewport over a pane this viewer does not size (see lib/viewport.ts).
  // On a phone, `zoomFontRef` is the committed zoom as a font size, or null
  // to fit the pane's width; `panRef` offsets the grid inside the view.
  const zoomFontRef = useRef<number | null>(null);
  const panRef = useRef<Point>({ x: 0, y: 0 });
  const connectedOnceRef = useRef<boolean>(false);
  const scheduleLayoutRef = useRef<() => void>(() => {});
  const rightDotsRef = useRef<HTMLDivElement>(null);
  const bottomDotsRef = useRef<HTMLDivElement>(null);

  // Set while applying a server-sent size, so `term.onResize` does not echo
  // it back (an echo can undo a newer resize from another client).
  const applyingServerSizeRef = useRef<boolean>(false);
  const warnedServerSizeRef = useRef(false);

  // Input modes the server says are on, in the order they were enabled.
  const inputModesRef = useRef<Set<string>>(new Set());
  const restoringModesRef = useRef(false);
  // Modes the last refresh re-applied: xterm.js may not hear their changes from
  // the output, so later messages about them are written to it too.
  const reappliedModesRef = useRef<Set<string>>(new Set());
  // Whether this socket's server takes the cell of a dropped file.
  const dropCellSupportedRef = useRef(false);
  // False until this socket's Connected frame has been handled.
  const greetedRef = useRef(false);
  // A warning to repeat after the refresh that would otherwise erase it.
  const droppedWarningRef = useRef('');

  // Pane upload (lib/pane-upload.ts): the controller lives in a ref across
  // renders/reconnects; its state drives the UploadSurface pill.
  const uploaderRef = useRef<PaneUploader | null>(null);
  const [uploadState, setUploadState] = useState<UploadUiState>({ phase: 'idle' });
  const [connected, setConnected] = useState(false);

  const accessRef = useRef<Access>('unknown');
  const [access, setAccessState] = useState<Access>('unknown');
  const [sessionName, setSessionName] = useState('');
  const sessionNameRef = useRef('');
  // The page's own title, kept from before the first session title.
  const pageTitleRef = useRef<string | null>(null);
  const setAccess = useCallback((next: Access) => {
    accessRef.current = next;
    setAccessState(next);
  }, []);

  // Everything that writes to the session goes through here.
  const sendWrite = useCallback((msg: ClientMessage) => {
    if (accessRef.current === 'readwrite') connectionRef.current?.send(msg);
  }, []);

  // A read-only viewer cannot resize the pane, so its grid stays at the
  // server's size.
  const fitsPane = useCallback(
    (): boolean => sendsResizeOnFit() && accessRef.current !== 'readonly',
    [],
  );

  // The mount effect's restoreFontAndFit, for the connection's callbacks.
  const restoreFontAndFitRef = useRef<() => void>(() => {});

  // Track user vars: Map<name, value>
  const userVarsRef = useRef<Map<string, string>>(new Map());

  // Track fontSize prop for use in handlers
  const fontSizeRef = useRef<number | undefined>(fontSize);

  // Latest callback props, updated every render (see the effect below).
  // The mount effect and `connect` below only run once (or on `wsUrl`
  // change) and must not close over the props from that one render, or a
  // later prop update (e.g. a new `onFocus`/`onRefit` from the parent)
  // would be silently ignored until the next full remount.
  const propsRef = useRef({
    onFocus,
    onZoomStep,
    onRefit,
    onSendInput,
    onThemeChange,
    onStatusChange,
    onHyperlinkAdded,
    onSelectionChanged,
    onUserVarChanged,
    onPointerShapeChanged,
    onSessionChange,
  });
  useEffect(() => {
    propsRef.current = {
      onFocus,
      onZoomStep,
      onRefit,
      onSendInput,
      onThemeChange,
      onStatusChange,
      onHyperlinkAdded,
      onSelectionChanged,
      onUserVarChanged,
      onPointerShapeChanged,
      onSessionChange,
    };
  });

  // Apply an OSC 22 pointer shape to the terminal host. An unknown name keeps
  // the current cursor (cursorForPointerShape returns null for those).
  const applyCursor = (shape: string | null): void => {
    const host = terminalRef.current;
    if (!host) return;
    const cursor = cursorForPointerShape(shape);
    if (cursor) host.style.cursor = cursor;
  };

  // Focus the terminal unless the user is typing in a field outside it.
  const focusTerminalIfIdle = (): void => {
    const active = document.activeElement;
    const inField = active?.matches('input, textarea, select, [contenteditable="true"]');
    if (inField && !terminalRef.current?.contains(active)) return;
    xtermRef.current?.focus();
  };

  const resyncTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const resyncSentAtRef = useRef(Number.NEGATIVE_INFINITY);
  // Ask the server for the screen. One request waiting covers later triggers.
  const requestResync = useCallback(() => {
    if (document.hidden) {
      refreshDueRef.current = true;
      return;
    }
    if (resyncTimerRef.current !== null) return;
    const wait = Math.max(RESYNC_DELAY_MS, resyncSentAtRef.current + RESYNC_INTERVAL_MS - Date.now());
    resyncTimerRef.current = setTimeout(() => {
      resyncTimerRef.current = null;
      if (document.hidden) {
        refreshDueRef.current = true;
        return;
      }
      resyncSentAtRef.current = Date.now();
      // Not sendWrite: a read-only viewer asks for the screen too.
      connectionRef.current?.send(createRefreshMessage());
    }, wait);
  }, []);

  // Drain the apply queue - called once per animation frame
  const flushWrites = useCallback(() => {
    rafIdRef.current = null;
    const term = xtermRef.current;
    const queue = writeQueueRef.current;
    if (!term || !queue) return;
    queue.drain(
      (data, done) => {
        if (writeTerm(term, data, done)) requestResync();
      },
      (item) => applyBorderItemRef.current(item),
    );
  }, [requestResync]);

  const forgetDropped = useCallback(() => {
    staleRef.current = false;
    refreshDueRef.current = false;
  }, []);

  // Drop the queued output and have the server send the screen instead.
  const dropQueuedOutput = useCallback((next: string) => {
    const dropped = writeQueueRef.current?.clear() ?? [];
    staleRef.current = true;
    // A reset among the dropped output turned the input modes off; the
    // refresh content restores the ones that are still on.
    if ([next, ...dropped.map((item) => (item.kind === 'write' && !item.restore ? item.data : ''))].some((data) => data.includes('\x1bc'))) {
      inputModesRef.current.clear();
    }
    const warning = dropped.find((item) => item.kind === 'write' && item.warning);
    if (warning?.kind === 'write') droppedWarningRef.current = warning.data;
    // The page's notices are not on the server's screen; keep them.
    for (const item of dropped) {
      if (item.kind === 'write' && item.notice && !item.warning) writeQueueRef.current?.push(item);
    }
    // Images of a dropped screen replay are drawn after the next one.
    const undrawn = dropped.flatMap((item) => (item.kind === 'write' && item.image ? [item.image] : []));
    pendingGraphicsRef.current = [...undrawn, ...pendingGraphicsRef.current];
    if (document.hidden) refreshDueRef.current = true;
    else connectionRef.current?.send(createRefreshMessage());
  }, []);

  // Queue a write (or a cell border update, after the writes already
  // queued) and schedule the flush that applies it.
  const queueWrite = useCallback((item: QueueItem) => {
    const restore = item.kind === 'write' && item.restore;
    const notice = item.kind === 'write' && item.notice;
    // Nothing applies to a screen that is missing output.
    if (staleRef.current && !restore && !notice) {
      if (item.kind === 'write' && item.data.includes('\x1bc')) inputModesRef.current.clear();
      return;
    }
    // One large write on an empty queue is bounded by the message size.
    const frame = item.kind === 'write' && item.frame;
    const queued = (frame ? writeQueueRef.current?.pendingFrameChars : writeQueueRef.current?.pendingChars) ?? 0;
    const limit = frame ? MAX_QUEUED_FRAME_CHARS : MAX_QUEUED_CHARS;
    if (item.kind === 'write' && !restore && !notice && queued > 0 && queued + item.data.length > limit) {
      dropQueuedOutput(item.data);
      return;
    }
    writeQueueRef.current?.push(item);
    if (!rafIdRef.current) {
      rafIdRef.current = requestAnimationFrame(flushWrites);
    }
  }, [flushWrites, dropQueuedOutput]);

  // Queue server output; consecutive writes coalesce into one per frame.
  const bufferWrite = useCallback((data: string) => {
    if (data.length > 0) queueWrite({ kind: 'write', data });
  }, [queueWrite]);

  // Notices of tries without a session, each shown once until one is had.
  const failureNoticesRef = useRef(new Set<string>());

  // The page's own messages take their turn behind the output already queued.
  const queueNotice = useCallback((data: string, warning = false) => {
    if (!greetedRef.current) {
      if (failureNoticesRef.current.has(data)) return;
      failureNoticesRef.current.add(data);
    }
    queueWrite({ kind: 'write', notice: true, warning, data });
  }, [queueWrite]);

  // Apply theme to terminal (using protobuf ThemeInfo)
  const applyTheme = (theme: { name: string; background?: { r: number; g: number; b: number }; foreground?: { r: number; g: number; b: number }; normal: { r: number; g: number; b: number }[]; bright: { r: number; g: number; b: number }[] }) => {
    if (!xtermRef.current) return;

    debugLog('Applying theme:', theme.name);

    const xtermTheme = themeToXtermOptions(theme as import('@/lib/protocol').ThemeInfo);

    // Update xterm.js theme
    xtermRef.current.options.theme = xtermTheme;
    borderThemeRef.current = theme as BorderTheme;

    const bgHex = xtermTheme.background || '#000000';

    // Update container background color
    if (containerRef.current) {
      containerRef.current.style.backgroundColor = bgHex;
    }

    // Notify parent component of background color change. Read from
    // propsRef (not the `onThemeChange` closure argument) since this
    // function is invoked from inside the memoized `connect` callback,
    // which must not need to be recreated every time the parent passes a
    // new callback instance.
    propsRef.current.onThemeChange?.(bgHex);
  };

  // Lazily build the upload controller; its `send` always targets the live
  // connection (a no-op while the socket is closed).
  const getUploader = useCallback((): PaneUploader => {
    if (!uploaderRef.current) {
      uploaderRef.current = new PaneUploader({
        send: sendWrite,
        onState: setUploadState,
        ping: () => connectionRef.current?.ping(),
        unackedBytes: () => connectionRef.current?.unackedBytes() ?? 0,
      });
    }
    return uploaderRef.current;
  }, [sendWrite]);

  useEffect(() => {
    if (!terminalRef.current) return;

    // If already initialized and terminal exists, don't reinitialize
    if (xtermRef.current) return;

    let term: XTerm;
    let fitAddon: FitAddon;

    // Handle React StrictMode double-invocation:
    // StrictMode: mount -> cleanup -> remount. Restore preserved terminal on remount.
    if (preservedTerminal && preservedFitAddon) {
      debugLog('Restoring preserved terminal (StrictMode remount)');
      term = preservedTerminal;
      fitAddon = preservedFitAddon;

      // Clear preserved refs now that we've restored
      preservedTerminal = null;
      preservedFitAddon = null;
    } else {
      // Fresh initialization
      const mobile = isMobile();
      const initialFontSize = fontSizeRef.current ?? getResponsiveFontSize();
      debugLog(`Terminal init: width=${window.innerWidth}, mobile=${mobile}, fontSize=${initialFontSize}`);

      // Initialize xterm.js
      term = new XTerm({
        cursorBlink: !mobile,
        fontSize: initialFontSize,
        fontFamily: "'Symbols Nerd Font', 'JetBrains Mono', 'Fira Code', 'ui-monospace', 'SFMono-Regular', 'Menlo', 'Monaco', 'Consolas', 'monospace'",
        rescaleOverlappingGlyphs: true,
        scrollback: mobile ? 500 : 1000,
        scrollOnUserInput: true,
        theme: {
          background: '#0a0a0a',
          foreground: '#e0e0e0',
          cursor: '#60a5fa',
          cursorAccent: '#0a0a0a',
          selectionBackground: '#3a3a3a',
          black: '#1a1a1a',
          red: '#f87171',
          green: '#4ade80',
          yellow: '#fbbf24',
          blue: '#60a5fa',
          magenta: '#c084fc',
          cyan: '#22d3ee',
          white: '#e0e0e0',
          brightBlack: '#888888',
          brightRed: '#fca5a5',
          brightGreen: '#86efac',
          brightYellow: '#fde047',
          brightBlue: '#93c5fd',
          brightMagenta: '#d8b4fe',
          brightCyan: '#67e8f9',
          brightWhite: '#f5f5f5',
        },
        allowProposedApi: true,
      });

      // Initialize addons
      fitAddon = new FitAddon();
      // Custom link handler to prevent reverse-tabnabbing attacks
      // Without noopener,noreferrer, malicious links could hijack the original tab
      const webLinksAddon = new WebLinksAddon((_event, uri) => {
        window.open(uri, '_blank', 'noopener,noreferrer');
      });
      const unicode11Addon = new Unicode11Addon();
      // Renders Sixel (DCS q) and iTerm2 (OSC 1337) inline images from the
      // raw output stream. Kitty (APC) graphics are not supported by this
      // addon — see README ("Graphics support").
      // The server answers size reports.
      const imageAddon = new ImageAddon({ enableSizeReports: false });

      term.loadAddon(fitAddon);
      term.loadAddon(webLinksAddon);
      term.loadAddon(unicode11Addon);
      term.loadAddon(imageAddon);
      suppressTerminalReplies(term.parser);
      ignoreServerIgnored(term.parser);
      endPendingWrapLikeTheServer(term);
      // Not from refresh content: a screen taken with margins on turns them on.
      watchServerOnly(term.parser, () => {
        if (!restoringModesRef.current) requestResync();
      });
      // The addon's version stays if the page's own cannot be registered.
      term.unicode.activeVersion = '11';
      applyServerWidths(term);

      // Wait for fonts to load before opening terminal
      if (document.fonts) {
        document.fonts.ready.then(() => {
          if (!terminalRef.current) return;
          term.open(terminalRef.current);

          // Try to load WebGL renderer for better performance
          try {
            const webglAddon = new WebglAddon();
            // Fired when the browser does not restore a lost context. Without
            // the addon xterm.js draws with DOM cells, which can differ in size.
            webglAddon.onContextLoss(() => {
              webglAddon.dispose();
              if (fitsPane()) fitAddon.fit();
              scheduleLayoutRef.current();
            });
            term.loadAddon(webglAddon);
            debugLog('WebGL renderer enabled');
          } catch (e) {
            console.warn('WebGL renderer failed, using default DOM renderer:', e);
          }

          // Fonts can finish loading after connect; a phone's grid must stay
          // at the pane's size.
          if (fitsPane()) fitAddon.fit();
        });
      } else {
        term.open(terminalRef.current);

        if (fitsPane()) fitAddon.fit();
      }
    }

    // Store refs (both fresh and restored paths)
    fitAddonRef.current = fitAddon;
    xtermRef.current = term;

    // Cell borders (lib/cell-border-grid.ts): the server names rows
    // relative to the viewport, so an update stores its rows at the
    // buffer's `baseY + row` once the bytes before it are applied. One
    // grid per xterm buffer; scrollback rows always belong to the normal
    // buffer. A snapshot follows a screen replacement and forgets the rest.
    const normalBorders = normalBordersRef.current;
    const altBorders = altBordersRef.current;
    if (!normalBorders || !altBorders) return;
    const activeBorders = (): BorderGrid => (term.buffer.active.type === 'alternate' ? altBorders : normalBorders);
    applyBorderItemRef.current = (item) => {
      const { update, snapshot } = item;
      if (snapshot) {
        normalBorders.clear();
        altBorders.clear();
        borderMarkerRef.current?.dispose();
        borderMarkerRef.current = null;
      }
      const buffer = term.buffer.active;
      const rows = term.rows;
      const cols = term.cols;
      const screen = update.rows.filter((r) => r.row >= 0);
      const history = update.rows.filter((r) => r.row < 0);
      if (history.length > 0) {
        normalBorders.update({ sets: update.sets, rows: history }, term.buffer.normal.baseY, rows, cols);
      }
      const target = buffer.type === 'alternate' ? altBorders : normalBorders;
      if (screen.length > 0) target.update({ sets: update.sets, rows: screen }, buffer.baseY, rows, cols);
      scheduleLayout();
    };

    // xterm evicts the oldest scrollback line one ring step at a time
    // once the buffer is full, and every remaining line moves up a buffer
    // row. A marker on a scrollback line follows that shift exactly (the
    // marker's `line` drops by the number evicted) and is re-anchored
    // before its own line is evicted; the shift only matters in the normal
    // buffer, the alternate one has no scrollback.
    const anchorBorderMarker = (): void => {
      borderMarkerRef.current?.dispose();
      const normal = term.buffer.normal;
      const target = normal.baseY > 0 ? normal.baseY - 1 : 0;
      const marker = term.registerMarker(target - (normal.baseY + normal.cursorY));
      borderMarkerRef.current = marker;
      borderMarkerLineRef.current = marker.line;
    };
    const syncBorderEviction = (): void => {
      if (term.buffer.active.type !== 'normal') return;
      const marker = borderMarkerRef.current;
      if (!marker || marker.isDisposed) {
        anchorBorderMarker();
        return;
      }
      const evicted = borderMarkerLineRef.current - marker.line;
      if (evicted > 0) normalBorders.trim(evicted);
      borderMarkerLineRef.current = marker.line;
      if (marker.line <= 0) anchorBorderMarker();
    };
    const onWriteParsed = term.onWriteParsed(() => syncBorderEviction());
    const onBufferChange = term.buffer.onBufferChange(() => scheduleLayout());
    const onTermScroll = term.onScroll(() => scheduleLayout());

    // Lay the grid out in the view: a phone zooms (font size) and pans the
    // full pane grid; everyone dot-fills the view's surplus beyond the grid.
    //
    // The font only changes on a real trigger (`fitPending`: connect, a new
    // grid size, a view resize, a zoom change), never from a render, so a
    // font change cannot feed back into another one. The fit is computed from
    // the font's measured advance, then checked once the renderer has laid
    // the grid out: xterm snaps cell widths to device pixels, so the grid can
    // overshoot and is stepped down a bounded number of times.
    let layoutRaf: number | null = null;
    let fitPending = true;
    let fitChecks = 0;
    const measureCanvas = typeof document !== 'undefined' ? document.createElement('canvas') : null;
    const advancePerFontPx = (): number | null => {
      const ctx = measureCanvas?.getContext('2d');
      if (!ctx) return null;
      ctx.font = `100px ${term.options.fontFamily ?? 'monospace'}`;
      const w = ctx.measureText('W').width / 100;
      return w > 0 ? w : null;
    };
    const layoutViewport = (): void => {
      const view = containerRef.current;
      const host = terminalRef.current;
      const screen = term.element?.querySelector('.xterm-screen') as HTMLElement | null;
      if (!view || !host || !screen || term.cols <= 0 || term.rows <= 0) return;
      const viewSize = { width: view.clientWidth, height: view.clientHeight };

      if (isMobile()) {
        const font = term.options.fontSize ?? 14;
        if (fitPending) {
          fitPending = false;
          fitChecks = 0;
          const ratio = advancePerFontPx();
          const target = zoomFontRef.current ?? (ratio ? fitWidthFontSize(viewSize.width, term.cols, ratio) : null);
          if (target !== null && Math.abs(target - font) > 0.01) {
            term.options.fontSize = target;
            return; // the render that follows lays out and checks the fit
          }
        }
        const content = { width: screen.offsetWidth, height: screen.offsetHeight };
        if (zoomFontRef.current === null && content.width > viewSize.width && font > MIN_ZOOM_FONT_SIZE && fitChecks < 6) {
          fitChecks += 1;
          term.options.fontSize = Math.max(MIN_ZOOM_FONT_SIZE, font * Math.min(0.97, viewSize.width / content.width));
          return;
        }
        panRef.current = clampPan(panRef.current, content, viewSize);
        host.style.position = 'absolute';
        host.style.left = '0';
        host.style.top = '0';
        host.style.width = `${content.width}px`;
        host.style.height = `${content.height}px`;
        host.style.transformOrigin = '0 0';
        host.style.transform = `translate(${panRef.current.x}px, ${panRef.current.y}px)`;
      } else {
        host.style.position = '';
        host.style.width = '';
        host.style.height = '';
        host.style.transform = '';
        panRef.current = { x: 0, y: 0 };
        // A read-only viewer cannot size the pane, so the font does the fitting.
        if (accessRef.current === 'readonly') {
          const font = term.options.fontSize ?? 14;
          const content = { width: screen.offsetWidth, height: screen.offsetHeight };
          const space = { width: viewSize.width - SCROLLBAR_RESERVE_PX, height: viewSize.height };
          if (fitPending) {
            fitPending = false;
            fitChecks = 0;
            const configured = fontSizeRef.current ?? getResponsiveFontSize();
            const target = fitViewFontSize(space, content, font, configured);
            if (Math.abs(target - font) > 0.01) {
              term.options.fontSize = target;
              return;
            }
          }
          const over = Math.min(space.width / content.width, space.height / content.height);
          if (over < 1 && font > MIN_ZOOM_FONT_SIZE && fitChecks < 6) {
            fitChecks += 1;
            term.options.fontSize = Math.max(MIN_ZOOM_FONT_SIZE, font * Math.min(0.97, over));
            return;
          }
        }
      }

      const viewRect = view.getBoundingClientRect();
      const screenRect = screen.getBoundingClientRect();
      const grid = {
        left: screenRect.left - viewRect.left,
        top: screenRect.top - viewRect.top,
        width: screenRect.width,
        height: screenRect.height,
      };
      const cellW = grid.width / term.cols;
      const cellH = grid.height / term.rows;
      const { right, bottom } = surplusStrips(grid, viewSize);
      const rightStrip =
        right && right.width - SCROLLBAR_RESERVE_PX >= cellW
          ? { ...right, width: right.width - SCROLLBAR_RESERVE_PX }
          : null;
      paintDots(rightDotsRef.current, rightStrip, grid, cellW, cellH);
      paintDots(bottomDotsRef.current, bottom && bottom.height >= cellH ? bottom : null, grid, cellW, cellH);
      paintBorderOverlay(grid, cellW, cellH);
    };
    // The cell borders of the visible viewport, on a canvas laid over the
    // grid. It rides the host's transform on a phone, so it pans and zooms
    // with the text.
    const paintBorderOverlay = (grid: Rect, cellW: number, cellH: number): void => {
      const canvas = borderCanvasRef.current;
      const ctx = canvas?.getContext('2d');
      if (!canvas || !ctx) return;
      canvas.style.left = `${grid.left}px`;
      canvas.style.top = `${grid.top}px`;
      canvas.style.width = `${grid.width}px`;
      canvas.style.height = `${grid.height}px`;
      canvas.style.transform = terminalRef.current?.style.transform ?? '';
      const dpr = window.devicePixelRatio || 1;
      const pixelWidth = Math.round(grid.width * dpr);
      const pixelHeight = Math.round(grid.height * dpr);
      if (canvas.width !== pixelWidth) canvas.width = pixelWidth;
      if (canvas.height !== pixelHeight) canvas.height = pixelHeight;
      const borders = activeBorders();
      if (borders.isEmpty) {
        if (borderPaintedRef.current) {
          ctx.clearRect(0, 0, pixelWidth, pixelHeight);
          borderPaintedRef.current = false;
        }
        return;
      }
      const buffer = term.buffer.active;
      drawCellBorders(
        borders,
        { viewportY: buffer.viewportY, rows: term.rows, cols: term.cols, cellW, cellH, dpr },
        borderThemeRef.current ?? DEFAULT_BORDER_THEME,
        {
          clear: () => ctx.clearRect(0, 0, pixelWidth, pixelHeight),
          fill: (x, y, w, h, fill, alpha) => {
            ctx.globalAlpha = alpha;
            ctx.fillStyle = fill;
            ctx.fillRect(x, y, w, h);
          },
        },
      );
      borderPaintedRef.current = true;
    };
    // `refit` marks a real trigger: recompute the phone's fit-width font.
    const scheduleLayout = (refit = false): void => {
      if (refit) fitPending = true;
      if (layoutRaf !== null) cancelAnimationFrame(layoutRaf);
      layoutRaf = requestAnimationFrame(() => {
        layoutRaf = null;
        layoutViewport();
      });
    };
    scheduleLayoutRef.current = () => scheduleLayout(true);
    const layoutOnRender = term.onRender(() => {
      if (layoutRaf === null) scheduleLayout();
    });
    const resizeObserver = typeof ResizeObserver !== 'undefined'
      ? new ResizeObserver(() => scheduleLayout(true))
      : null;
    if (containerRef.current) resizeObserver?.observe(containerRef.current);

    // Phone gestures over the grid: two fingers pinch-zoom (previewed with a
    // CSS scale, committed as a font size on release), one finger pans when
    // the grid overflows the view and otherwise scrolls the scrollback. A tap
    // is left alone so it still focuses the terminal.
    type Gesture =
      | { kind: 'pinch'; startPan: Point; startMid: Point; startDist: number; startFont: number; scale: number; mid: Point }
      | { kind: 'touch'; start: Point; last: Point; startPan: Point; dragging: boolean };
    let gesture: Gesture | null = null;
    const touchPoint = (t: Touch, viewRect: DOMRect): Point => ({
      x: t.clientX - viewRect.left,
      y: t.clientY - viewRect.top,
    });
    const handleTouchStart = (e: TouchEvent) => {
      const view = containerRef.current;
      if (!isMobile() || !view) return;
      const viewRect = view.getBoundingClientRect();
      if (e.touches.length === 2) {
        const a = touchPoint(e.touches[0], viewRect);
        const b = touchPoint(e.touches[1], viewRect);
        const mid = { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 };
        gesture = {
          kind: 'pinch',
          startPan: { ...panRef.current },
          startMid: mid,
          startDist: Math.max(1, Math.hypot(a.x - b.x, a.y - b.y)),
          startFont: term.options.fontSize ?? 14,
          scale: 1,
          mid,
        };
        e.preventDefault();
        e.stopPropagation();
      } else if (e.touches.length === 1) {
        const p = touchPoint(e.touches[0], viewRect);
        gesture = { kind: 'touch', start: p, last: p, startPan: { ...panRef.current }, dragging: false };
      }
    };
    const handleTouchMove = (e: TouchEvent) => {
      const view = containerRef.current;
      const host = terminalRef.current;
      if (!gesture || !view || !host) return;
      const viewRect = view.getBoundingClientRect();
      if (gesture.kind === 'pinch' && e.touches.length >= 2) {
        const a = touchPoint(e.touches[0], viewRect);
        const b = touchPoint(e.touches[1], viewRect);
        gesture.mid = { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 };
        const font = clamp(
          gesture.startFont * (Math.hypot(a.x - b.x, a.y - b.y) / gesture.startDist),
          MIN_ZOOM_FONT_SIZE,
          MAX_ZOOM_FONT_SIZE,
        );
        gesture.scale = font / gesture.startFont;
        const pan = pinchPan(gesture.startPan, gesture.startMid, gesture.mid, gesture.scale);
        host.style.transform = `translate(${pan.x}px, ${pan.y}px) scale(${gesture.scale})`;
        e.preventDefault();
        e.stopPropagation();
      } else if (gesture.kind === 'touch' && e.touches.length === 1) {
        const p = touchPoint(e.touches[0], viewRect);
        if (!gesture.dragging && Math.hypot(p.x - gesture.start.x, p.y - gesture.start.y) < 8) return;
        gesture.dragging = true;
        const content = { width: host.offsetWidth, height: host.offsetHeight };
        const overflowsY = content.height > view.clientHeight;
        const desired = { x: gesture.startPan.x + p.x - gesture.start.x, y: gesture.startPan.y + p.y - gesture.start.y };
        panRef.current = clampPan(desired, content, { width: view.clientWidth, height: view.clientHeight });
        host.style.transform = `translate(${panRef.current.x}px, ${panRef.current.y}px)`;
        if (!overflowsY && term.rows > 0) {
          const lines = Math.trunc((gesture.last.y - p.y) / (content.height / term.rows));
          if (lines !== 0) {
            term.scrollLines(lines);
            gesture.last = p;
          }
        } else {
          gesture.last = p;
        }
        e.preventDefault();
        e.stopPropagation();
      }
    };
    const handleTouchEnd = (e: TouchEvent) => {
      if (!gesture) return;
      if (gesture.kind === 'pinch') {
        if (e.touches.length >= 2) return;
        const font = gesture.startFont * gesture.scale;
        zoomFontRef.current = font;
        panRef.current = pinchPan(gesture.startPan, gesture.startMid, gesture.mid, gesture.scale);
        gesture = null;
        scheduleLayout(true);
        e.preventDefault();
        e.stopPropagation();
        return;
      }
      if (e.touches.length === 0) gesture = null;
    };
    const touchOpts: AddEventListenerOptions = { capture: true, passive: false };
    const gestureTarget = containerRef.current;
    gestureTarget?.addEventListener('touchstart', handleTouchStart, touchOpts);
    gestureTarget?.addEventListener('touchmove', handleTouchMove, touchOpts);
    gestureTarget?.addEventListener('touchend', handleTouchEnd, touchOpts);
    gestureTarget?.addEventListener('touchcancel', handleTouchEnd, touchOpts);

    // Expose refit function to parent. Reads props from propsRef (not the
    // destructured `onRefit` argument) so this mount-only effect doesn't
    // need `onRefit` in its dependency array.
    if (propsRef.current.onRefit) {
      propsRef.current.onRefit((opts) => {
        setTimeout(() => {
          // Use explicit fontSize prop if set, otherwise use responsive sizing
          const newFontSize = fontSizeRef.current ?? getResponsiveFontSize();
          debugLog(`Refit: current fontSize=${term.options.fontSize}, new=${newFontSize}`);
          debugLog(`Refit: before fit - cols=${term.cols}, rows=${term.rows}`);

          if (term.options.fontSize !== newFontSize) {
            term.options.fontSize = newFontSize;
          }

          const container = terminalRef.current;
          if (container) {
            debugLog(`Refit: container size - ${container.clientWidth}x${container.clientHeight}`);
          }

          // A phone keeps the grid at the pane's size unless asked to resize it.
          if (accessRef.current === 'readonly' || (!opts?.resizePane && !sendsResizeOnFit())) {
            term.refresh(0, term.rows - 1);
            scheduleLayout(true);
            return;
          }

          // Fit against the whole view, not the zoomed grid box.
          const host = terminalRef.current;
          if (host) {
            host.style.position = '';
            host.style.width = '';
            host.style.height = '';
            host.style.transform = '';
          }
          fitAddon.fit();
          const newCols = term.cols;
          const newRows = term.rows;
          debugLog(`Refit: after fit - cols=${newCols}, rows=${newRows}`);

          term.resize(newCols, newRows);
          term.refresh(0, newRows - 1);
          debugLog(`Refit: after explicit resize - cols=${term.cols}, rows=${term.rows}`);

          if (connectionRef.current?.isOpen()) {
            debugLog(`Refit: sending resize ${newCols}x${newRows}`);
            sendWrite(createResizeMessage(newCols, newRows));
          }
          if (!sendsResizeOnFit()) {
            // The pane now fits this screen at this font: keep it, unpanned.
            zoomFontRef.current = term.options.fontSize ?? newFontSize;
            panRef.current = { x: 0, y: 0 };
          }
          scheduleLayout(true);
        }, 50);
      });
    }

    propsRef.current.onZoomStep?.((delta) => {
      // zoomFontRef is ahead of the rendered size between two quick taps.
      const size = zoomFontRef.current ?? term.options.fontSize ?? 14;
      const next = clamp(size + delta, MIN_ZOOM_FONT_SIZE, MAX_ZOOM_FONT_SIZE);
      zoomFontRef.current = next;
      scheduleLayout(true);
      return next;
    });

    // Expose focus function to parent
    if (propsRef.current.onFocus) {
      propsRef.current.onFocus(() => {
        term.focus();
      });
    }

    // Expose sendInput function to parent for onscreen keyboard
    if (propsRef.current.onSendInput) {
      propsRef.current.onSendInput((data: string) => {
        // These keys bypass xterm.js, so follow its cursor key mode here.
        const cursorKey = term.modes.applicationCursorKeysMode ? /^\x1b\[([A-DHF])$/.exec(data) : null;
        sendWrite(createInputMessage(cursorKey ? `\x1bO${cursorKey[1]}` : data));
      });
    }

    // A phone's zoom is its font size, so a view leaving phone mode must get the
    // configured font back before the fit that sizes the shared pane. On a
    // phone an explicit size is left to the zoom.
    const restoreFontAndFit = (): void => {
      const desktop = sendsResizeOnFit();
      const fontSize = desktop
        ? fontSizeRef.current ?? getResponsiveFontSize()
        : fontSizeRef.current === undefined ? getResponsiveFontSize() : undefined;
      if (fontSize !== undefined && term.options.fontSize !== fontSize) term.options.fontSize = fontSize;
      if (fitsPane()) fitAddon.fit();
    };
    restoreFontAndFitRef.current = restoreFontAndFit;

    // Debounced resize handler for better performance
    let resizeTimeout: NodeJS.Timeout;
    const handleResize = () => {
      clearTimeout(resizeTimeout);
      resizeTimeout = setTimeout(() => {
        restoreFontAndFit();
        scheduleLayout(true);
      }, 100);
    };

    window.addEventListener('resize', handleResize);

    // Handle orientation change specifically for mobile
    const handleOrientationChange = () => {
      setTimeout(() => {
        restoreFontAndFit();
        scheduleLayout(true);
      }, 200);
    };

    window.addEventListener('orientationchange', handleOrientationChange);

    const handleVisibilityChange = () => {
      if (document.hidden || !refreshDueRef.current) return;
      refreshDueRef.current = false;
      // Not sendWrite: a read-only viewer asks for the screen too.
      connectionRef.current?.send(createRefreshMessage());
    };
    document.addEventListener('visibilitychange', handleVisibilityChange);

    // Terminal input goes through connectionRef so it works across reconnects.
    // Nothing typed is drawn here: only the server knows whether the tty echoes.
    term.parser.registerOscHandler(MODE_RESTORE_OSC, (data) => {
      restoringModesRef.current = data === '1';
      return true;
    });
    const onDataDisposable = term.onData((data) => {
      if (restoringModesRef.current && (data === '\x1b[I' || data === '\x1b[O')) return;
      if (isColorReply(data)) return;
      sendWrite(createInputMessage(applyArmedModifiers(data)));
    });

    // Handle terminal resize - goes through connectionRef so it works across reconnects
    const onResizeDisposable = term.onResize(({ cols, rows }) => {
      scheduleLayout(true);
      if (applyingServerSizeRef.current || !sendsResizeOnFit()) return;
      if (connectionRef.current?.isOpen()) {
        debugLog(`Client resized to: ${cols}x${rows}`);
        sendWrite(createResizeMessage(cols, rows));
      }
    });

    // Mouse reports in the non-SGR encodings are bytes, not text.
    const onBinaryDisposable = term.onBinary((data) => {
      sendWrite(createInputBytesMessage(Uint8Array.from(data, (c) => c.charCodeAt(0))));
    });

    // A reset from the program (RIS) turns every mode off.
    term.parser.registerEscHandler({ final: 'c' }, () => {
      // A reset inside refresh content is part of the restore.
      if (!restoringModesRef.current) inputModesRef.current.clear();
      // xterm.js keeps CSI 20 h through a reset; the server's terminal ends it,
      // and sends it with a screen only while the mode is on.
      term.options.convertEol = false;
      // xterm.js drops both buffers on a reset without disposing their
      // markers, so it keeps every OSC 8 link on them. A marker removes itself
      // from the list, hence the copy.
      for (const marker of [...term.markers]) marker.dispose();
      return false;
    });

    // Reference to the terminal DOM element for event handlers
    const termElement = terminalRef.current;

    // Every paste goes to the server as PasteInput: the server brackets it and
    // strips the characters that could end the bracket early. Capture phase,
    // because xterm's textarea handler stops the event and sends the text
    // itself, unsanitized.
    // Without the access and the socket the uploader would wait for ever.
    const uploadFile = (file: File, cell?: DropCell): void => {
      if (accessRef.current !== 'readwrite' || !connectionRef.current?.isOpen()) return;
      getUploader().start(toUploadFile(file), cell);
    };
    // The cell of the pane's screen under a drop. A view scrolled into history
    // shows other lines there, so it has none.
    const dropCellAt = (e: DragEvent): DropCell | undefined => {
      const buffer = term.buffer.active;
      if (!dropCellSupportedRef.current || buffer.viewportY !== buffer.baseY) return;
      const rect = term.element?.querySelector('.xterm-screen')?.getBoundingClientRect();
      if (!rect?.width || !rect.height) return;
      return {
        col: clamp(Math.floor(((e.clientX - rect.left) * term.cols) / rect.width) + 1, 1, term.cols),
        row: clamp(Math.floor(((e.clientY - rect.top) * term.rows) / rect.height) + 1, 1, term.rows),
      };
    };
    const handlePaste = (e: ClipboardEvent) => {
      const text = e.clipboardData?.getData('text');
      if (!text) {
        const file = e.clipboardData?.files?.[0];
        if (!file) return;
        e.preventDefault();
        e.stopPropagation();
        uploadFile(file);
        return;
      }
      e.preventDefault();
      e.stopPropagation();
      // Enter is CR; xterm normalizes pasted line endings the same way.
      const content = text.replace(/\r?\n/g, '\r');
      const bytes = new TextEncoder().encode(content).length;
      if (bytes > MAX_PASTE_BYTES) {
        // Not split: the server brackets each message, so the program would
        // see several pastes and could run the lines between them.
        if (accessRef.current === 'readwrite') {
          queueNotice(`\r\n\x1b[1;31mPaste not sent: ${bytes} bytes, the limit is ${MAX_PASTE_BYTES}\x1b[0m\r\n`);
        }
        return;
      }
      sendWrite(createPasteMessage(content));
      term.scrollToBottom();
    };
    termElement?.addEventListener('paste', handlePaste, true);

    // A file dropped anywhere on the page would otherwise replace the session
    // with the file; one dropped on the terminal is uploaded.
    const shell = containerRef.current;
    const hasFiles = (e: DragEvent): boolean => e.dataTransfer?.types.includes('Files') ?? false;
    const handleDragOver = (e: DragEvent) => {
      if (hasFiles(e)) e.preventDefault();
    };
    const handleDrop = (e: DragEvent) => {
      if (!hasFiles(e)) return;
      e.preventDefault();
      const file = e.dataTransfer?.files[0];
      if (file && shell?.contains(e.target as Node)) uploadFile(file, dropCellAt(e));
    };
    window.addEventListener('dragover', handleDragOver);
    window.addEventListener('drop', handleDrop);

    // Cleanup function
    // Note: In StrictMode, React unmounts then immediately remounts.
    // We preserve the terminal to restore it on remount, then dispose after a delay if not restored.
    return () => {
      clearTimeout(resizeTimeout);
      if (resyncTimerRef.current !== null) clearTimeout(resyncTimerRef.current);
      resyncTimerRef.current = null;
      window.removeEventListener('resize', handleResize);
      window.removeEventListener('orientationchange', handleOrientationChange);
      document.removeEventListener('visibilitychange', handleVisibilityChange);
      termElement?.removeEventListener('paste', handlePaste, true);
      window.removeEventListener('dragover', handleDragOver);
      window.removeEventListener('drop', handleDrop);
      onDataDisposable.dispose();
      onBinaryDisposable.dispose();
      onResizeDisposable.dispose();
      layoutOnRender.dispose();
      resizeObserver?.disconnect();
      if (layoutRaf !== null) cancelAnimationFrame(layoutRaf);
      gestureTarget?.removeEventListener('touchstart', handleTouchStart, touchOpts);
      gestureTarget?.removeEventListener('touchmove', handleTouchMove, touchOpts);
      gestureTarget?.removeEventListener('touchend', handleTouchEnd, touchOpts);
      gestureTarget?.removeEventListener('touchcancel', handleTouchEnd, touchOpts);

      // Cancel any pending RAF write flush
      if (rafIdRef.current) {
        cancelAnimationFrame(rafIdRef.current);
        rafIdRef.current = null;
      }
      // Apply what is still queued before cleanup: cell borders after
      // the writes before them.
      writeQueueRef.current?.drain(
        (data, done) => {
          writeTerm(term, data);
          done();
        },
        (item) => applyBorderItemRef.current(item),
      );
      onWriteParsed.dispose();
      onBufferChange.dispose();
      onTermScroll.dispose();
      borderMarkerRef.current?.dispose();
      borderMarkerRef.current = null;

      // Preserve terminal for potential StrictMode remount
      preservedTerminal = term;
      preservedFitAddon = fitAddon;

      // Delay disposal to allow StrictMode remount to restore the terminal
      // If restored, preservedTerminal will be null and we skip disposal
      setTimeout(() => {
        if (preservedTerminal === term) {
          // Not restored - this is a real unmount, dispose everything
          debugLog('Real unmount - disposing terminal');
          term.dispose();
          connectionRef.current?.dispose();
          connectionRef.current = null;
          preservedTerminal = null;
          preservedFitAddon = null;
        }
      }, 100);

      xtermRef.current = null;
      fitAddonRef.current = null;
    };
  }, [fitsPane, sendWrite, requestResync, queueNotice, getUploader]);

  const connect = useCallback(() => {
    if (!xtermRef.current) return;

    // Replace the live connection when the URL or key changed; otherwise
    // reuse it.
    if (connectionRef.current && (connectionRef.current.getUrl() !== wsUrl || dialedKeyRef.current !== apiKey)) {
      connectionRef.current.dispose();
      connectionRef.current = null;
      uploaderRef.current?.connectionLost();
    }

    if (!connectionRef.current) {
      // A replaced connection's socket closes after its successor exists;
      // its status and banner must not land on the new one.
      const superseded = (): boolean => connectionRef.current !== null && connectionRef.current !== connection;
      dialedKeyRef.current = apiKey;
      const connection: TerminalConnection = new TerminalConnection(wsUrl, {
        onStatus: (newStatus) => {
          if (superseded()) return;
          propsRef.current.onStatusChange?.(newStatus);
          setConnected(newStatus === 'connected');
          if (newStatus !== 'connected') {
            setAccess('unknown');
            greetedRef.current = false;
            dropCellSupportedRef.current = false;
            droppedWarningRef.current = '';
          }
          // 'connecting' too: replacing a socket reports no close of the old one.
          if (newStatus !== 'connected') uploaderRef.current?.connectionLost();
        },
        onRetryingChange,
        onConnectionClosed: () => {
          if (superseded()) return;
          queueNotice('\r\n\x1b[1;33mDisconnected from server\x1b[0m\r\n');
        },
        onConnectionError: () => {
          if (superseded()) return;
          queueNotice('\r\n\x1b[1;31mConnection error\x1b[0m\r\n');
        },
        onDecodeError: (reason) => {
          const warning = `\r\n\x1b[1;33mWarning: a server message was dropped (${reason})\x1b[0m\r\n`;
          queueNotice(warning, true);
          // The dropped message may have been the awaited refresh. One not yet
          // asked for is still due.
          if (!refreshDueRef.current) forgetDropped();
          // Without Connected nothing else would ask for the screen.
          const connection = connectionRef.current;
          const term = xtermRef.current;
          if (greetedRef.current || !term || !connection?.isOpen()) return;
          greetedRef.current = true;
          droppedWarningRef.current = warning;
          // The dropped frame may have been Connected; the server still
          // refuses a read-only socket's writes itself.
          setAccess('readwrite');
          if (sendsResizeOnFit()) sendWrite(createResizeMessage(term.cols, term.rows));
          connection.send(createRefreshMessage());
        },
        onInvalidUrl: (url) => {
          queueNotice(`\r\n\x1b[1;31mInvalid WebSocket URL: ${url}\x1b[0m\r\n`);
        },
        onOpen: () => {
          // Fit terminal to container (a phone takes the pane's size instead)
          // A read-only session before this one left a smaller font.
          if (fitsPane()) restoreFontAndFitRef.current();
          // Note: resize and refresh are sent after receiving 'connected' message
        },
        onOutput: (data) => {
          if (!xtermRef.current) return;
          // Use RAF-batched write for better performance
          if (liveImagesRef.current?.sawOutput(data)) requestResync();
          bufferWrite(data);
        },
        onInlineImage: (frame) => {
          const term = xtermRef.current;
          if (!term) return;
          // Re-materialize the frame as the iTerm2 sequence the ImageAddon
          // already decodes; chained through bufferWrite's queue so the
          // sequence lands in stream order after the pane's own bytes.
          if (liveImagesRef.current?.claimFrame()) return;
          const seq = frameSequence(term, frame);
          if (seq) queueWrite({ kind: 'write', frame: true, data: seq });
        },
        onConnected: (connected) => {
          const term = xtermRef.current;
          if (!term) return;

          greetedRef.current = true;
          failureNoticesRef.current.clear();
          const initialScreenLength = connected.initialScreen?.length || 0;
          debugLog(`Session ID: ${connected.sessionId}`);
          debugLog(`Server initial size: ${connected.cols}x${connected.rows}, Client size: ${term.cols}x${term.rows}`);
          debugLog(`Initial screen provided: ${!!connected.initialScreen}, length: ${initialScreenLength}`);

          // Guard against oversized initial screens
          if (initialScreenLength > MAX_SNAPSHOT_SIZE) {
            console.error(`Initial screen too large (${initialScreenLength} bytes), skipping`);
          }

          setAccess(connected.readonly ? 'readonly' : 'readwrite');
          dropCellSupportedRef.current = connected.dropCellSupported === true;
          sessionNameRef.current = connected.sessionId;
          setSessionName(connected.sessionId);
          propsRef.current.onSessionChange?.(connected.sessionId);

          // Apply theme if provided
          if (connected.theme) {
            applyTheme(connected.theme);
          }

          // The server sends the session's title after Connected, if it has one.
          if (pageTitleRef.current !== null) document.title = pageTitleRef.current;

          // Apply the OSC 22 pointer shape the session already carries
          applyCursor(connected.pointerShape ?? null);

          liveImagesRef.current?.reset();
          // Stash the late-joiner graphic replay for the screen restore
          pendingGraphicsRef.current = connected.graphics;

          // A fresh connection starts fit-to-width and unpanned on a phone.
          connectedOnceRef.current = true;
          zoomFontRef.current = null;
          panRef.current = { x: 0, y: 0 };
          scheduleLayoutRef.current();

          // Reset on a fresh connection. In the output stream, because xterm
          // may still hold unparsed output that term.reset() would not drop;
          // CAN ends a sequence that output cut off.
          writeQueueRef.current?.clear();
          forgetDropped();
          writeTerm(term, `\x18${RESTORE_BEGIN}${SCREEN_RESET}${RESTORE_END}`);
          normalBordersRef.current?.clear();
          altBordersRef.current?.clear();

          // Reset mode tracking for new session
          inputModesRef.current = new Set();
          reappliedModesRef.current = new Set();
          // Clear tracked user vars for new session
          userVarsRef.current.clear();

          // Send our size to server (desktop only), then request a fresh snapshot
          if (connectionRef.current?.isOpen()) {
            if (fitsPane()) {
              restoreFontAndFitRef.current();
              const cols = term.cols;
              const rows = term.rows;
              debugLog(`Sending resize after connect: ${cols}x${rows}`);
              sendWrite(createResizeMessage(cols, rows));
            } else {
              applyServerSize(term, connected.cols, connected.rows, applyingServerSizeRef, warnedServerSizeRef);
            }
            // xterm exposes no paint pass between cell backgrounds and glyphs.
            // Do not declare borders or register a handler for border frames.
            // Request fresh snapshot
            debugLog('Requesting refresh after connect');
            connectionRef.current.send(createRefreshMessage());
          }
          focusTerminalIfIdle();
        },
        onServerResize: (resize) => {
          const term = xtermRef.current;
          if (!term) return;
          if (!applyServerSize(term, resize.cols, resize.rows, applyingServerSizeRef, warnedServerSizeRef)) return;
          debugLog(`Terminal resized: ${resize.cols}x${resize.rows}`);
          if (connectionRef.current?.isOpen()) {
            debugLog('Requesting screen refresh after resize');
            connectionRef.current.send(createRefreshMessage());
          }
        },
        onRefresh: (refresh) => {
          const term = xtermRef.current;
          if (!term) return;

          const snapshotLength = refresh.screenContent?.length || 0;
          debugLog(`Refresh response received: ${refresh.cols}x${refresh.rows}`);
          debugLog('=== CLIENT REFRESH DEBUG ===');
          debugLog(`Client terminal size: ${term.cols}x${term.rows}`);
          debugLog(`Server snapshot size: ${refresh.cols}x${refresh.rows}`);
          debugLog(`Snapshot length: ${snapshotLength} bytes`);
          debugLog('============================');

          forgetDropped();
          // Guard against oversized snapshots that could freeze the UI
          if (snapshotLength > MAX_SNAPSHOT_SIZE) {
            console.error(`Snapshot too large (${snapshotLength} bytes), rejecting to prevent UI freeze`);
            writeTerm(term, '\r\n\x1b[1;33mWarning: Screen snapshot too large, display may be incomplete\x1b[0m\r\n');
            return;
          }

          // The snapshot covers everything still queued.
          const unwritten = writeQueueRef.current?.clear() ?? [];
          const warning = unwritten.find((item) => item.kind === 'write' && item.warning);
          if (warning?.kind === 'write') droppedWarningRef.current = warning.data;
          const undrawn = unwritten.flatMap((item) => (item.kind === 'write' && item.image ? [item.image] : []));
          pendingGraphicsRef.current = [...undrawn, ...pendingGraphicsRef.current];
          // The snapshot is laid out for the server's grid; match it first.
          applyServerSize(term, refresh.cols, refresh.rows, applyingServerSizeRef, warnedServerSizeRef);
          liveImagesRef.current?.screenReset();
          // Write fresh content - the snapshot should include cursor positioning
          // The screen content goes through the ordered queue: the server
          // follows the refresh with the border snapshot, which must apply
          // once xterm laid the screen out.
          // The content may restore modes itself, so it sits inside the same
          // bracket as this page's own list, which only older servers need.
          // The reset is part of the stream, so it lands after the output
          // already queued; CAN ends a sequence that output cut off.
          queueWrite({ kind: 'write', restore: true, data: `\x18${RESTORE_BEGIN}${SCREEN_RESET}` });
          if (refresh.screenContent && snapshotLength > 0) {
            const content = sharedDecoder.decode(refresh.screenContent);
            // The page's list can be another pane's: the reply shows the pane
            // of a switch whose reset its cut dropped.
            if (content.startsWith(SERVER_RESTORES_MODES)) inputModesRef.current.clear();
            queueWrite({ kind: 'write', restore: true, data: content });
            // So does content with the keyboard state (CSI > 4 ;), which screen
            // text cannot contain.
            if (content.includes('\x1b[>4;')) inputModesRef.current.clear();
          }
          reappliedModesRef.current = new Set(inputModesRef.current);
          const modes = [...inputModesRef.current].map((mode) => INPUT_MODE_SEQUENCES[mode]).join('');
          queueWrite({ kind: 'write', restore: true, data: `${modes}${RESTORE_END}` });
          // Late-joiner graphic replay renders after the screen restore (it
          // resets the terminal); one render only, then the stash clears so
          // resize-triggered refreshes never re-draw the frames.
          const pending = pendingGraphicsRef.current;
          pendingGraphicsRef.current = [];
          for (const frame of pending) {
            const seq = frameSequence(term, frame);
            if (seq) queueWrite({ kind: 'write', restore: true, image: frame, data: seq });
          }
          for (const item of unwritten) {
            if (item.kind === 'write' && item.notice && !item.warning) queueWrite(item);
          }
          if (droppedWarningRef.current) {
            queueWrite({ kind: 'write', warning: true, data: droppedWarningRef.current });
            droppedWarningRef.current = '';
          }
          // Scroll to bottom to ensure cursor is visible
          term.scrollToBottom();
          focusTerminalIfIdle();
        },
        onTitle: (title) => {
          if (!xtermRef.current) return;
          pageTitleRef.current ??= document.title;
          document.title = title.title ? `${title.title} - Terminal Streaming` : pageTitleRef.current;
          debugLog(`Title changed: ${title.title}`);
        },
        onPaneProcessState: ({ paneId }) => {
          // A mirror that follows the active pane moves without a new
          // Connected. Only a `pane-N` name names the pane itself.
          if (!sessionNameRef.current.startsWith('pane-')) return;
          const name = `pane-${paneId.replace('%', '')}`;
          if (name === sessionNameRef.current) return;
          sessionNameRef.current = name;
          setSessionName(name);
          propsRef.current.onSessionChange?.(name);
        },
        onServerError: (message, code) => {
          const term = xtermRef.current;
          if (!term) return;
          if (code === 'read_only') {
            setAccess('readonly');
            scheduleLayoutRef.current();
          }
          console.error('Server error:', message);
          queueNotice(`\r\n\x1b[1;31mError: ${message}\x1b[0m\r\n`);
        },
        onShutdown: (reason, kind) => {
          if (kind === 'session-ended') {
            queueNotice(`\r\n\x1b[1;31mSession ended: ${reason}\x1b[0m\r\n`);
          } else if (kind === 'idle-timeout') {
            queueNotice('\r\n\x1b[1;33mSession timed out due to inactivity\x1b[0m\r\n');
          } else {
            queueNotice(`\r\n\x1b[1;33mServer: ${reason}\x1b[0m\r\n`);
          }
        },
        onModeChanged: (mode, enabled) => {
          if (!xtermRef.current) return;
          debugLog(`Mode changed: ${mode} = ${enabled}`);
          if (Object.hasOwn(INPUT_MODE_SEQUENCES, mode)) {
            // One tracking slot, as in xterm.js: a new mode replaces it and a
            // reset of any of them empties it.
            if (MOUSE_TRACKING_MODES.includes(mode)) {
              for (const other of MOUSE_TRACKING_MODES) inputModesRef.current.delete(other);
            }
            inputModesRef.current.delete(mode);
            if (enabled) inputModesRef.current.add(mode);
            if (reappliedModesRef.current.has(mode)) {
              const sequence = enabled ? INPUT_MODE_SEQUENCES[mode] : modeResetSequence(mode);
              queueWrite({ kind: 'write', data: `${RESTORE_BEGIN}${sequence}${RESTORE_END}` });
            }
          }
        },
        onHyperlinkAdded: (link) => {
          if (!xtermRef.current) return;
          propsRef.current.onHyperlinkAdded?.(link.url, link.row, link.col, link.id);
        },
        onUserVarChanged: (uv) => {
          if (!xtermRef.current) return;
          if (uv.value === '') {
            userVarsRef.current.delete(uv.name);
          } else {
            userVarsRef.current.set(uv.name, uv.value);
          }
          propsRef.current.onUserVarChanged?.(uv.name, uv.value, uv.oldValue);
        },
        onSelectionChanged: (sel) => {
          const term = xtermRef.current;
          if (!term) return;

          if (sel.cleared) {
            term.clearSelection();
          } else if (
            sel.startCol !== undefined &&
            sel.startRow !== undefined &&
            sel.endCol !== undefined &&
            sel.endRow !== undefined
          ) {
            // The server counts rows from the top of the screen, xterm.js
            // from the top of its scrollback.
            const top = term.buffer.active.baseY;
            if (sel.mode === 'line') {
              term.selectLines(top + sel.startRow, top + sel.endRow);
            } else {
              // Compute character-span length for select()
              const cols = term.cols;
              let length: number;
              if (sel.startRow === sel.endRow) {
                length = sel.endCol - sel.startCol;
              } else {
                length = (cols - sel.startCol)
                  + (sel.endRow - sel.startRow - 1) * cols
                  + sel.endCol;
              }
              if (length > 0) {
                term.select(sel.startCol, top + sel.startRow, length);
              }
            }
          }

          // No clipboard write: the event may come from any other viewer.
          propsRef.current.onSelectionChanged?.(sel.text, sel.cleared);
        },
        onPointerShapeChanged: (shape) => {
          applyCursor(shape);
        },
        onPong: () => {
          uploaderRef.current?.handlePong();
        },
        onUploadStarted: (started) => {
          uploaderRef.current?.handleStarted(started.uploadId);
        },
        onUploadFinished: (finished) => {
          uploaderRef.current?.handleFinished(finished);
        },
      }, apiKey);
      connectionRef.current = connection;
    }

    // Asked for by the user (or a new URL): report its failure again.
    failureNoticesRef.current.clear();
    connectionRef.current.connect();
  }, [wsUrl, apiKey, onRetryingChange, bufferWrite, queueWrite, queueNotice, forgetDropped, setAccess, sendWrite, fitsPane, requestResync]);

  const disconnect = useCallback(() => {
    connectionRef.current?.dispose();
    connectionRef.current = null;
  }, []);

  // Expose control functions to parent
  useEffect(() => {
    const cancelRetry = () => connectionRef.current?.cancelRetry();
    onConnectControl?.({ connect, disconnect, cancelRetry });
  }, [connect, disconnect, onConnectControl]);

  // Update font size when prop changes
  useEffect(() => {
    fontSizeRef.current = fontSize;
    const term = xtermRef.current;
    const fitAddon = fitAddonRef.current;
    if (term && fitAddon && fontSize !== undefined) {
      debugLog(`Font size changed to ${fontSize}px`);
      if (!sendsResizeOnFit()) {
        // On a phone the font is the zoom; before the first connect it only
        // sets the base size a deliberate Fit uses.
        if (connectedOnceRef.current) {
          zoomFontRef.current = fontSize;
          scheduleLayoutRef.current();
        }
        return;
      }
      term.options.fontSize = fontSize;
      if (fitsPane()) {
        fitAddon.fit();
        sendWrite(createResizeMessage(term.cols, term.rows));
      } else {
        scheduleLayoutRef.current(); // caps it at what fits
      }
    }
  }, [fontSize, fitsPane, sendWrite]);

  useEffect(() => {
    // Connect on mount, and again when the URL (and so `connect`) changes.
    const timer = setTimeout(connect, 500);
    return () => {
      clearTimeout(timer);
      // Stop reconnecting and quiet the heartbeat, but leave any open
      // socket alive: StrictMode remounts restore it (the connection is
      // disposed with the terminal on real unmount instead).
      connectionRef.current?.cancelRetry();
      connectionRef.current?.stopHeartbeat();
    };
  }, [connect]);

  // Handle click/touch to focus terminal (needed for mobile keyboard)
  const handleTerminalClick = () => {
    if (xtermRef.current) {
      xtermRef.current.focus();
    }
  };

  return (
    <div ref={containerRef} className="terminal-shell" onClick={handleTerminalClick}>
      <div ref={terminalRef} className="flex-1 terminal-scrollbar" />
      {(!connected || access === 'unknown') && (
        <div className="terminal-offline" role="status">Not connected: input is ignored</div>
      )}
      {connected && access === 'readonly' && (
        <div className="terminal-readonly" role="status">Read-only{sessionName && `: ${sessionName}`}</div>
      )}
      <canvas ref={borderCanvasRef} className="terminal-border-overlay" aria-hidden="true" />
      <UploadSurface
        state={uploadState}
        enabled={connected && access !== 'unknown'}
        readOnly={access === 'readonly'}
        onPickFile={(file) => getUploader().start(file)}
        onAbort={() => getUploader().abort()}
        onDismiss={() => getUploader().dismiss()}
      />
      <div ref={rightDotsRef} className="terminal-dead-space" aria-hidden="true" />
      <div ref={bottomDotsRef} className="terminal-dead-space" aria-hidden="true" />
    </div>
  );
}
