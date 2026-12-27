/** The header's URL box and the API key: the key is dialed, never shown. */

import { describe, it, expect, vi, afterEach, beforeEach } from 'vitest';
import { useEffect } from 'react';
import { render, cleanup, act, fireEvent } from '@testing-library/react';

const dialed: { wsUrl: string; apiKey?: string }[] = [];
const zoomSteps: number[] = [];

vi.mock('next/dynamic', () => ({
  default: () =>
    function TerminalStub(props: {
      wsUrl: string;
      apiKey?: string;
      onZoomStep?: (step: (delta: number) => number) => void;
    }) {
      dialed.push({ wsUrl: props.wsUrl, apiKey: props.apiKey });
      // Registered once, as the terminal does on mount.
      useEffect(() => {
        props.onZoomStep?.((delta) => {
          zoomSteps.push(delta);
          return 7.4 + delta;
        });
        // eslint-disable-next-line react-hooks/exhaustive-deps
      }, []);
      return null;
    },
}));

const { default: Home } = await import('@/app/page');

const host = () => window.location.host;
const box = () => document.querySelector<HTMLInputElement>('#wsUrl') as HTMLInputElement;
const last = () => dialed.at(-1);
const type = (value: string, inputType = 'insertText') =>
  act(() => { fireEvent.input(box(), { target: { value }, inputType }); });
const enter = () => act(() => { fireEvent.keyDown(box(), { key: 'Enter' }); });

function open(search: string) {
  window.history.replaceState(null, '', `/${search}`);
  render(<Home />);
}

beforeEach(() => { dialed.length = 0; localStorage.clear(); });
afterEach(() => { cleanup(); window.history.replaceState(null, '', '/'); });

describe('API key', () => {
  it('from the page URL is dialed and not shown', () => {
    open('?session=pane-1&api_key=s%26cret');
    expect(box().value).toBe(`ws://${host()}/ws?session=pane-1`);
    expect(last()).toEqual({ wsUrl: `ws://${host()}/ws?session=pane-1`, apiKey: 's%26cret' });
  });

  it('survives an edit of the box on the same host', () => {
    open('?api_key=secret');
    type(`ws://${host()}/ws?session=other`);
    enter();
    expect(last()).toEqual({ wsUrl: `ws://${host()}/ws?session=other`, apiKey: 'secret' });
  });

  it('is not sent to another host, and comes back with the first one', () => {
    open('?api_key=secret');
    type('ws://elsewhere.invalid/ws');
    enter();
    expect(last()).toEqual({ wsUrl: 'ws://elsewhere.invalid/ws', apiKey: undefined });
    type(`ws://${host()}/ws`);
    enter();
    expect(last()?.apiKey).toBe('secret');
  });

  it('pasted into the box is taken out at once and dialed to that host', () => {
    open('');
    type('ws://other.invalid/ws?api_key=pasted&session=a', 'insertFromPaste');
    expect(box().value).toBe('ws://other.invalid/ws?session=a');
    expect(last()?.wsUrl).not.toContain('other.invalid'); // not applied yet
    enter();
    expect(last()).toEqual({ wsUrl: 'ws://other.invalid/ws?session=a', apiKey: 'pasted' });
  });

  it('typed into the box is masked, then taken out on blur', () => {
    open('');
    type(`ws://${host()}/ws?api_key=ty`);
    expect(box().type).toBe('password');
    type(`ws://${host()}/ws?api_key=typed`);
    act(() => { fireEvent.blur(box()); });
    expect(box().value).toBe(`ws://${host()}/ws`);
    expect(box().type).toBe('text');
    act(() => { fireEvent.click(document.querySelector('[aria-label="Reconnect"]') as Element); });
    expect(last()?.apiKey).toBe('typed');
  });

  it('reaches no storage', () => {
    open('?api_key=secret');
    expect(JSON.stringify({ ...localStorage })).not.toContain('secret');
  });
});

// Blocked site data makes the `localStorage` getter throw; a full quota makes
// setItem throw. Either, unhandled in an effect, unmounts the page.
describe('a browser that refuses localStorage', () => {
  afterEach(() => { vi.restoreAllMocks(); });
  const refusal = () => { throw new DOMException('denied', 'SecurityError'); };

  // Spies on Storage.prototype do not reach this environment's storage.
  const storage = (broken: Partial<Storage>) => () => {
    vi.spyOn(window, 'localStorage', 'get').mockReturnValue({ getItem: () => null, setItem: () => {}, ...broken } as Storage);
  };

  it.each([
    ['whose getter throws', () => { vi.spyOn(window, 'localStorage', 'get').mockImplementation(refusal); }],
    ['whose writes throw', storage({ setItem: refusal })],
    ['whose reads throw', storage({ getItem: refusal })],
  ])('still shows the terminal and the controls, %s', (_, deny) => {
    deny();
    open('');
    expect(last()?.wsUrl).toBe(`ws://${host()}/ws`);
    expect(box().value).toBe(`ws://${host()}/ws`);
  });
});

describe('the font size buttons on a phone', () => {
  const width = window.innerWidth;
  const setWidth = (value: number) => Object.defineProperty(window, 'innerWidth', { configurable: true, value });
  afterEach(() => setWidth(width));
  const button = (name: string) => document.querySelector(`[aria-label="${name}"], [title="${name}"]`) as Element;

  it('step the zoom from the size on screen and store nothing', () => {
    setWidth(390);
    zoomSteps.length = 0;
    localStorage.setItem('par-term-show-keyboard', 'true');
    open('');
    act(() => { fireEvent.click(button('Decrease font size')); });
    expect(zoomSteps).toEqual([-1]);
    expect(document.body.textContent).toContain('6px');
    expect(localStorage.getItem('par-term-font-size')).toBe('14');
  });
});
