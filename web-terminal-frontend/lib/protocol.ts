/**
 * Protocol Buffers wire format handling for terminal streaming
 *
 * This module provides binary serialization using Protocol Buffers with
 * optional zlib compression for large payloads.
 *
 * Wire Format:
 * Each message is prefixed with a 1-byte header:
 * - 0x00: Uncompressed protobuf payload
 * - 0x01: Zlib-compressed protobuf payload
 *
 * Compression is applied automatically for payloads exceeding 1KB.
 */

import { create, toBinary, fromBinary } from '@bufbuild/protobuf';
import {
  ServerMessage,
  ServerMessageSchema,
  ClientMessage,
  ClientMessageSchema,
  InputSchema,
  CellBorderSupportSchema,
  ClientResizeSchema,
  PingSchema,
  RequestRefreshSchema,
  MouseInputSchema,
  FocusChangeSchema,
  PasteInputSchema,
  SubscribeSchema,
  UploadBeginSchema,
  UploadChunkSchema,
  UploadCommitSchema,
  UploadAbortSchema,
  type ThemeInfo,
} from './proto/terminal_pb';
import * as pako from 'pako';

/** Compression threshold in bytes (1KB) */
const COMPRESSION_THRESHOLD = 1024;

/*
 * The server sends its whole scrollback in the Connected frame and caps
 * nothing, so these must hold a truecolor replay of the default 10,000 lines
 * (tens of MiB inflated) while still bounding a hostile or broken peer.
 */
export const MAX_COMPRESSED_SIZE = 16 * 1024 * 1024;
export const MAX_DECOMPRESSED_SIZE = 64 * 1024 * 1024;

/** Wire format flags */
const FLAG_UNCOMPRESSED = 0x00;
const FLAG_COMPRESSED = 0x01;

/**
 * Encode a client message to binary format with optional compression
 */
export function encodeClientMessage(msg: ClientMessage): ArrayBuffer {
  const payload = toBinary(ClientMessageSchema, msg);

  if (payload.length > COMPRESSION_THRESHOLD) {
    const compressed = pako.deflate(payload);
    if (compressed.length < payload.length) {
      const result = new Uint8Array(compressed.length + 1);
      result[0] = FLAG_COMPRESSED;
      result.set(compressed, 1);
      return result.buffer;
    }
  }

  // Uncompressed
  const result = new Uint8Array(payload.length + 1);
  result[0] = FLAG_UNCOMPRESSED;
  result.set(payload, 1);
  return result.buffer;
}

/** Inflate a zlib stream, giving up as soon as the output passes `limit`. */
function inflateBounded(data: Uint8Array, limit: number): Uint8Array {
  const chunks: Uint8Array[] = [];
  let total = 0;
  const inflator = new pako.Inflate();
  inflator.onData = (chunk) => {
    const bytes = chunk as Uint8Array;
    total += bytes.length;
    if (total > limit) {
      throw new Error(`Decompressed payload too large: over ${limit} bytes`);
    }
    chunks.push(bytes.slice());
  };
  inflator.push(data, true);
  if (inflator.err || !inflator.ended) {
    throw new Error(`Decompression failed: ${inflator.msg || 'truncated stream'}`);
  }
  const out = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    out.set(chunk, offset);
    offset += chunk.length;
  }
  return out;
}

/**
 * Decode a server message from binary format
 * Includes protection against zip bomb attacks via size limits
 */
export function decodeServerMessage(data: ArrayBuffer): ServerMessage {
  const bytes = new Uint8Array(data);

  if (bytes.length === 0) {
    throw new Error('Empty message');
  }

  const flags = bytes[0];
  const payload = bytes.slice(1);

  let decoded: Uint8Array;

  if (flags & FLAG_COMPRESSED) {
    // Reject compressed payloads that are suspiciously large
    if (payload.length > MAX_COMPRESSED_SIZE) {
      throw new Error(`Compressed payload too large: ${payload.length} bytes (max ${MAX_COMPRESSED_SIZE})`);
    }

    decoded = inflateBounded(payload, MAX_DECOMPRESSED_SIZE);
  } else {
    // Uncompressed payload - still enforce size limit
    if (payload.length > MAX_DECOMPRESSED_SIZE) {
      throw new Error(`Payload too large: ${payload.length} bytes (max ${MAX_DECOMPRESSED_SIZE})`);
    }
    decoded = payload;
  }

  return fromBinary(ServerMessageSchema, decoded);
}

// =============================================================================
// Helper factories for creating client messages
// =============================================================================

/**
 * Create an input message from keyboard data
 */
export function createCellBorderSupportMessage(): ClientMessage {
  return create(ClientMessageSchema, {
    message: {
      case: 'cellBorderSupport',
      value: create(CellBorderSupportSchema, {
        features: 'pen,rect,half,center,palette,priority,style,round,outside,radius',
      }),
    },
  });
}

export function createInputMessage(data: string): ClientMessage {
  return createInputBytesMessage(new TextEncoder().encode(data));
}

/** Input that is already bytes (xterm's binary mouse reports). */
export function createInputBytesMessage(data: Uint8Array): ClientMessage {
  return create(ClientMessageSchema, {
    message: {
      case: 'input',
      value: create(InputSchema, { data }),
    },
  });
}

