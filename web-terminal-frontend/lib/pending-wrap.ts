/**
 * Where xterm.js moves the cursor, the margins or the screen differently from
 * the server's terminal, the server's rule is applied here. That includes the
 * wait to wrap after a character in the last column, which xterm.js holds as
 * `buffer.x === cols`. It needs xterm.js internals and does nothing when they
 * are missing.
 */
import type { Terminal } from '@xterm/xterm';

// What the public parser hands a CSI handler.
type Params = (number | number[])[];

interface Core {
  _bufferService?: {
    cols: number;
    scroll(eraseAttr: unknown): void;
    buffer: {
      x: number;
      y: number;
      ybase: number;
      scrollTop: number;
      scrollBottom: number;
      savedX: number;
      lines: { get(row: number): { isWrapped: boolean } | undefined; set(row: number, line: unknown): void };
      getBlankLine(eraseAttr: unknown): unknown;
    };
  };
  coreService?: { decPrivateModes: { origin: boolean; reverseWraparound: boolean } };
  _inputHandler?: {
    tab(): boolean;
    deleteChars(params: unknown): boolean;
    insertChars(params: unknown): boolean;
    restoreCursor(): boolean;
    eraseInDisplay(params: unknown, selective: boolean): boolean;
    eraseInLine(params: unknown, selective: boolean): boolean;
    resetModePrivate(params: unknown): boolean;
    setModePrivate(params: unknown): boolean;
    cursorUp(params: unknown): boolean;
    cursorDown(params: unknown): boolean;
    cursorForward(params: unknown): boolean;
    cursorBackward(params: unknown): boolean;
    cursorNextLine(params: unknown): boolean;
    cursorPrecedingLine(params: unknown): boolean;
    cursorCharAbsolute(params: unknown): boolean;
    hPositionRelative(params: unknown): boolean;
    charPosAbsolute(params: unknown): boolean;
    _eraseAttrData(): unknown;
    scrollDown(params: unknown): boolean;
    backspace(): boolean;
    _curAttrData?: { bg: number };
    _parser?: { setExecuteHandler(flag: string, handler: () => boolean): void };
  };
}

