/**
 * The on-screen keyboard's armed modifiers, shared with the terminal so they
 * also apply to the next character typed on the device's own keyboard.
 */

import { getAltCode, getCtrlCode } from '@/lib/keyboard-layouts';

export interface Modifiers {
  ctrl: boolean;
  alt: boolean;
  shift: boolean;
}

let armed: { mods: Modifiers; consume: () => void } | null = null;

/** Arm `mods` until `consume` is called; no modifier disarms. */
export function armModifiers(mods: Modifiers, consume: () => void): void {
  armed = mods.ctrl || mods.alt || mods.shift ? { mods, consume } : null;
}

/** `key` (a character or a special key's sequence) with `mods` applied. */
export function withModifiers(key: string, mods: Modifiers): string {
  if (key.length === 1 && key >= ' ' && key <= '~') {
    // xterm sends Ctrl+digit and Ctrl+/ as control bytes only without Shift.
    const ctrl = mods.ctrl && !(mods.shift && '2345678/'.includes(key));
    let out = ctrl ? getCtrlCode(key) : mods.shift ? key.toUpperCase() : key;
    if (mods.alt) out = getAltCode(out);
    return out;
  }
  // xterm's modifier parameter: 1 + Shift(1) + Alt(2) + Ctrl(4).
  const m = 1 + (mods.shift ? 1 : 0) + (mods.alt ? 2 : 0) + (mods.ctrl ? 4 : 0);
  if (m === 1) return key;
  if (key === '\t' && mods.shift) return '\x1b[Z';
  const letter = /^\x1b(?:\[|O)([A-DFHP-S])$/.exec(key);
  if (letter) return `\x1b[1;${m}${letter[1]}`;
  const tilde = /^\x1b\[(\d+)~$/.exec(key);
  if (tilde) return `\x1b[${tilde[1]};${m}~`;
  return mods.alt ? getAltCode(key) : key;
}

/** Apply armed modifiers to one typed character, and disarm them. */
export function applyArmedModifiers(data: string): string {
  if (!armed || data.length !== 1 || data < ' ' || data > '~') return data;
  const { mods, consume } = armed;
  armed = null;
  consume();
  return withModifiers(data, mods);
}
