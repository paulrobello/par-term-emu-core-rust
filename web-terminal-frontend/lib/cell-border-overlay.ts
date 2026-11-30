/**
 * Draw a border grid over the xterm viewport with a 2D canvas.
 *
 * Every visible bordered cell runs the geometry engine with its four
 * neighbours, the rectangles are clipped to the cell, and the paint goes
 * out in layer order across the whole viewport: the outside fills (above
 * cell backgrounds, below everything else), the strokes below text, then
 * the strokes above text. Colours resolve against the theme the server sent
 * with `Connected`, so palette and default colours follow the theme.
 */
import { borderGeometry, layerRects, type BorderColor, type BorderLayer } from '@/lib/cell-border-geometry';
import type { BorderGrid } from '@/lib/cell-border-grid';

/** One fill in device pixels. */
export interface PaintCommand {
  kind: BorderLayer;
  x: number;
  y: number;
  w: number;
  h: number;
  /** A CSS colour. */
  fill: string;
  /** 0..=1 coverage. */
  alpha: number;
}

/** What the commands are issued to; the canvas adapter lives in the component. */
export interface Painter {
  clear(): void;
  fill(x: number, y: number, w: number, h: number, fill: string, alpha: number): void;
}

/** The viewport to paint: cell size in CSS pixels, `dpr` device pixels per CSS pixel. */
export interface View {
  viewportY: number;
  rows: number;
  cols: number;
  cellW: number;
  cellH: number;
  dpr: number;
}

const LAYERS: readonly BorderLayer[] = ['outside', 'below', 'above'];

/** The colours a border resolves against: the server's theme as `Connected`
 * carried it (`ThemeInfo` satisfies it). */
export interface BorderTheme {
  background?: { r: number; g: number; b: number };
  foreground?: { r: number; g: number; b: number };
  normal: { r: number; g: number; b: number }[];
  bright: { r: number; g: number; b: number }[];
}

/** The xterm 256-colour cube and greyscale ramp, for palette indexes 16..=255. */
function paletteColor(index: number): string {
  if (index < 16) return 'rgb(0,0,0)';
  if (index < 232) {
    const level = [0, 95, 135, 175, 215, 255];
    const n = index - 16;
    return `rgb(${level[Math.floor(n / 36)]},${level[Math.floor(n / 6) % 6]},${level[n % 6]})`;
  }
  const v = 8 + 10 * (index - 232);
  return `rgb(${v},${v},${v})`;
}

/** A wire colour as a CSS colour, resolved against the theme. */
export function resolveColor(color: BorderColor | undefined, theme: BorderTheme): string {
  const kind = color?.kind ?? 'default_fg';
  const value = color?.value ?? 0;
  switch (kind) {
    case 'rgb':
      return `rgb(${(value >> 16) & 0xff},${(value >> 8) & 0xff},${value & 0xff})`;
    case 'palette': {
      if (value >= 16) return paletteColor(value);
      const c = value < 8 ? theme.normal[value] : theme.bright[value - 8];
      return c ? `rgb(${c.r},${c.g},${c.b})` : 'rgb(0,0,0)';
    }
    case 'default_bg':
      return cssColor(theme.background, 'rgb(0,0,0)');
    default:
      return cssColor(theme.foreground, 'rgb(255,255,255)');
  }
}

function cssColor(c: { r: number; g: number; b: number } | undefined, fallback: string): string {
  return c ? `rgb(${c.r},${c.g},${c.b})` : fallback;
}

/** Every fill the viewport needs, in paint order. */
export function paintCommands(grid: BorderGrid, view: View, theme: BorderTheme): PaintCommand[] {
  const cellW = Math.max(1, Math.round(view.cellW * view.dpr));
  const cellH = Math.max(1, Math.round(view.cellH * view.dpr));
  const byLayer: Record<BorderLayer, PaintCommand[]> = { outside: [], below: [], above: [] };
  const originX = (col: number) => Math.round((col * view.cellW) * view.dpr);
  const originY = (row: number) => Math.round((row * view.cellH) * view.dpr);
  for (let v = 0; v < view.rows; v++) {
    const bufferRow = view.viewportY + v;
    for (let col = 0; col < view.cols; col++) {
      const set = grid.get(bufferRow, col);
      if (!set) continue;
      const neighbors = {
        left: col > 0 ? grid.get(bufferRow, col - 1) : undefined,
        right: col + 1 < view.cols ? grid.get(bufferRow, col + 1) : undefined,
        above: grid.get(bufferRow - 1, col),
        below: grid.get(bufferRow + 1, col),
      };
      const layered = layerRects(borderGeometry(set, neighbors, cellW, cellH), cellW, cellH);
      for (const layer of LAYERS) {
        for (const r of layered[layer]) {
          const color = r.paint.kind === 'outside' ? r.paint.color : r.paint.stroke.color;
          byLayer[layer].push({
            kind: layer,
            x: originX(col) + r.x,
            y: originY(v) + r.y,
            w: r.w,
            h: r.h,
            fill: resolveColor(color, theme),
            alpha: r.alpha / 255,
          });
        }
      }
    }
  }
  return byLayer.outside.concat(byLayer.below, byLayer.above);
}

/** Paint the viewport; an empty grid leaves the canvas untouched so the caller can skip clearing. */
export function drawCellBorders(grid: BorderGrid, view: View, theme: BorderTheme, painter: Painter): void {
  const commands = paintCommands(grid, view, theme);
  if (commands.length === 0) return;
  painter.clear();
  for (const c of commands) painter.fill(c.x, c.y, c.w, c.h, c.fill, c.alpha);
}