export function endPendingWrapLikeTheServer(term: Terminal): void {
  const core = (term as unknown as { _core?: Core })._core;
  const service = core?._bufferService;
  const input = core?._inputHandler;
  const parser = input?._parser;
  if (
    !service?.buffer ||
    typeof service.scroll !== 'function' ||
    !input ||
    typeof parser?.setExecuteHandler !== 'function' ||
    [
      input.tab,
      input.deleteChars,
      input.insertChars,
      input.restoreCursor,
      input.resetModePrivate,
      input.eraseInDisplay,
      input.eraseInLine,
      input.setModePrivate,
      input.cursorUp,
      input.cursorDown,
      input.cursorForward,
      input.cursorBackward,
      input.cursorNextLine,
      input.cursorPrecedingLine,
      input.cursorCharAbsolute,
      input.hPositionRelative,
      input.charPosAbsolute,
      input._eraseAttrData,
      input.scrollDown,
      input.backspace,
    ].some((method) => typeof method !== 'function')
  ) {
    return;
  }

  const end = (): void => {
    if (service.buffer.x === service.cols) service.buffer.x = service.cols - 1;
  };
  const has = (params: Params, mode: number): boolean =>
    params.includes(mode);

  // ED 1 with the cursor in the last column: xterm.js unwraps the next row
  // counted from the top of the history, and throws when there is none, which
  // stops all later output. Its handler runs one column short of that.
  const eraseToLastColumn = (selective: boolean): void => {
    const buffer = service.buffer;
    const x = buffer.x;
    const toCursor = { params: [1], length: 1 };
    buffer.x = service.cols - 2;
    input.eraseInDisplay(toCursor, selective);
    buffer.x = x;
    input.eraseInLine(toCursor, selective);
    const next = buffer.lines.get(buffer.ybase + buffer.y + 1);
    if (next && buffer.y + 1 < term.rows) next.isWrapped = false;
  };

  // Ended by the server, kept by xterm.js. xterm.js's own handler still runs.
  for (const prefix of ['', '?']) {
    for (const final of ['J', 'K']) {
      term.parser.registerCsiHandler({ prefix, final }, (params) => {
        // 1 (erase to the cursor) keeps the wait in both.
        const mode = params[0] || 0;
        if (mode === 0 || mode === 2) end();
        if (final !== 'J' || mode !== 1 || service.buffer.x < service.cols - 1) return false;
        eraseToLastColumn(prefix === '?');
        return true;
      });
    }
  }
  const ends = (): boolean => {
    end();
    return false;
  };
  term.parser.registerCsiHandler({ final: 'I' }, ends);
  term.parser.registerCsiHandler({ final: 'Z' }, ends);
  // The server saves origin mode and the screen row with the cursor, per screen.
  // xterm.js keeps no origin mode, and a row counted from the top of the
  // history, which moves up as lines scroll off.
  // Set as a field: CSI ? 6 h would home the cursor.
  // Read through the service each time: a reset replaces the mode object.
  const modes = core?.coreService;
  const saves = new WeakMap<object, { origin: boolean; y: number }>();
  const saveOrigin = (): boolean => {
    saves.set(service.buffer, { origin: modes?.decPrivateModes.origin ?? false, y: service.buffer.y });
    return false;
  };
  // Off for the built-in restore, which else limits the row to the region.
  const originOff = (): void => {
    if (modes) modes.decPrivateModes.origin = false;
  };
  term.parser.registerEscHandler({ final: '7' }, saveOrigin);
  term.parser.registerCsiHandler({ final: 's' }, saveOrigin);
  term.parser.registerCsiHandler({ intermediates: '!', final: 'p' }, () => {
    saves.delete(service.buffer);
    return ends();
  });
  parser.setExecuteHandler('\t', () => {
    end();
    return input.tab();
  });
  // The server has no reverse wraparound (DECSET 45). Only backspace reads it.
  parser.setExecuteHandler('\b', () => {
    if (modes) modes.decPrivateModes.reverseWraparound = false;
    return input.backspace();
  });

  // Kept by the server, ended by xterm.js: run its handler, then wait again.
  const waitAgain = (): void => {
    service.buffer.x = service.cols;
  };
  const keeps = (run: (params: Params) => void) => (params: Params): boolean => {
    const waiting = service.buffer.x === service.cols;
    run(params);
    if (waiting) waitAgain();
    return true;
  };
  // These handlers take xterm.js's own parameter object, not the public array.
  const raw = (params: Params): unknown => ({
    params: params.map((p) => (Array.isArray(p) ? p[0] : p)),
    length: params.length,
  });
  term.parser.registerCsiHandler({ final: 'P' }, keeps((p) => input.deleteChars(raw(p))));
  term.parser.registerCsiHandler({ final: '@' }, keeps((p) => input.insertChars(raw(p))));

  // A restored cursor waits if it did when saved, unless autowrap is now off.
  const restored = (): void => {
    const saved = saves.get(service.buffer);
    service.buffer.y = Math.min(saved?.y ?? 0, term.rows - 1);
    if (modes) {
      modes.decPrivateModes.origin = saved?.origin ?? false;
      if (modes.decPrivateModes.origin) service.buffer.y = Math.min(service.buffer.y, service.buffer.scrollBottom);
    }
    if (service.buffer.savedX === service.cols && term.modes.wraparoundMode) waitAgain();
  };
  const restore = (): boolean => {
    originOff();
    input.restoreCursor();
    restored();
    return true;
  };
  term.parser.registerEscHandler({ final: '8' }, restore);
  term.parser.registerCsiHandler({ final: 'u' }, restore);
  // The margins belong to the screen for the server, to each buffer for
  // xterm.js. Read before the switch: leaving the alternate buffer resets its own.
  const keepMargins = (switchModes: () => void): void => {
    const from = service.buffer;
    const { scrollTop, scrollBottom } = from;
    switchModes();
    if (service.buffer === from) return;
    service.buffer.scrollTop = scrollTop;
    service.buffer.scrollBottom = scrollBottom;
  };
  term.parser.registerCsiHandler({ prefix: '?', final: 'l' }, (params) => {
    if (has(params, 7)) end();
    const screen = has(params, 47) || has(params, 1047);
    if (screen && term.buffer.active.type === 'alternate') end();
    const restores = has(params, 1048) || has(params, 1049);
    if (!restores && !screen) return false;
    if (restores) originOff();
    keepMargins(() => input.resetModePrivate(raw(params)));
    if (restores) restored();
    return true;
  });

  // A screen switch ends the wait. The built-in saves the cursor with it first.
  term.parser.registerCsiHandler({ prefix: '?', final: 'h' }, (params) => {
    if (has(params, 1048) || has(params, 1049)) saveOrigin();
    const alternate = term.buffer.active.type === 'alternate';
    if (!has(params, 1049) && (alternate || (!has(params, 47) && !has(params, 1047)))) return false;
    keepMargins(() => input.setModePrivate(raw(params)));
    end();
    if (term.buffer.active.type === 'alternate') clearScreen();
    return true;
  });
  // The server's alternate screen is blank with the default background when it
  // is entered, and again at a second DECSET 1049. xterm.js uses the pen's.
  const clearScreen = (): void => {
    const pen = input._curAttrData;
    if (!pen) return;
    const bg = pen.bg;
    // Erasing limits the row to the region under origin mode.
    const y = service.buffer.y;
    pen.bg = 0;
    input.eraseInDisplay({ params: [2], length: 1 }, false);
    pen.bg = bg;
    service.buffer.y = y;
  };

  // Relative moves ignore origin mode in the server's terminal. xterm.js adds
  // the top margin to their result again, so they run with it off.
  const relative = (run: (params: unknown) => boolean, params: Params): boolean => {
    const origin = modes?.decPrivateModes.origin ?? false;
    originOff();
    try {
      run(raw(params));
    } finally {
      if (modes) modes.decPrivateModes.origin = origin;
    }
    return true;
  };
  const moves: [string, (params: unknown) => boolean][] = [
    ['A', (p) => input.cursorUp(p)],
    ['B', (p) => input.cursorDown(p)],
    ['C', (p) => input.cursorForward(p)],
    ['D', (p) => input.cursorBackward(p)],
    ['E', (p) => input.cursorNextLine(p)],
    ['F', (p) => input.cursorPrecedingLine(p)],
    ['G', (p) => input.cursorCharAbsolute(p)],
    ['a', (p) => input.hPositionRelative(p)],
    ['`', (p) => input.charPosAbsolute(p)],
  ];
  for (const [final, run] of moves) {
    term.parser.registerCsiHandler({ final }, (params) =>
      modes?.decPrivateModes.origin ? relative(run, params) : false,
    );
  }
  // VPR: the server moves as CUD does, which stops at the bottom margin.
  term.parser.registerCsiHandler({ final: 'e' }, (params) => relative((p) => input.cursorDown(p), params));

  const count = (params: Params): number => Number(params[0]) || 1;
  // SU: lines leaving a region that starts at the first row go to the history,
  // by the path of a line feed. xterm.js drops them.
  term.parser.registerCsiHandler({ final: 'S' }, (params) => {
    if (term.buffer.active.type === 'alternate' || service.buffer.scrollTop !== 0) return false;
    const lines = Math.min(count(params), service.buffer.scrollBottom + 1);
    for (let i = 0; i < lines; i++) service.scroll(input._eraseAttrData());
    return true;
  });
  // SD: the new lines take the pen's background. xterm.js gives them the default.
  term.parser.registerCsiHandler({ final: 'T' }, (params) => {
    input.scrollDown(raw(params));
    const { ybase, scrollTop, scrollBottom } = service.buffer;
    const lines = Math.min(count(params), scrollBottom - scrollTop + 1);
    for (let i = 0; i < lines; i++) {
      service.buffer.lines.set(ybase + scrollTop + i, service.buffer.getBlankLine(input._eraseAttrData()));
    }
    return true;
  });
}
