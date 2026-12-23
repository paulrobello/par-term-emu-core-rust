/**
 * The terminal's ordered apply queue.
 *
 * xterm's `write` parses asynchronously, and a cell border update names
 * viewport rows of the state its Output frames produce, so the two must
 * land in arrival order: the update applies in the callback of the write
 * before it, never beside it. Consecutive writes coalesce into one write,
 * as the RAF batch did before the queue existed.
 */
import type { CellBorderUpdate } from '@/lib/proto/terminal_pb';

export type QueueItem =
  | { kind: 'write'; data: string }
  | { kind: 'borders'; update: CellBorderUpdate; snapshot: boolean };

export class WriteQueue {
  private items: QueueItem[] = [];
  private draining = false;

  get isEmpty(): boolean {
    return this.items.length === 0 && !this.draining;
  }

  push(item: QueueItem): void {
    this.items.push(item);
  }

  /** Forget what is queued. A write already handed to xterm still lands. */
  clear(): void {
    this.items.length = 0;
  }

  /**
   * Drain in order: `write` receives one coalesced string and a callback to
   * invoke once xterm parsed it; `apply` receives the other items, between
   * the writes around them. A drain already in progress absorbs later
   * pushes; the caller must not await it.
   */
  drain(write: (data: string, done: () => void) => void, apply: (item: Extract<QueueItem, { kind: 'borders' }>) => void): void {
    if (this.draining) return;
    this.draining = true;
    const step = (): void => {
      let data = '';
      while (this.items.length > 0 && this.items[0].kind === 'write') {
        data += (this.items.shift() as { data: string }).data;
      }
      if (data.length > 0) {
        write(data, step);
        return;
      }
      if (this.items.length === 0) {
        this.draining = false;
        return;
      }
      apply(this.items.shift() as Extract<QueueItem, { kind: 'borders' }>);
      step();
    };
    step();
  }
}
