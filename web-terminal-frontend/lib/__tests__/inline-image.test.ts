/**
 * Inline-image render half: a fabricated ServerMessage::InlineImage frame
 * must produce the iTerm2 sequence the xterm ImageAddon decodes — and
 * refuse frames the renderer cannot honestly draw.
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { create, type MessageInitShape } from '@bufbuild/protobuf';
import { InlineImageSchema, type InlineImage } from '@/lib/proto/terminal_pb';
import { inlineImageSequence, LiveImages } from '@/lib/inline-image';

/** A 2x2 RGBA frame with a distinctive byte pattern. */
function makeFrame(overrides: MessageInitShape<typeof InlineImageSchema> = {}): InlineImage {
  return create(InlineImageSchema, {
    imageId: 42n,
    paneId: 7,
    format: 'rgba',
    width: 2,
    height: 2,
    data: new Uint8Array(16).map((_, i) => i + 1),
    ...overrides,
  });
}

/** jsdom has no canvas; record what the sequence builder put into one. */
interface CanvasRecord {
  width: number;
  height: number;
  pixels: Uint8ClampedArray | null;
}

let drawn: CanvasRecord | null = null;

function stubCanvas(): void {
  drawn = null;
  vi.spyOn(document, 'createElement').mockImplementation(((tag: string) => {
    if (tag !== 'canvas') {
      throw new Error(`unexpected createElement(${tag}) in test`);
    }
    const record: CanvasRecord = { width: 0, height: 0, pixels: null };
    drawn = record;
    return {
      get width() {
        return record.width;
      },
      set width(v: number) {
        record.width = v;
      },
      get height() {
        return record.height;
      },
      set height(v: number) {
        record.height = v;
      },
      getContext: () => ({
        createImageData: (w: number, h: number) => ({
          data: new Uint8ClampedArray(w * h * 4),
        }),
        putImageData: (img: { data: Uint8ClampedArray }) => {
          record.pixels = img.data;
        },
      }),
      toDataURL: () => 'data:image/png;base64,cG5nLXB5dGhvbg==',
    };
  }) as unknown as typeof document.createElement);
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe('a frame wider than the screen', () => {
  const wide = { width: 8, height: 2, data: new Uint8Array(64), cols: 40, rows: 2 };

  it('is cut in columns, its pixels in the same proportion', () => {
    stubCanvas();
    const seq = inlineImageSequence(makeFrame(wide), 1000, 24, 1000, 10);
    expect(seq).toContain('width=10;height=2;preserveAspectRatio=0:');
    expect(drawn?.width).toBe(2);
    expect(drawn?.height).toBe(2);
  });

  it('is cut in pixels when it has no cell size', () => {
    stubCanvas();
    const seq = inlineImageSequence(makeFrame({ ...wide, cols: 0, rows: 0 }), 1000, 24, 3, 80);
    expect(seq).toContain('width=3px;height=2px:');
  });

  it('is not drawn past the right edge', () => {
    stubCanvas();
    expect(inlineImageSequence(makeFrame(wide), 1000, 24, 0, 0)).toBeNull();
  });
});

describe('a frame with a cell size', () => {
  const tall = { width: 2, height: 8, data: new Uint8Array(64), cols: 20, rows: 4 };

  it('fills its cells, stretched', () => {
    stubCanvas();
    const seq = inlineImageSequence(makeFrame(tall), 1000, 24);
    expect(seq).toContain('width=20;height=4;preserveAspectRatio=0:');
    expect(drawn?.height).toBe(8);
  });

  it('is cut in cells past the last row, with the picture in proportion', () => {
    stubCanvas();
    // 1 pixel of room would cut a frame that had no cell size.
    const seq = inlineImageSequence(makeFrame(tall), 1, 3);
    expect(seq).toContain('width=20;height=3;preserveAspectRatio=0:');
    expect(drawn?.height).toBe(6);
  });

  it('keeps a pixel row of a picture cut to less than one', () => {
    stubCanvas();
    const frame = makeFrame({ width: 1, height: 1, data: new Uint8Array(4), cols: 20, rows: 3 });
    expect(inlineImageSequence(frame, 1000, 1)).toContain('width=20;height=1;');
    expect(drawn?.height).toBe(1);
  });

  it('draws nothing with no row left', () => {
    stubCanvas();
    expect(inlineImageSequence(makeFrame(tall), 1000, 0)).toBeNull();
  });
});

describe('inlineImageSequence', () => {
  it('turns an rgba frame into the iTerm2 sequence the ImageAddon decodes', () => {
    stubCanvas();
    const seq = inlineImageSequence(makeFrame());
    expect(seq).toBeTruthy();
    expect(seq?.startsWith('\x1b7\x1b[1;1H\x1b]1337;File=')).toBe(true);
    expect(seq?.endsWith(':cG5nLXB5dGhvbg==\x07\x1b8')).toBe(true);
    expect(seq).toContain('inline=1');
    // The addon ignores a File= without the decoded byte length.
    expect(seq).toContain(`;size=${atob('cG5nLXB5dGhvbg==').length};`);
    expect(seq).toContain('width=2px;height=2px');
    expect(drawn?.width).toBe(2);
    expect(drawn?.height).toBe(2);
    expect(Array.from(drawn?.pixels ?? [])).toEqual([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
  });

  it('places the image at the frame cell and restores the cursor', () => {
    stubCanvas();
    const seq = inlineImageSequence(makeFrame({ col: 5, row: 3 }));
    expect(seq).toBeTruthy();
    expect(seq?.startsWith('\x1b7\x1b[4;6H\x1b]1337;File=')).toBe(true);
    expect(seq?.endsWith('\x07\x1b8')).toBe(true);
  });

  it('refuses a non-rgba frame', () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    expect(inlineImageSequence(makeFrame({ format: 'png' }))).toBeNull();
    expect(warn).toHaveBeenCalled();
  });

  it('refuses a zero-extent frame', () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    expect(inlineImageSequence(makeFrame({ width: 0, height: 2 }))).toBeNull();
    expect(warn).toHaveBeenCalled();
  });

  it('refuses a payload shorter than the declared pixels', () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    expect(inlineImageSequence(makeFrame({ data: new Uint8Array(8) }))).toBeNull();
    expect(warn).toHaveBeenCalled();
  });
});

