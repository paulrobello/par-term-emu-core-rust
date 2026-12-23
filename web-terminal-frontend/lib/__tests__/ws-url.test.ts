import { describe, it, expect } from 'vitest';
import { splitApiKey, withApiKey, withPageParams } from '@/lib/ws-url';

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

describe('splitApiKey', () => {
  it.each([
    ['ws://h/ws', 'ws://h/ws', null],
    ['ws://h/ws?api_key=k', 'ws://h/ws', 'k'],
    ['ws://h/ws?api_key=k&a=1', 'ws://h/ws?a=1', 'k'],
    ['ws://h/ws?a=1&api_key=k%26&b=2', 'ws://h/ws?a=1&b=2', 'k%26'],
    ['ws://h/ws?api_key=one&api_key=two', 'ws://h/ws', 'two'],
    ['ws://h/ws?api%5Fkey=k', 'ws://h/ws', 'k'],
  ])('%s', (input, url, apiKey) => {
    expect(splitApiKey(input)).toEqual({ url, apiKey });
  });
});

describe('withApiKey', () => {
  it('appends the key to either kind of URL', () => {
    expect(withApiKey('ws://h/ws', 'k')).toBe('ws://h/ws?api_key=k');
    expect(withApiKey('ws://h/ws?a=1', 'k')).toBe('ws://h/ws?a=1&api_key=k');
    expect(withApiKey('ws://h/ws', undefined)).toBe('ws://h/ws');
  });
});
