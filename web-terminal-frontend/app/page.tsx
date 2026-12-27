'use client';

import { useState, useEffect, useRef } from 'react';
import dynamic from 'next/dynamic';
import type { ConnectionStatus } from '@/types/terminal';
import { OnscreenKeyboard } from '@/components/OnscreenKeyboard';
import { MAX_ZOOM_FONT_SIZE, MIN_ZOOM_FONT_SIZE } from '@/lib/viewport';
import { serverOf, splitApiKey, withPageParams } from '@/lib/ws-url';

// Load Terminal component only on client side to avoid SSR issues with xterm.js
const Terminal = dynamic(() => import('@/components/Terminal'), {
  ssr: false,
  loading: () => (
    <div className="flex items-center justify-center h-full">
      <div className="text-terminal-muted">Loading terminal...</div>
    </div>
  ),
});

// Detect if we're on a mobile/touch device
const isMobileDevice = (): boolean => {
  if (typeof window === 'undefined') return false;
  return window.innerWidth < 640 || /Android|webOS|iPhone|iPad|iPod|BlackBerry|IEMobile|Opera Mini/i.test(navigator.userAgent);
};

// localStorage keys for persisting UI state
const STORAGE_KEY_SHOW_CONTROLS = 'par-term-show-controls';
const STORAGE_KEY_SHOW_KEYBOARD = 'par-term-show-keyboard';
const STORAGE_KEY_FONT_SIZE = 'par-term-font-size';

// Font size constraints
const MIN_FONT_SIZE = 8;
const MAX_FONT_SIZE = 32;
const DEFAULT_FONT_SIZE = 14;

// localStorage throws when the browser blocks site data (the getter too) or
// the quota is used up. Only the remembered settings may be lost to that.
const readStored = (key: string): string | null => {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
};

const writeStored = (key: string, value: string): void => {
  try {
    localStorage.setItem(key, value);
  } catch {
    // Not remembered.
  }
};

// Helper to safely read from localStorage
const getStoredBoolean = (key: string, defaultValue: boolean): boolean => {
  if (typeof window === 'undefined') return defaultValue;
  const stored = readStored(key);
  if (stored === null) return defaultValue;
  return stored === 'true';
};

// Helper to safely read number from localStorage
const getStoredNumber = (key: string, defaultValue: number, min: number, max: number): number => {
  if (typeof window === 'undefined') return defaultValue;
  const stored = readStored(key);
  if (stored === null) return defaultValue;
  const num = parseInt(stored, 10);
  if (isNaN(num)) return defaultValue;
  return Math.max(min, Math.min(max, num));
};

// Status indicator style table. Module-level so the `StatusIndicator`
// component below can be declared outside any parent component (required by
// react-hooks/component-declaration — components defined inside another
// component are re-created every render and reset their own state).
const STATUS_CONFIG: Record<ConnectionStatus, { color: string; text: string; pulse: boolean }> = {
  disconnected: { color: 'bg-gray-500', text: 'Disconnected', pulse: false },
  connecting: { color: 'bg-yellow-500', text: 'Connecting...', pulse: true },
  connected: { color: 'bg-green-500', text: 'Connected', pulse: false },
  error: { color: 'bg-red-500', text: 'Error', pulse: false },
};

// Small status dot + optional label. Declared at module scope so React sees a
// stable component identity across renders.
function StatusIndicator({
  status,
  showText = true,
  className = '',
}: {
  status: ConnectionStatus;
  showText?: boolean;
  className?: string;
}) {
  const currentStatus = STATUS_CONFIG[status];
  return (
    <div className={`flex items-center gap-1.5 ${className}`}>
      <div className="status-indicator">
        {currentStatus.pulse && (
          <span className={`status-indicator-ping ${currentStatus.color}`} />
        )}
        <span className={`status-indicator-dot ${currentStatus.color}`} />
      </div>
      {showText && (
        <span className="text-xs font-medium text-terminal-text">
          {currentStatus.text}
        </span>
      )}
    </div>
  );
}

