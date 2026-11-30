import { describe, expect, it } from 'vitest';
import { create } from '@bufbuild/protobuf';
import { CellBorderUpdateSchema } from '@/lib/proto/terminal_pb';
import { WriteQueue, type QueueItem } from '../terminal-write-queue';

const emptyUpdate = () => create(CellBorderUpdateSchema, {});

describe('WriteQueue', () => {
  const write = (log: string[]) => (data: string, done: () => void) => {
    log.push(`write ${data}`);
    done();
  };

  it('applies border and refresh items in arrival order, between the writes around them', () => {
    const log: string[] = [];
    const queue = new WriteQueue();
    const apply = (item: QueueItem) => log.push(item.kind === 'borders' ? `borders ${item.snapshot ? 'snapshot' : 'rows'}` : `refresh`);
    queue.push({ kind: 'write', data: 'A' });
    queue.push({ kind: 'borders', update: emptyUpdate(), snapshot: false });
    queue.push({ kind: 'write', data: 'B' });
    queue.push({ kind: 'borders', update: emptyUpdate(), snapshot: true });
    queue.drain(write(log), apply);
    expect(log).toEqual(['write A', 'borders rows', 'write B', 'borders snapshot']);
  });

  it('keeps the order across an asynchronous write callback', () => {
    const log: string[] = [];
    const pending: Array<() => void> = [];
    const queue = new WriteQueue();
    const apply = (item: QueueItem) => log.push(item.kind === 'borders' ? `borders ${item.snapshot ? 'snapshot' : 'rows'}` : `refresh`);
    queue.push({ kind: 'write', data: 'A' });
    queue.push({ kind: 'borders', update: emptyUpdate(), snapshot: false });
    queue.drain(
      (data, done) => {
        log.push(`start ${data}`);
        pending.push(done);
      },
      apply,
    );
    // Nothing after A runs until xterm finished A.
    expect(log).toEqual(['start A']);
    pending[0]();
    expect(log).toEqual(['start A', 'borders rows']);
    expect(queue.isEmpty).toBe(true);
  });

  it('coalesces consecutive writes into one xterm write', () => {
    const log: string[] = [];
    const queue = new WriteQueue();
    queue.push({ kind: 'write', data: 'A' });
    queue.push({ kind: 'write', data: 'B' });
    queue.drain(write(log), () => void 0);
    expect(log).toEqual(['write AB']);
  });
});