// The addon line-feeds once a row: a frame reaching past the screen scrolls it.
describe('a frame taller than the room below its row', () => {
  const draw = (maxHeight?: number) => {
    let height = 0;
    vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue({
      createImageData: (w: number, h: number) => ({ data: new Uint8ClampedArray(w * h * 4) }),
      putImageData: () => {},
    } as never);
    vi.spyOn(HTMLCanvasElement.prototype, 'toDataURL').mockImplementation(function (this: HTMLCanvasElement) {
      height = this.height;
      return 'data:image/png;base64,iVBORw0K';
    });
    const frame = { imageId: 1n, format: 'rgba', width: 2, height: 90, col: 0, row: 0, data: new Uint8Array(2 * 90 * 4) };
    const sequence = inlineImageSequence(frame as never, maxHeight);
    vi.restoreAllMocks();
    return [height, sequence !== null];
  };

  it('is cut to the room, and left out when there is none', () => {
    expect(draw()).toEqual([90, true]);
    expect(draw(80)).toEqual([80, true]);
    expect(draw(0)).toEqual([0, false]);
  });
});

// The server sends a frame for most images, also for ones xterm.js has drawn
// from the output, and none for some. Losing an image is worse than a redraw.
describe('LiveImages', () => {
  const SIXEL = '\x1bPq#0~~\x1b\\';
  const KITTY = '\x1b_Ga=T;AAAA\x1b\\';

  it('claims the frame of a Sixel or sized PNG the output carried, even split', () => {
    const images = new LiveImages();
    expect(images.claimFrame()).toBe(false);
    images.sawOutput(`a${SIXEL}b`);
    expect([images.claimFrame(), images.claimFrame()]).toEqual([true, false]);
    images.sawOutput('\x1b]1337;Fi');
    images.sawOutput('le=inline=1;size=4:iVBORw0K\x07');
    expect(images.claimFrame()).toBe(true);
  });

  it('a Sixel that got no frame does not hide a later Kitty image', () => {
    const images = new LiveImages();
    images.sawOutput(SIXEL);
    images.sawOutput(KITTY);
    expect(images.claimFrame()).toBe(false);
  });

  it('claims nothing once an image only the server can draw has appeared', () => {
    for (const undrawable of [
      KITTY,
      '\x1b]1337;File=inline=1:iVBOR\x07',
      '\x1b]1337;MultipartFile=inline=1;size=4\x07',
      '\x1b]1337;File=inline=1;size=4:UklGR\x07', // WebP
    ]) {
      const images = new LiveImages();
      images.sawOutput(undrawable);
      images.claimFrame();
      images.sawOutput(SIXEL); // its own frame may still be on the way
      expect(images.claimFrame(), JSON.stringify(undrawable)).toBe(false);
    }
  });

  it('forgets drawn images on a screen reset, and everything on a new session', () => {
    const images = new LiveImages();
    images.sawOutput(SIXEL);
    images.screenReset();
    expect(images.claimFrame()).toBe(false);
    images.sawOutput(KITTY);
    images.reset();
    images.sawOutput(SIXEL);
    expect(images.claimFrame()).toBe(true);
  });
});