export default function Home() {
  // Auto-detect WebSocket URL based on current location
  const getDefaultWsUrl = () => {
    let baseUrl: string;
    // In development mode, use localhost:8099/ws
    if (process.env.NODE_ENV === 'development') {
      baseUrl = 'ws://localhost:8099/ws';
    } else if (typeof window !== 'undefined') {
      const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
      const host = window.location.host;
      // If loaded from HTTP server, use /ws endpoint
      if (host && host !== '') {
        baseUrl = `${protocol}//${host}/ws`;
      } else {
        baseUrl = 'ws://localhost:8099/ws';
      }
    } else {
      baseUrl = 'ws://localhost:8099/ws';
    }

    return typeof window === 'undefined' ? baseUrl : withPageParams(baseUrl, window.location.search);
  };

  // The API key is never part of the URL held here or shown: it is kept by the
  // server it came with and added when dialing.
  const [initial] = useState(() => splitApiKey(getDefaultWsUrl()));
  const apiKeysRef = useRef(new Map([[serverOf(initial.url), initial.apiKey ?? '']]));
  const [target, setTarget] = useState({ url: initial.url, apiKey: initial.apiKey ?? undefined });
  // The URL box is applied on Enter or Reconnect, never per keystroke.
  const [urlDraft, setUrlDraft] = useState(initial.url);

  // Move a key in the box to the store, and return the URL without it.
  const takeKey = (draft: string): string => {
    const { url, apiKey } = splitApiKey(draft);
    if (apiKey === null) return draft;
    apiKeysRef.current.set(serverOf(url), apiKey);
    setUrlDraft(url);
    return url;
  };

  // Dial what the box holds. False when nothing changed.
  const applyDraft = (): boolean => {
    const url = takeKey(urlDraft);
    const apiKey = apiKeysRef.current.get(serverOf(url)) || undefined;
    if (url === target.url && apiKey === target.apiKey) return false;
    setTarget({ url, apiKey });
    return true;
  };
  const [sessionId, setSessionId] = useState('');
  const [status, setStatus] = useState<ConnectionStatus>('disconnected');
  const [terminalBgColor, setTerminalBgColor] = useState('#000000');
  const [showControls, setShowControls] = useState(true);
  const [refitTerminal, setRefitTerminal] = useState<((opts?: { resizePane?: boolean }) => void) | null>(null);
  const [focusTerminal, setFocusTerminal] = useState<(() => void) | null>(null);
  const [isRetrying, setIsRetrying] = useState(false);
  const [connectControl, setConnectControl] = useState<{
    connect: () => void;
    disconnect: () => void;
    cancelRetry: () => void;
  } | null>(null);
  const [sendInput, setSendInput] = useState<((data: string) => void) | null>(null);
  const [showKeyboard, setShowKeyboard] = useState(false);
  const [fontSize, setFontSize] = useState<number>(DEFAULT_FONT_SIZE);
  // On a phone the buttons step the zoom, which starts at the fitted size and
  // is not stored: the stored size stays the base for Fit and the desktop.
  const [zoomStep, setZoomStep] = useState<((delta: number) => number) | null>(null);
  const [zoomSize, setZoomSize] = useState<number | null>(null);
  const zooming = zoomStep !== null && isMobileDevice();
  const [, setHyperlinks] = useState<Array<{url: string; row: number; col: number; id?: string}>>([]);
  const [, setUserVars] = useState<Map<string, string>>(new Map());

  // Load persisted UI state from localStorage after mount.
  //
  // We deliberately hydrate in an effect rather than via `useState(() => ...)`
  // lazy initializers: during SSR `typeof window === 'undefined'`, so lazy
  // initializers would return defaults on the server but stored values on the
  // first client render, producing a hydration mismatch. The effect pattern
  // forces the first client render to match the server, then syncs once on
  // mount. This is the canonical Next.js approach for localStorage-backed
  // UI state.
  useEffect(() => {
    // Load showControls from localStorage (default: true)
    const storedShowControls = getStoredBoolean(STORAGE_KEY_SHOW_CONTROLS, true);
    // SSR-safe localStorage hydration; see eslint.config.mjs for why this
    // pattern is legitimate without the React Compiler.
    // eslint-disable-next-line react-hooks/set-state-in-effect
    setShowControls(storedShowControls);

    // Load showKeyboard from localStorage, defaulting to mobile detection if not set
    const storedKeyboard = readStored(STORAGE_KEY_SHOW_KEYBOARD);
    if (storedKeyboard !== null) {
      setShowKeyboard(storedKeyboard === 'true');
    } else if (isMobileDevice()) {
      setShowKeyboard(true);
    }

    // Load fontSize from localStorage
    const storedFontSize = getStoredNumber(STORAGE_KEY_FONT_SIZE, DEFAULT_FONT_SIZE, MIN_FONT_SIZE, MAX_FONT_SIZE);
    setFontSize(storedFontSize);
  }, []);

  // Persist showControls to localStorage when it changes
  useEffect(() => {
    writeStored(STORAGE_KEY_SHOW_CONTROLS, String(showControls));
  }, [showControls]);

  // Persist showKeyboard to localStorage when it changes
  useEffect(() => {
    writeStored(STORAGE_KEY_SHOW_KEYBOARD, String(showKeyboard));
  }, [showKeyboard]);

  // Persist fontSize to localStorage when it changes
  useEffect(() => {
    writeStored(STORAGE_KEY_FONT_SIZE, String(fontSize));
  }, [fontSize]);

  return (
    <main className="flex h-[100dvh] flex-col overflow-hidden">
      {/* Header - Hideable */}
      {showControls && (
        <div className="glass shadow-2xl flex-shrink-0 rounded-xl sm:rounded-2xl border-0">
          <div className="flex items-center gap-2">
            {/* URL Input with inline status */}
            <div className="flex-1 relative">
              <input
                id="wsUrl"
                // A key being typed stays masked until Enter or blur takes it.
                type={splitApiKey(urlDraft).apiKey === null ? 'text' : 'password'}
                autoComplete="off"
                value={urlDraft}
                onChange={(e) => {
                  const edit = (e.nativeEvent as InputEvent).inputType ?? '';
                  // A pasted or dropped URL arrives whole, so its key goes now.
                  const whole = edit === 'insertFromPaste' || edit === 'insertFromDrop';
                  if (whole && splitApiKey(e.target.value).apiKey !== null) takeKey(e.target.value);
                  else setUrlDraft(e.target.value);
                }}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') applyDraft();
                }}
                className="w-full px-2 py-1.5 pr-28 rounded-lg bg-terminal-bg border text-terminal-text placeholder-terminal-muted focus:outline-none focus:ring-2 transition-all text-xs sm:text-sm"
                style={{
                  '--tw-ring-color': 'var(--terminal-primary, #ff9500)',
                  borderColor: 'var(--terminal-border)'
                } as React.CSSProperties}
                onFocus={(e) => e.target.style.borderColor = 'var(--terminal-primary, #ff9500)'}
                onBlur={(e) => {
                  e.target.style.borderColor = 'var(--terminal-border)';
                  takeKey(urlDraft);
                }}
                placeholder="ws://127.0.0.1:8080"
              />
              <div className="absolute right-2 top-1/2 -translate-y-1/2 flex items-center gap-2">
                {status === 'connected' && sessionId && (
                  <span className="text-xs text-terminal-muted" title="Session">{sessionId}</span>
                )}
                <StatusIndicator status={status} showText={true} />
              </div>
            </div>

            {/* Reconnect/Stop button */}
            <div>
              {isRetrying ? (
                <button
                  onClick={() => connectControl?.cancelRetry()}
                  className="group relative p-1.5 sm:px-3 sm:py-1.5 rounded-lg bg-red-500/20 hover:bg-red-500/30 border border-red-500/50 hover:border-red-500/70 text-red-400 font-medium shadow-sm hover:shadow-md transition-all duration-200 flex items-center gap-2 backdrop-blur-sm"
                  aria-label="Stop retrying"
                >
                  <svg
                    className="w-4 h-4"
                    fill="none"
                    stroke="currentColor"
                    viewBox="0 0 24 24"
                  >
                    <path
                      strokeLinecap="round"
                      strokeLinejoin="round"
                      strokeWidth={2}
                      d="M6 6h12v12H6z"
                    />
                  </svg>
                  <span className="hidden sm:inline">Stop</span>
                </button>
              ) : (
                <button
                  onClick={() => {
                    // A new URL connects by itself once applied.
                    if (!applyDraft()) connectControl?.connect();
                  }}
                  className="group relative p-1.5 sm:px-3 sm:py-1.5 rounded-lg bg-white/5 hover:bg-white/10 border border-white/10 hover:border-white/20 text-terminal-text font-medium shadow-sm hover:shadow-md transition-all duration-200 flex items-center gap-2 backdrop-blur-sm"
                  aria-label="Reconnect"
                >
                  <svg
                    className="w-4 h-4 transition-transform duration-200 group-hover:rotate-180"
                    fill="none"
                    stroke="currentColor"
                    viewBox="0 0 24 24"
                    style={{ color: 'var(--terminal-primary, #ff9500)' }}
                  >
                    <path
                      strokeLinecap="round"
                      strokeLinejoin="round"
                      strokeWidth={2}
                      d="M4 4v5h.582m15.356 2A8.001 8.001 0 004.582 9m0 0H9m11 11v-5h-.581m0 0a8.003 8.003 0 01-15.357-2m15.357 2H15"
                    />
                  </svg>
                  <span className="hidden sm:inline">Reconnect</span>
                </button>
              )}
            </div>
          </div>
        </div>
      )}

      {/* Terminal Container */}
      <div
        className={`flex-1 shadow-2xl overflow-hidden flex flex-col ${showControls ? 'm-2 sm:m-3 mt-2 rounded-lg terminal-frame' : ''}`}
        style={{
          backgroundColor: terminalBgColor,
          minHeight: '200px',
          // Add padding for onscreen keyboard when visible
          paddingBottom: showKeyboard ? '180px' : showControls ? undefined : 0,
          transition: 'padding-bottom 0.3s ease-out',
        }}
      >
        <Terminal
          wsUrl={target.url}
          apiKey={target.apiKey}
          fontSize={fontSize}
          onStatusChange={setStatus}
          onSessionChange={setSessionId}
          onThemeChange={setTerminalBgColor}
          onRefit={(fn) => setRefitTerminal(() => fn)}
          onFocus={(fn) => setFocusTerminal(() => fn)}
          onZoomStep={(fn) => setZoomStep(() => fn)}
          onRetryingChange={setIsRetrying}
          onConnectControl={setConnectControl}
          onSendInput={(fn) => setSendInput(() => fn)}
          onHyperlinkAdded={(url, row, col, id) => {
            setHyperlinks(prev => [...prev.slice(-99), { url, row, col, id }]);
          }}
          onUserVarChanged={(name, value) => {
            setUserVars(prev => {
              const next = new Map(prev);
              if (value === '') {
                next.delete(name);
              } else {
                next.set(name, value);
              }
              return next;
            });
          }}
        />
      </div>

      {/* Footer - Hideable */}
      {showControls && (
        <div className="flex items-center justify-center text-terminal-muted text-xs flex-shrink-0 px-2 py-1 sm:px-3 sm:py-2">
          <p className="truncate">
            <a
              href="https://github.com/paulrobello/par-term-emu-core-rust"
              target="_blank"
              rel="noopener noreferrer"
              className="text-primary transition-colors"
            >
              PAR Term
            </a>
            {' + '}
            <a
              href="https://github.com/xtermjs/xterm.js"
              target="_blank"
              rel="noopener noreferrer"
              className="text-primary transition-colors"
            >
              xterm.js
            </a>
          </p>
        </div>
      )}

      {/* Toggle controls button - Always visible */}
      <button
        onClick={() => {
          setShowControls(!showControls);
          // Trigger refit after state update and DOM changes
          // Use requestAnimationFrame to wait for layout, then timeout to ensure complete
          requestAnimationFrame(() => {
            setTimeout(() => {
              refitTerminal?.();
              focusTerminal?.();
            }, 150);
          });
        }}
        className="fixed bottom-2 right-[25px] p-2 rounded-full bg-[#252525]/95 border border-[#3a3a3a]/50 backdrop-blur-md shadow-lg hover:bg-[#353535]/95 transition-all duration-200 hover:scale-105 z-50"
        style={{ color: 'var(--terminal-primary, #ff9500)' }}
        aria-label={showControls ? 'Hide controls' : 'Show controls'}
      >
        <svg
          className={`w-6 h-6 transition-transform duration-200 ${showControls ? '' : 'rotate-180'}`}
          fill="none"
          stroke="currentColor"
          viewBox="0 0 24 24"
        >
          <path
            strokeLinecap="round"
            strokeLinejoin="round"
            strokeWidth={2}
            d={showControls ? 'M19 9l-7 7-7-7' : 'M5 15l7-7 7 7'}
          />
        </svg>
      </button>

      {/* Onscreen Keyboard for mobile/touch devices */}
      <OnscreenKeyboard
        onInput={(data) => {
          sendInput?.(data);
          // Don't call focusTerminal() here - it triggers the native keyboard on mobile
          // by focusing xterm's internal textarea. The on-screen keyboard should work
          // without needing focus on the terminal input element.
        }}
        isVisible={showKeyboard}
        onToggleVisibility={() => {
          const newShowKeyboard = !showKeyboard;
          setShowKeyboard(newShowKeyboard);
          // Refit terminal after keyboard visibility changes. Opening the
          // keyboard means the user is about to type here, so it is the one
          // automatic moment a phone resizes the shared pane to its screen.
          requestAnimationFrame(() => {
            setTimeout(() => {
              refitTerminal?.({ resizePane: newShowKeyboard });
              // Only focus terminal when hiding the on-screen keyboard
              // to avoid triggering native keyboard on mobile
              if (!newShowKeyboard) {
                focusTerminal?.();
              }
            }, 350);
          });
        }}
        showControls={showControls}
        onToggleControls={() => {
          setShowControls(!showControls);
          // Trigger refit after state update and DOM changes
          requestAnimationFrame(() => {
            setTimeout(() => {
              refitTerminal?.();
              focusTerminal?.();
            }, 150);
          });
        }}
        onFitPane={() => refitTerminal?.({ resizePane: true })}
        fontSize={zooming ? Math.round(zoomSize ?? fontSize) : fontSize}
        onFontSizeChange={(delta) => {
          if (zooming) setZoomSize(zoomStep(delta));
          else setFontSize(Math.max(MIN_FONT_SIZE, Math.min(MAX_FONT_SIZE, fontSize + delta)));
        }}
        minFontSize={zooming ? MIN_ZOOM_FONT_SIZE : MIN_FONT_SIZE}
        maxFontSize={zooming ? MAX_ZOOM_FONT_SIZE : MAX_FONT_SIZE}
      />
    </main>
  );
}
