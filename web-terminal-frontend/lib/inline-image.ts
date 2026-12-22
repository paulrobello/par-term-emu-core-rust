/**
 * Inline-image frame rendering for the web terminal.
 *
 * A ServerMessage::InlineImage is the render half of the inline-image
 * path: the xterm ImageAddon has no programmatic ingest, so the frame is
 * re-materialized as the iTerm2 inline-image sequence and written to the
 * terminal — the addon decodes and draws it through the same machinery a
 * locally decoded image uses. Only "rgba" frames render; other formats are
 * logged and skipped.
 */

import type { InlineImage } from '@/lib/proto/terminal_pb';

/** Only format tag this renderer decodes: the wire carries store pixels. */
export const INLINE_IMAGE_FORMAT = 'rgba';

/**
 * Build the iTerm2 `File=` sequence for a frame, or `null` for a frame
 * this renderer does not render (wrong format, zero pixel extent, or a
 * payload shorter than the declared pixels).
 *
 * The frame carries the cell position the graphics store holds, so the
 * sequence saves the cursor, moves it to the frame's cell (VT rows/cols are
 * 1-indexed), draws, and restores: the addon draws at the current cursor,
 * and the save/restore pair leaves the live cursor where the stream had it.
 */
export function inlineImageSequence(frame: InlineImage): string | null {
  const expected = frame.width * frame.height * 4;
  if (frame.format !== INLINE_IMAGE_FORMAT) {
    console.warn(
      `Inline image ${frame.imageId}: format '${frame.format}' is not ` +
        `${INLINE_IMAGE_FORMAT}; not rendered`,
    );
    return null;
  }
  if (frame.width === 0 || frame.height === 0) {
    console.warn(`Inline image ${frame.imageId}: zero pixel extent; not rendered`);
    return null;
  }
  if (frame.data.length < expected) {
    console.warn(
      `Inline image ${frame.imageId}: ${frame.data.length} bytes for ` +
        `${expected}; not rendered`,
    );
    return null;
  }
  const canvas = document.createElement('canvas');
  canvas.width = frame.width;
  canvas.height = frame.height;
  const ctx = canvas.getContext('2d');
  if (!ctx) {
    console.warn(`Inline image ${frame.imageId}: no 2d context; not rendered`);
    return null;
  }
  const imageData = ctx.createImageData(frame.width, frame.height);
  imageData.data.set(frame.data.subarray(0, expected));
  ctx.putImageData(imageData, 0, 0);
  return (
    `\x1b7\x1b[${frame.row + 1};${frame.col + 1}H` +
    canvasToItermSequence(canvas) +
    '\x1b8'
  );
}

/**
 * Encode a canvas as the iTerm2 inline-image sequence — ESC ] 1337 ; File=
 * name=...;size=N;inline=1;width=Wpx;height=Hpx:<base64 png> BEL — which the
 * ImageAddon's iipSupport path decodes exactly like a locally placed image.
 */
export function canvasToItermSequence(canvas: HTMLCanvasElement): string {
  const base64 = canvas
    .toDataURL('image/png')
    .slice('data:image/png;base64,'.length);
  const size = atob(base64).length; // the addon ignores a File= without it
  return (
    `\x1b]1337;File=name=${btoa('inline.png')};size=${size};inline=1;` +
    `width=${canvas.width}px;height=${canvas.height}px:${base64}\x07`
  );
}

// Image introducers in the output: Sixel, a complete iTerm2 File= header with
// the start of its payload, iTerm2 multipart, and Kitty.
const IMAGE_INTRODUCER =
  /\x1bP[0-9;]*q|\x1b\]1337;File=([^:\x07\x1b]*):([^\x07\x1b]{5})|\x1b\]1337;MultipartFile=|\x1b_G/g;
// The ImageAddon draws PNG, JPEG and GIF, inline, with a declared size.
const DRAWN_PAYLOAD = /^(iVBOR|\/9j\/|R0lGO)/;
const ADDON_IIP_SIZE_LIMIT = 20_000_000;
// Longest header that may be cut off at the end of an output chunk.
const CARRY_CHARS = 4096;

function addonDraws(header: string | undefined, payload: string): boolean {
  if (header === undefined) return false;
  const size = Number(/(?:^|;)size=(\d+)/.exec(header)?.[1] ?? 0);
  return /(?:^|;)inline=1(?:;|$)/.test(header) && size > 0 && size <= ADDON_IIP_SIZE_LIMIT && DRAWN_PAYLOAD.test(payload);
}

/**
 * Counts the images xterm.js draws from the live output, to skip the server's
 * frame for the same image (which may land on a row that has since scrolled).
 *
 * A frame cannot be matched to its image, and the server sends none for some
 * images, so a count can be left over. It must never hide an image only a
 * frame can show: once the output carries one (Kitty, multipart, or a File=
 * the addon refuses), no frame is skipped again in this session. Drawing an
 * image twice is the accepted cost.
 */
export class LiveImages {
  private carry = '';
  private drawn = 0;
  private serverOnly = false;

  sawOutput(data: string): void {
    const text = this.carry + data;
    let end = 0;
    for (const match of text.matchAll(IMAGE_INTRODUCER)) {
      const [introducer, header, payload] = match;
      if (introducer.startsWith('\x1bP') || addonDraws(header, payload)) this.drawn += 1;
      else this.serverOnly = true;
      end = match.index + introducer.length;
    }
    this.carry = text.slice(Math.max(end, text.length - CARRY_CHARS));
  }

  /** Whether the next frame's image is already on screen. */
  claimFrame(): boolean {
    if (this.serverOnly || this.drawn === 0) return false;
    this.drawn -= 1;
    return true;
  }

  /** The screen was rebuilt: nothing drawn earlier is still on it. */
  screenReset(): void {
    this.carry = '';
    this.drawn = 0;
  }

  /** A new session. */
  reset(): void {
    this.screenReset();
    this.serverOnly = false;
  }
}
