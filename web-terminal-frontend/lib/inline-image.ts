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
 *
 * `maxHeight` is the pixels left below that cell, and `maxRows` the rows: the
 * addon line-feeds once a row, so a taller image would scroll the screen, which
 * no restore undoes. `maxWidth` and `maxCols` are what is left to its right: the
 * addon drops an image over its pixel limit. A frame with a cell size fills
 * those cells and is cut in rows and columns, its pixels in the same proportion;
 * one without is cut in pixels.
 */
export function inlineImageSequence(
  frame: InlineImage,
  maxHeight = Infinity,
  maxRows = Infinity,
  maxWidth = Infinity,
  maxCols = Infinity,
): string | null {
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
  const { cols = 0, rows = 0 } = frame;
  const cells =
    cols > 0 && rows > 0
      ? { cols: Math.min(cols, maxCols), rows: Math.min(rows, maxRows) }
      : undefined;
  if (cells ? cells.rows < 1 || cells.cols < 1 : maxHeight < 1 || maxWidth < 1) return null;
  const canvas = document.createElement('canvas');
  canvas.width = cells
    ? Math.max(1, Math.round((frame.width * cells.cols) / cols))
    : Math.min(frame.width, maxWidth);
  canvas.height = cells
    ? Math.max(1, Math.round((frame.height * cells.rows) / rows))
    : Math.min(frame.height, maxHeight);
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
    canvasToItermSequence(canvas, cells) +
    '\x1b8'
  );
}

/**
 * Encode a canvas as the iTerm2 inline-image sequence — ESC ] 1337 ; File=
 * name=...;size=N;inline=1;width=Wpx;height=Hpx:<base64 png> BEL — which the
 * ImageAddon's iipSupport path decodes exactly like a locally placed image.
 * With `cells` the size is in cells, and the picture is stretched over them.
 */
export function canvasToItermSequence(
  canvas: HTMLCanvasElement,
  cells?: { cols: number; rows: number },
): string {
  const base64 = canvas
    .toDataURL('image/png')
    .slice('data:image/png;base64,'.length);
  const size = atob(base64).length; // the addon ignores a File= without it
  // Without preserveAspectRatio=0 the addon drops the height.
  const extent = cells
    ? `width=${cells.cols};height=${cells.rows};preserveAspectRatio=0`
    : `width=${canvas.width}px;height=${canvas.height}px`;
  return `\x1b]1337;File=name=${btoa('inline.png')};size=${size};inline=1;${extent}:${base64}\x07`;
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

// A sequence is classified by its start; image data is not kept.
const HEAD_CHARS = 4096;
const SEQUENCE_STOP = /[\x07\x18\x1a\x1b]/g;

/**
 * Finds the image commands that end in the output: Sixel, iTerm2 and Kitty.
 * xterm.js moves the cursor by its own cell size for the ones it draws, and
 * does nothing for a Kitty command, so after each the pane's screen differs.
 */
class ImageCommands {
  private type = '';
  private head: string | null = null;
  private held = '';
  private chunkedAction: string | null = null;

  /** Whether a command that changes the screen ends in `data`. */
  ended(data: string): boolean {
    const text = this.held + data;
    this.held = '';
    let ended = false;
    let at = 0;
    while (at < text.length) {
      if (this.head === null) {
        const esc = text.indexOf('\x1b', at);
        if (esc < 0) break;
        if (esc + 1 === text.length) {
          this.held = '\x1b';
          break;
        }
        this.type = text[esc + 1];
        if ('P]_'.includes(this.type)) this.head = '';
        at = esc + (this.head === null ? 1 : 2);
        continue;
      }
      SEQUENCE_STOP.lastIndex = at;
      const stop = SEQUENCE_STOP.exec(text)?.index ?? text.length;
      this.head += text.slice(at, Math.min(stop, at + HEAD_CHARS - this.head.length));
      if (stop === text.length) break;
      const bel = text[stop] === '\x07';
      if (bel && this.type !== ']') {
        at = stop + 1;
        continue;
      }
      if (text[stop] === '\x1b' && stop + 1 === text.length) {
        this.held = '\x1b';
        break;
      }
      // Anything but BEL or ST cuts the sequence off.
      const st = text[stop] === '\x1b' && text[stop + 1] === '\\';
      if ((bel || st) && this.changesScreen(this.head)) ended = true;
      this.head = null;
      at = st ? stop + 2 : bel || text[stop] !== '\x1b' ? stop + 1 : stop;
    }
    return ended;
  }

  private changesScreen(head: string): boolean {
    if (this.type === 'P') return /^[0-9;]*q/.test(head);
    if (this.type === ']') return /^1337;(?:FileEnd|File=(?:[^:]*;)?inline=1[;:])/.test(head);
    if (!head.startsWith('G')) return false;
    const keys = head.slice(1).split(';', 1)[0];
    // Later chunks of a transmission do not repeat its action.
    const action = /(?:^|,)a=(\w)/.exec(keys)?.[1] ?? this.chunkedAction ?? 't';
    const more = /(?:^|,)m=1(?:,|$)/.test(keys);
    this.chunkedAction = more ? action : null;
    // Queries and animation leave the cursor and the placements alone.
    return !more && !'qfac'.includes(action);
  }

  /** A new session. A refresh keeps the state: the sequence may still end. */
  reset(): void {
    this.head = null;
    this.held = '';
    this.chunkedAction = null;
  }
}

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
  private readonly commands = new ImageCommands();

  /** Whether the page's screen now differs from the pane's. */
  sawOutput(data: string): boolean {
    const text = this.carry + data;
    let end = 0;
    for (const match of text.matchAll(IMAGE_INTRODUCER)) {
      const [introducer, header, payload] = match;
      if (introducer.startsWith('\x1bP') || addonDraws(header, payload)) this.drawn += 1;
      else this.serverOnly = true;
      end = match.index + introducer.length;
    }
    this.carry = text.slice(Math.max(end, text.length - CARRY_CHARS));
    return this.commands.ended(data);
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
    this.commands.reset();
    this.serverOnly = false;
  }
}
