/**
 * The terminal's ordered apply queue.
 *
 * xterm's `write` parses asynchronously, and a cell border update names
 * viewport rows of the state its Output frames produce, so the two must
 * land in arrival order: the update applies in the callback of the write
 * before it, never beside it. Consecutive writes coalesce into one write,
 * as the RAF batch did before the queue existed.
 */
import type { CellBorderUpdate, InlineImage } from '@/lib/proto/terminal_pb';

export type QueueItem =
  /**
   * `restore` marks screen replacement writes, which `pendingChars` leaves
   * out. `warning` marks the dropped-message warning. A `notice` is the
   * page's own text: it is left out of `pendingChars` and stays an item of
   * its own, so dropping output can keep it. A `frame` is an image from the
   * server, counted in `pendingFrameChars` and never in `pendingChars`: one
   * following a refresh must not have the output dropped and asked for again.
   */
  | { kind: 'write'; data: string; restore?: boolean; warning?: boolean; notice?: boolean; frame?: boolean; image?: InlineImage }
  | { kind: 'borders'; update: CellBorderUpdate; snapshot: boolean };

export class WriteQueue {
  private items: QueueItem[] = [];
  private draining = false;
  private pending = 0;
  private frames = 0;

  /** Characters of queued output not yet handed to xterm. */
  get pendingChars(): number {
    return this.pending;
  }

  /** Characters of queued image frames not yet handed to xterm. */
  get pendingFrameChars(): number {
    return this.frames;
  }

  get isEmpty(): boolean {
    return this.items.length === 0 && !this.draining;
  }

  push(item: QueueItem): void {
    if (item.kind === 'write' && item.frame) this.frames += item.data.length;
    else if (item.kind === 'write' && !item.restore && !item.notice) {
      this.pending += item.data.length;
      // Many small frames must not become as many items.
      const last = this.items.at(-1);
      if (!item.warning && last?.kind === 'write' && !last.restore && !last.warning && !last.notice && !last.frame) {
        last.data += item.data;
        return;
      }
    }
    // A copy: merging writes into the caller's object.
    this.items.push({ ...item });
  }

  /** Forget what is queued. A write already handed to xterm still lands. */
  clear(): QueueItem[] {
    this.pending = 0;
    this.frames = 0;
    return this.items.splice(0);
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
        const item = this.items.shift() as Extract<QueueItem, { kind: 'write' }>;
        if (item.frame) this.frames -= item.data.length;
        else if (!item.restore && !item.notice) this.pending -= item.data.length;
        data += item.data;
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