/**
 * Create a resize message
 */
export function createResizeMessage(cols: number, rows: number): ClientMessage {
  return create(ClientMessageSchema, {
    message: {
      case: 'resize',
      value: create(ClientResizeSchema, {
        cols,
        rows,
      }),
    },
  });
}

/**
 * Create a ping message for keepalive
 */
export function createPingMessage(): ClientMessage {
  return create(ClientMessageSchema, {
    message: {
      case: 'ping',
      value: create(PingSchema, {}),
    },
  });
}

/**
 * Create a refresh request message
 */
export function createRefreshMessage(): ClientMessage {
  return create(ClientMessageSchema, {
    message: {
      case: 'refresh',
      value: create(RequestRefreshSchema, {}),
    },
  });
}

/**
 * Create a mouse input message
 */
export function createMouseMessage(
  col: number,
  row: number,
  button: number,
  eventType: string,
  shift: boolean = false,
  ctrl: boolean = false,
  alt: boolean = false,
): ClientMessage {
  return create(ClientMessageSchema, {
    message: {
      case: 'mouse',
      value: create(MouseInputSchema, {
        col,
        row,
        button,
        eventType,
        shift,
        ctrl,
        alt,
      }),
    },
  });
}

/**
 * Create a focus change message
 */
export function createFocusMessage(focused: boolean): ClientMessage {
  return create(ClientMessageSchema, {
    message: {
      case: 'focus',
      value: create(FocusChangeSchema, { focused }),
    },
  });
}

/**
 * Create a paste input message
 */
export function createPasteMessage(content: string): ClientMessage {
  return create(ClientMessageSchema, {
    message: {
      case: 'paste',
      value: create(PasteInputSchema, { content }),
    },
  });
}

/**
 * Create a subscribe message for specific event types
 */
export function createSubscribeMessage(events: number[]): ClientMessage {
  return create(ClientMessageSchema, {
    message: {
      case: 'subscribe',
      value: create(SubscribeSchema, { events }),
    },
  });
}

/**
 * Create an upload_begin message: opens daemon-side staging for a file of
 * `totalBytes` bytes (capped client-side by lib/pane-upload.ts).
 */
export function createUploadBeginMessage(filename: string, totalBytes: number): ClientMessage {
  return create(ClientMessageSchema, {
    message: {
      case: 'uploadBegin',
      value: create(UploadBeginSchema, {
        filename,
        totalBytes: BigInt(totalBytes),
      }),
    },
  });
}

/**
 * Create an upload_chunk message carrying one staged chunk (at most the
 * 64 KiB per-chunk cap).
 */
export function createUploadChunkMessage(data: Uint8Array): ClientMessage {
  return create(ClientMessageSchema, {
    message: {
      case: 'uploadChunk',
      value: create(UploadChunkSchema, { data }),
    },
  });
}

/** A 1-based cell of the pane's screen. */
export interface DropCell {
  col: number;
  row: number;
}

/**
 * Create an upload_commit message: seals the staged upload and
 * bracket-pastes its materialized path into the session's pane.
 */
export function createUploadCommitMessage(cell?: DropCell): ClientMessage {
  return create(ClientMessageSchema, {
    message: {
      case: 'uploadCommit',
      value: create(UploadCommitSchema, cell ? { dropCol: cell.col, dropRow: cell.row } : {}),
    },
  });
}

/**
 * Create an upload_abort message: abandons the in-progress upload.
 */
export function createUploadAbortMessage(): ClientMessage {
  return create(ClientMessageSchema, {
    message: {
      case: 'uploadAbort',
      value: create(UploadAbortSchema, {}),
    },
  });
}

// =============================================================================
// Theme conversion helpers
// =============================================================================

/**
 * Convert a protobuf Color to an RGB hex string
 */
export function colorToHex(color: { r: number; g: number; b: number }): string {
  const toHex = (n: number) => n.toString(16).padStart(2, '0');
  return `#${toHex(color.r)}${toHex(color.g)}${toHex(color.b)}`;
}

/**
 * Convert a ThemeInfo to xterm.js theme options
 */
export function themeToXtermOptions(theme: ThemeInfo): Record<string, string> {
  const result: Record<string, string> = {
    background: theme.background ? colorToHex(theme.background) : '#000000',
    foreground: theme.foreground ? colorToHex(theme.foreground) : '#ffffff',
  };

  // Map normal colors (0-7)
  const normalNames = ['black', 'red', 'green', 'yellow', 'blue', 'magenta', 'cyan', 'white'];
  theme.normal.forEach((color, i) => {
    if (i < normalNames.length) {
      result[normalNames[i]] = colorToHex(color);
    }
  });

  // Map bright colors (8-15)
  const brightNames = [
    'brightBlack',
    'brightRed',
    'brightGreen',
    'brightYellow',
    'brightBlue',
    'brightMagenta',
    'brightCyan',
    'brightWhite',
  ];
  theme.bright.forEach((color, i) => {
    if (i < brightNames.length) {
      result[brightNames[i]] = colorToHex(color);
    }
  });

  return result;
}

// Re-export types for convenience
export type { ServerMessage, ClientMessage, ThemeInfo };
