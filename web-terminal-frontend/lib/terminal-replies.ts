import type { IParser } from '@xterm/xterm';

/**
 * The server's terminal answers queries, so xterm.js must not: its replies
 * would reach the program a second time, one per connected browser.
 *
 * Register after loading the addons: the last handler registered runs first,
 * and the image addon answers DA1 and XTSMGRAPHICS itself.
 */
export function suppressTerminalReplies(parser: IParser): void {
  const swallow = (): boolean => true;
  // DA1, DA2, DA3
  parser.registerCsiHandler({ final: 'c' }, swallow);
  parser.registerCsiHandler({ prefix: '>', final: 'c' }, swallow);
  parser.registerCsiHandler({ prefix: '=', final: 'c' }, swallow);
  // DSR and DECXCPR
  parser.registerCsiHandler({ final: 'n' }, swallow);
  parser.registerCsiHandler({ prefix: '?', final: 'n' }, swallow);
  // DECRQM, ANSI and private
  parser.registerCsiHandler({ intermediates: '$', final: 'p' }, swallow);
  parser.registerCsiHandler({ prefix: '?', intermediates: '$', final: 'p' }, swallow);
  // XTSMGRAPHICS
  parser.registerCsiHandler({ prefix: '?', final: 'S' }, swallow);
  // DECRQSS
  parser.registerDcsHandler({ intermediates: '$', final: 'q' }, swallow);
  // Color queries only; a set must still reach xterm.js. A sequence that does
  // both is let through whole, and its reply dropped by isColorReply.
  parser.registerOscHandler(4, (data) => data.split(';').every((field, i) => i % 2 === 0 || field === '?'));
  for (const id of [10, 11, 12]) {
    parser.registerOscHandler(id, (data) => data.split(';').every((field) => field === '?'));
  }
}

// xterm.js's reply to an OSC 4, 10, 11 or 12 query.
const COLOR_REPLY = /^\x1b\](?:4;\d{1,3}|1[012]);rgb:[0-9a-f]{2,4}(?:\/[0-9a-f]{2,4}){2}\x1b\\$/;

/** Whether `data`, on its way to the program, is such a reply. */
export function isColorReply(data: string): boolean {
  return COLOR_REPLY.test(data);
}

// The character sets xterm.js designates and the server's terminal does not:
// it has line drawing (0) and ASCII (B) only.
const UNSUPPORTED_CHARSETS = ['A', '4', 'C', '5', 'R', 'Q', 'K', 'Y', 'E', '6', 'Z', 'H', '7', '='];

/** Ignore what xterm.js runs and the server's terminal does not. */
export function ignoreServerIgnored(parser: IParser): void {
  const swallow = (): boolean => true;
  // DECIC, DECDC
  parser.registerCsiHandler({ intermediates: "'", final: '}' }, swallow);
  parser.registerCsiHandler({ intermediates: "'", final: '~' }, swallow);
  // SL, SR
  parser.registerCsiHandler({ intermediates: ' ', final: '@' }, swallow);
  parser.registerCsiHandler({ intermediates: ' ', final: 'A' }, swallow);
  for (const final of UNSUPPORTED_CHARSETS) {
    parser.registerEscHandler({ intermediates: '(', final }, swallow);
    parser.registerEscHandler({ intermediates: ')', final }, swallow);
  }
}

/**
 * Call `onSeen` for what the server's terminal runs and xterm.js does not, so
 * the page can ask for the screen: the rectangle commands (DECCRA, DECFRA,
 * DECERA, DECSERA, DECCARA, DECRARA), left/right margins (DECLRMM),
 * XTPOPCOLORS, and a full reset, which restores the palette there.
 */
export function watchServerOnly(parser: IParser, onSeen: () => void): void {
  const seen = (): boolean => {
    onSeen();
    return false;
  };
  for (const final of ['v', 'x', 'z', '{', 'r', 't']) {
    parser.registerCsiHandler({ intermediates: '$', final }, seen);
  }
  parser.registerCsiHandler({ intermediates: '#', final: 'Q' }, seen);
  parser.registerEscHandler({ final: 'c' }, seen);
  for (const final of ['h', 'l']) {
    parser.registerCsiHandler({ prefix: '?', final }, (params) => {
      if (params.includes(69)) onSeen();
      return false;
    });
  }
}
