/** The URL box is a draft until the user confirms it (RC-032). */

import { describe, it, expect, vi, afterEach, beforeEach } from 'vitest';
import { render, cleanup, act, fireEvent, screen } from '@testing-library/react';
import { useEffect } from 'react';

const seen = vi.hoisted(() => ({ urls: [] as string[], connects: 0 }));

vi.mock('next/dynamic', () => ({
  default: () =>
    function TerminalStub({ wsUrl, onConnectControl, onSessionChange, onStatusChange }: {
      wsUrl: string;
      onSessionChange?: (id: string) => void;
      onStatusChange?: (status: string) => void;
      onConnectControl?: (c: unknown) => void;
    }) {
      seen.urls.push(wsUrl);
      useEffect(() => {
        onStatusChange?.('connected');
        onSessionChange?.('pane-3');
      }, [onStatusChange, onSessionChange]);
      useEffect(() => {
        onConnectControl?.({ connect: () => { seen.connects += 1; }, disconnect() {}, cancelRetry() {} });
      }, [onConnectControl]);
      return null;
    },
}));

const { default: Home } = await import('@/app/page');

beforeEach(() => {
  seen.urls.length = 0;
  seen.connects = 0;
  localStorage.clear();
  render(<Home />);
});
afterEach(cleanup);

const box = () => document.getElementById('wsUrl') as HTMLInputElement;
const type = (value: string) => act(() => { fireEvent.change(box(), { target: { value } }); });
const reconnect = () => act(() => { fireEvent.click(screen.getByRole('button', { name: 'Reconnect' })); });

describe('WebSocket URL box', () => {
  it('does not dial while the user is typing', () => {
    const before = seen.urls.at(-1);
    type('ws://other/ws?s');
    expect(box().value).toBe('ws://other/ws?s');
    expect(seen.urls.at(-1)).toBe(before);
  });

  it('applies the text on Enter', () => {
    type('ws://other/ws');
    act(() => { fireEvent.keyDown(box(), { key: 'Enter' }); });
    expect(seen.urls.at(-1)).toBe('ws://other/ws');
    expect(seen.connects).toBe(0);
  });

  it('Reconnect applies a changed URL once, and reconnects an unchanged one', () => {
    type('ws://other/ws');
    reconnect();
    expect(seen.urls.at(-1)).toBe('ws://other/ws');
    expect(seen.connects).toBe(0);
    reconnect();
    expect(seen.connects).toBe(1);
  });
});

describe('session', () => {
  it('shows the session the server resolved', () => {
    expect(screen.getByText('pane-3')).toBeTruthy();
  });

  it('dials the session named in the page address', () => {
    cleanup();
    window.history.pushState({}, '', '/?session=pane-7');
    render(<Home />);
    expect(seen.urls.at(-1)).toContain('session=pane-7');
    window.history.pushState({}, '', '/');
  });
});
