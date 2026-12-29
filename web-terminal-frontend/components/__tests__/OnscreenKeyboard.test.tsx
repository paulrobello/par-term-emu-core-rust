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
    vi.useFakeTimers();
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
    // Or the second codes arrive during a later test.
    act(() => { vi.runAllTimers(); });
    vi.useRealTimers();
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

  describe('delays in a line', () => {
    beforeEach(() => { vi.useFakeTimers(); });
    afterEach(() => { vi.useRealTimers(); });
    const wait = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
    const start = async (script: string, sendEnter = true) => {
      storeMacros([{ id: '1', name: 'slow', script, sendEnter }]);
      openMacros();
      await run('slow');
    };

    it('waits where each delay stands, and sends Enter once', async () => {
      await start('a[[delay:1]]b[[delay:2]]c');
      expect(sent).toEqual(['a']);
      await wait(999);
      expect(sent).toEqual(['a']);
      await wait(1);
      expect(sent).toEqual(['a', 'b']);
      await wait(2000);
      expect(sent).toEqual(['a', 'b', 'c']);
      await wait(1000);
      expect(sent).toEqual(['a', 'b', 'c', '\r']);
    });

    it('sends no Enter for a line that is only a delay', async () => {
      await start('[[delay:1]]\nx');
      await wait(3000);
      expect(sent).toEqual(['x', '\r']);
    });

    it('stops during a delay', async () => {
      await start('a[[delay:5]]b');
      await act(async () => { fireEvent.click(screen.getByText('Stop')); });
      await wait(10_000);
      expect(sent).toEqual(['a']);
    });

    it('drops every delay from a quick insert', async () => {
      await start('a[[delay:1]]b[[delay:2]]c', false);
      expect(sent).toEqual(['abc']);
    });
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

  it('sends NUL for Ctrl+Space', () => {
    open();
    press('Ctrl'); press('Space');
    expect(sent).toEqual(['\x00']);
    press('Ctrl');
    let out = '';
    act(() => { out = applyArmedModifiers(' '); });
    expect(out).toBe('\x00');
  });

  it('sends xterm control bytes for Ctrl with 2 to 8 and /', () => {
    open();
    const out: string[] = [];
    for (const key of '2345678/') {
      press('Ctrl');
      act(() => { out.push(applyArmedModifiers(key)); });
    }
    expect(out).toEqual(['\x00', '\x1b', '\x1c', '\x1d', '\x1e', '\x1f', '\x7f', '\x1f']);
  });

  it('keeps the character when Ctrl and Shift are both armed on those keys', () => {
    open();
    const out: string[] = [];
    for (const key of '2345678/') {
      press('Ctrl'); press('Shift');
      act(() => { out.push(applyArmedModifiers(key)); });
    }
    expect(out.join('')).toBe('2345678/');
  });
});
