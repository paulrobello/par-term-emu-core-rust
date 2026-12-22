/** On-screen keyboard input and macro playback. */

import { describe, it, expect, vi, afterEach, beforeEach } from 'vitest';
import { render, cleanup, act, fireEvent, screen } from '@testing-library/react';
import { OnscreenKeyboard } from '@/components/OnscreenKeyboard';
import { applyArmedModifiers } from '@/lib/armed-modifiers';

const sent: string[] = [];

beforeEach(() => {
  sent.length = 0;
  localStorage.clear();
});
afterEach(cleanup);

const open = () => render(
  <OnscreenKeyboard isVisible onInput={(d) => sent.push(d)} onToggleVisibility={() => {}} />,
);

/** The event order a touch device produces for one tap. */
function tap(el: Element) {
  act(() => {
    fireEvent.pointerDown(el, { pointerType: 'touch' });
    fireEvent.touchStart(el);
    fireEvent.touchEnd(el);
    fireEvent.mouseDown(el);
    fireEvent.mouseUp(el);
  });
}

// RC-035
describe('one tap', () => {
  it('sends exactly one input from every key button', () => {
    open();
    const keys = screen.getAllByRole('button').filter((b) => b.tabIndex === -1);
    let tested = 0;
    for (const key of keys) {
      sent.length = 0;
      tap(key);
      // Header toggles act on click and send nothing on press.
      if (sent.length === 0) continue;
      tested += 1;
      // The doubled ^C/^D keys send their second code from a timer.
      expect(sent, key.textContent ?? '').toHaveLength(1);
    }
    expect(tested).toBeGreaterThan(20);
  });

  it('does not take the focus from the terminal', () => {
    open();
    const key = screen.getByText('▲');
    expect(fireEvent.mouseDown(key)).toBe(false);
  });
});

const storeMacros = (macros: object[]) =>
  localStorage.setItem('par-term-macros', JSON.stringify(macros));
const openMacros = () => {
  open();
  act(() => { fireEvent.click(screen.getByRole('button', { name: /Macros/ })); });
};
const run = (name: string) => act(() => { fireEvent.click(screen.getByText(name)); });

describe('macro playback', () => {
  // RC-172
  it('replaces templates when send Enter is off', async () => {
    storeMacros([{ id: '1', name: 'quick', script: 'x[[tab]]y', sendEnter: false }]);
    openMacros();
    await run('quick');
    expect(sent.join('')).toBe('x\ty');
  });

  // RC-124
  it('sends nothing more from a stopped macro once another starts', async () => {
    vi.useFakeTimers();
    storeMacros([
      { id: '1', name: 'alpha', script: 'a1\na2\na3' },
      { id: '2', name: 'beta', script: 'b1\nb2\nb3' },
    ]);
    openMacros();
    await run('alpha');
    await act(async () => { fireEvent.click(screen.getByText('Stop')); });
    await run('beta');
    await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
    expect(sent.filter((s) => s.startsWith('a'))).toEqual(['a1']);
    expect(sent.filter((s) => s.startsWith('b'))).toEqual(['b1', 'b2', 'b3']);
    vi.useRealTimers();
  });
});

// RC-127: every tab edits the one stored list.
describe('macro storage', () => {
  const stored = () => (JSON.parse(localStorage.getItem('par-term-macros') ?? '[]') as { name: string }[]).map((m) => m.name);
  const create = (name: string) => {
    act(() => { fireEvent.click(screen.getByText('+ New')); });
    act(() => { fireEvent.change(screen.getByPlaceholderText(/name/i), { target: { value: name } }); });
    act(() => { fireEvent.change(document.querySelector('textarea') as Element, { target: { value: 'ls' } }); });
    act(() => { fireEvent.click(screen.getByText('Save')); });
  };

  it('keeps a macro saved by another tab', () => {
    openMacros();
    storeMacros([{ id: 'b', name: 'FROM-B', script: 'x' }]);
    create('FROM-A');
    expect(stored()).toEqual(['FROM-B', 'FROM-A']);
  });

  it('says so when the save fails', () => {
    vi.spyOn(console, 'error').mockImplementation(() => {});
    openMacros();
    const setItem = vi.spyOn(localStorage, 'setItem').mockImplementation(() => {
      throw new Error('QuotaExceededError');
    });
    create('BIG');
    expect(screen.getByRole('alert').textContent).toContain('not saved');
    setItem.mockRestore();
  });
});

// RC-171
describe('modifiers', () => {
  const press = (label: string) => tap(screen.getAllByText(label)[0]);

  it('encodes modified special keys', () => {
    open();
    press('Shift'); press('Tab');
    press('Ctrl'); press('▲');
    press('Shift'); press('▲');
    press('▲');
    expect(sent).toEqual(['\x1b[Z', '\x1b[1;5A', '\x1b[1;2A', '\x1b[A']);
  });

  it('applies an armed modifier to the next character typed on the device keyboard', () => {
    open();
    press('Ctrl');
    let out: string[] = [];
    act(() => { out = [applyArmedModifiers('c'), applyArmedModifiers('c')]; });
    expect(out).toEqual(['\x03', 'c']);
  });
});
