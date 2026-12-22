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
  // Color queries only; a set must still reach xterm.js.
  parser.registerOscHandler(4, (data) => data.split(';').every((field, i) => i % 2 === 0 || field === '?'));
  for (const id of [10, 11, 12]) {
    parser.registerOscHandler(id, (data) => data.split(';').every((field) => field === '?'));
  }
}
