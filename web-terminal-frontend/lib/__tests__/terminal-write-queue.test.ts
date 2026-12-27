import { describe, it, expect } from 'vitest';
import { WriteQueue } from '@/lib/terminal-write-queue';

// A frame counted as output would have a screen asked for again after every refresh.
describe('image frames in the queue', () => {
  const filled = () => {
    const queue = new WriteQueue();
    queue.push({ kind: 'write', data: 'ab' });
    queue.push({ kind: 'write', frame: true, data: 'IMAGE' });
    queue.push({ kind: 'write', data: 'c' });
    return queue;
  };

  it('are counted apart from the output, and drained in order', () => {
    const queue = filled();
    expect([queue.pendingChars, queue.pendingFrameChars]).toEqual([3, 5]);
    const written: string[] = [];
    queue.drain((data, done) => { written.push(data); done(); }, () => {});
    expect(written.join('')).toBe('abIMAGEc');
    expect([queue.pendingChars, queue.pendingFrameChars]).toEqual([0, 0]);
  });

  it('are forgotten with the rest, without merging into the output', () => {
    const queue = filled();
    expect(queue.clear()).toHaveLength(3);
    expect([queue.pendingChars, queue.pendingFrameChars]).toEqual([0, 0]);
  });
});
