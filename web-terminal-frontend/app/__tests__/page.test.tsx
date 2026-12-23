/** The header's URL box and the API key: the key is dialed, never shown. */

import { describe, it, expect, vi, afterEach, beforeEach } from 'vitest';
import { render, cleanup, act, fireEvent } from '@testing-library/react';

const dialed: { wsUrl: string; apiKey?: string }[] = [];

vi.mock('next/dynamic', () => ({
  default: () => (props: { wsUrl: string; apiKey?: string }) => {
    dialed.push({ wsUrl: props.wsUrl, apiKey: props.apiKey });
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
