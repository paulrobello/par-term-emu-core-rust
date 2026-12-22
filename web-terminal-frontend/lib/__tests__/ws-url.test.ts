import { describe, it, expect } from 'vitest';
import { withPageParams } from '@/lib/ws-url';

describe('withPageParams', () => {
  it('carries session, preset, readonly and api_key to the WebSocket URL', () => {
    expect(withPageParams('ws://h/ws', '?session=pane-3&preset=vim&readonly=1&api_key=a%26b')).toBe(
      'ws://h/ws?session=pane-3&preset=vim&readonly=1&api_key=a%26b',
    );
  });

  it('adds nothing for other or empty parameters', () => {
    expect(withPageParams('ws://h/ws', '?version-poll=1&session=')).toBe('ws://h/ws');
    expect(withPageParams('ws://h/ws', '')).toBe('ws://h/ws');
  });
});
