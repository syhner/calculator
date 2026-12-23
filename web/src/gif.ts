/**
 * Zero-dependency GIF89a encoder and change-driven LCD recorder for the 128x64 display.
 *
 * Captures indexed 2-color (crisp) or 5-shade (grayscale) frames directly from
 * LcdRenderer, integer-upscales losslessly, crops unchanged regions to dirty-rect
 * subframes, and encodes variable-delay frames with standard GIF89a + LZW.
 */

import type { LcdIndexedFrame, RgbColor } from "./lcd";

export const GIF_SCALE = 4; // 128x64 -> 512x256 crisp integer pixels
const MIN_FRAME_INTERVAL_MS = 30; // ~33 fps cap (3 centiseconds; avoids 10 ms viewer clamps)
const MIN_DELAY_CS = 2; // 20 ms minimum frame delay for broad viewer compatibility
const MAX_DELAY_CS = 65535; // uint16 GIF delay ceiling (~655 s)
export const MAX_RECORDED_FRAMES = 2000;

export interface CapturedGifFrame {
  readonly width: number;
  readonly height: number;
  readonly palette: readonly RgbColor[];
  readonly pixels: Uint8Array;
  readonly timeMs: number;
}

export interface GifRecordingResult {
  readonly blob: Blob;
  readonly bytes: Uint8Array;
  readonly frameCount: number;
  readonly durationMs: number;
  readonly width: number;
  readonly height: number;
}

class ByteBuffer {
  private buf: Uint8Array;
  private len = 0;

  constructor(initialCapacity = 16384) {
    this.buf = new Uint8Array(initialCapacity);
  }

  private ensure(extra: number): void {
    const needed = this.len + extra;
    if (needed <= this.buf.length) return;
    let cap = this.buf.length;
    while (cap < needed) cap *= 2;
    const next = new Uint8Array(cap);
    next.set(this.buf.subarray(0, this.len));
    this.buf = next;
  }

  writeByte(b: number): void {
    this.ensure(1);
    this.buf[this.len++] = b & 0xff;
  }

  writeU16LE(v: number): void {
    this.ensure(2);
    this.buf[this.len++] = v & 0xff;
    this.buf[this.len++] = (v >>> 8) & 0xff;
  }

  writeAscii(s: string): void {
    this.ensure(s.length);
    for (let i = 0; i < s.length; i++) {
      this.buf[this.len++] = s.charCodeAt(i) & 0xff;
    }
  }

  writeBytes(src: Uint8Array, length = src.length): void {
    this.ensure(length);
    this.buf.set(src.subarray(0, length), this.len);
    this.len += length;
  }

  toUint8Array(): Uint8Array {
    return this.buf.slice(0, this.len);
  }
}

function palettesEqual(a: readonly RgbColor[], b: readonly RgbColor[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (a[i][0] !== b[i][0] || a[i][1] !== b[i][1] || a[i][2] !== b[i][2]) {
      return false;
    }
  }
  return true;
}

function pixelsEqual(a: Uint8Array, b: Uint8Array): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

function clonePalette(palette: readonly RgbColor[]): RgbColor[] {
  return palette.map((c) => [c[0], c[1], c[2]] as const);
}

function paletteBitDepth(colorCount: number): number {
  const clamped = Math.max(2, Math.min(256, colorCount));
  return Math.ceil(Math.log2(clamped));
}

function writeColorTable(out: ByteBuffer, palette: readonly RgbColor[], bits: number): void {
  const entries = 1 << bits;
  for (let i = 0; i < entries; i++) {
    const c = palette[i];
    if (c) {
      out.writeByte(c[0]);
      out.writeByte(c[1]);
      out.writeByte(c[2]);
    } else {
      out.writeByte(0);
      out.writeByte(0);
      out.writeByte(0);
    }
  }
}

interface DirtyRect {
  x: number;
  y: number;
  w: number;
  h: number;
}

function computeDirtyRect(
  prev: Uint8Array,
  curr: Uint8Array,
  width: number,
  height: number,
): DirtyRect | null {
  let minX = width;
  let minY = height;
  let maxX = -1;
  let maxY = -1;

  for (let y = 0; y < height; y++) {
    const row = y * width;
    for (let x = 0; x < width; x++) {
      if (prev[row + x] !== curr[row + x]) {
        if (x < minX) minX = x;
        if (x > maxX) maxX = x;
        if (y < minY) minY = y;
        if (y > maxY) maxY = y;
      }
    }
  }

  if (maxX < minX) return null;
  return { x: minX, y: minY, w: maxX - minX + 1, h: maxY - minY + 1 };
}

function extractScaledSubrect(
  pixels: Uint8Array,
  srcWidth: number,
  rect: DirtyRect,
  scale: number,
): Uint8Array {
  const outW = rect.w * scale;
  const outH = rect.h * scale;
  const out = new Uint8Array(outW * outH);

  for (let dy = 0; dy < rect.h; dy++) {
    const srcRow = (rect.y + dy) * srcWidth + rect.x;
    const dstRowStart = dy * scale * outW;
    for (let dx = 0; dx < rect.w; dx++) {
      const val = pixels[srcRow + dx];
      const dstX = dx * scale;
      for (let sx = 0; sx < scale; sx++) {
        out[dstRowStart + dstX + sx] = val;
      }
    }
    for (let sy = 1; sy < scale; sy++) {
      out.copyWithin(dstRowStart + sy * outW, dstRowStart, dstRowStart + outW);
    }
  }

  return out;
}

// Reusable open-addressed LZW hash table (avoids per-frame GC churn)
const LZW_HASH_SIZE = 8192;
const LZW_HASH_MASK = LZW_HASH_SIZE - 1;
const lzwKeys = new Int32Array(LZW_HASH_SIZE);
const lzwVals = new Int16Array(LZW_HASH_SIZE);
const lzwBlock = new Uint8Array(256);

function encodeLzw(out: ByteBuffer, indices: Uint8Array, minCodeSize: number): void {
  const clearCode = 1 << minCodeSize;
  const eoiCode = clearCode + 1;
  let nextCode = eoiCode + 1;
  let codeSize = minCodeSize + 1;
  let maxCodeForSize = 1 << codeSize;

  lzwKeys.fill(-1);
  out.writeByte(minCodeSize);

  let bitBuf = 0;
  let bitCount = 0;
  let blockLen = 0;

  const emitCode = (code: number, size: number) => {
    bitBuf |= code << bitCount;
    bitCount += size;
    while (bitCount >= 8) {
      lzwBlock[++blockLen] = bitBuf & 0xff;
      bitBuf >>>= 8;
      bitCount -= 8;
      if (blockLen === 255) {
        lzwBlock[0] = 255;
        out.writeBytes(lzwBlock, 256);
        blockLen = 0;
      }
    }
  };

  emitCode(clearCode, codeSize);

  if (indices.length > 0) {
    let prefix = indices[0];

    for (let i = 1; i < indices.length; i++) {
      const k = indices[i];
      const key = (prefix << 8) | k;
      let h = ((prefix << 4) ^ (k * 1009) ^ (prefix >>> 4)) & LZW_HASH_MASK;

      let found = -1;
      while (lzwKeys[h] !== -1) {
        if (lzwKeys[h] === key) {
          found = lzwVals[h];
          break;
        }
        h = (h + 1) & LZW_HASH_MASK;
      }

      if (found !== -1) {
        prefix = found;
      } else {
        emitCode(prefix, codeSize);
        if (nextCode < 4096) {
          lzwKeys[h] = key;
          lzwVals[h] = nextCode++;
          if (nextCode > maxCodeForSize && codeSize < 12) {
            codeSize++;
            maxCodeForSize = 1 << codeSize;
          }
        } else {
          emitCode(clearCode, codeSize);
          lzwKeys.fill(-1);
          nextCode = eoiCode + 1;
          codeSize = minCodeSize + 1;
          maxCodeForSize = 1 << codeSize;
        }
        prefix = k;
      }
    }

    emitCode(prefix, codeSize);
    // Match decoder's code-size bump after reading the final data code
    if (nextCode === maxCodeForSize && codeSize < 12) {
      codeSize++;
    }
  }

  emitCode(eoiCode, codeSize);

  if (bitCount > 0) {
    lzwBlock[++blockLen] = bitBuf & 0xff;
  }
  if (blockLen > 0) {
    lzwBlock[0] = blockLen;
    out.writeBytes(lzwBlock, blockLen + 1);
  }
  out.writeByte(0x00); // Sub-block terminator
}

function writeGifFrame(
  out: ByteBuffer,
  rect: DirtyRect,
  scale: number,
  pixels: Uint8Array,
  srcWidth: number,
  palette: readonly RgbColor[],
  useLocalColorTable: boolean,
  delayCs: number,
): void {
  const bits = paletteBitDepth(palette.length);
  const minCodeSize = Math.max(2, bits);
  const scaled = extractScaledSubrect(pixels, srcWidth, rect, scale);

  // Graphic Control Extension (disposal method 1 = do not dispose)
  out.writeByte(0x21);
  out.writeByte(0xf9);
  out.writeByte(0x04);
  out.writeByte(0x04);
  out.writeU16LE(delayCs);
  out.writeByte(0x00);
  out.writeByte(0x00);

  // Image Descriptor
  out.writeByte(0x2c);
  out.writeU16LE(rect.x * scale);
  out.writeU16LE(rect.y * scale);
  out.writeU16LE(rect.w * scale);
  out.writeU16LE(rect.h * scale);
  out.writeByte(useLocalColorTable ? 0x80 | (bits - 1) : 0x00);

  if (useLocalColorTable) {
    writeColorTable(out, palette, bits);
  }

  encodeLzw(out, scaled, minCodeSize);
}

/**
 * Encodes captured indexed LCD frames into a standard looping GIF89a byte array.
 */
export function encodeGif(
  frames: readonly CapturedGifFrame[],
  endTimeMs: number,
  scale = GIF_SCALE,
): Uint8Array {
  if (frames.length === 0) {
    throw new Error("Cannot encode GIF with zero frames");
  }

  const first = frames[0];
  const screenW = first.width * scale;
  const screenH = first.height * scale;
  const globalPalette = first.palette;
  const gctBits = paletteBitDepth(globalPalette.length);

  const out = new ByteBuffer(Math.max(16384, frames.length * 1024));

  // Header
  out.writeAscii("GIF89a");

  // Logical Screen Descriptor
  out.writeU16LE(screenW);
  out.writeU16LE(screenH);
  // Global Color Table flag (0x80) | 8-bit color resolution (0x70) | GCT size
  out.writeByte(0x80 | 0x70 | (gctBits - 1));
  out.writeByte(0x00); // Background color index
  out.writeByte(0x00); // Pixel aspect ratio

  // Global Color Table
  writeColorTable(out, globalPalette, gctBits);

  // NETSCAPE2.0 Application Extension (loop forever)
  out.writeByte(0x21);
  out.writeByte(0xff);
  out.writeByte(0x0b);
  out.writeAscii("NETSCAPE2.0");
  out.writeByte(0x03);
  out.writeByte(0x01);
  out.writeU16LE(0x0000);
  out.writeByte(0x00);

  const startMs = first.timeMs;
  let prevEndCs = 0;

  for (let i = 0; i < frames.length; i++) {
    const curr = frames[i];
    const nextMs = i + 1 < frames.length ? frames[i + 1].timeMs : Math.max(endTimeMs, curr.timeMs);
    const targetEndCs = Math.round(Math.max(0, nextMs - startMs) / 10);
    let remainingCs = Math.max(MIN_DELAY_CS, targetEndCs - prevEndCs);
    prevEndCs += remainingCs;

    const sameAsGlobal = palettesEqual(curr.palette, globalPalette);
    let rect: DirtyRect;
    if (i === 0 || !palettesEqual(curr.palette, frames[i - 1].palette)) {
      rect = { x: 0, y: 0, w: curr.width, h: curr.height };
    } else {
      rect =
        computeDirtyRect(frames[i - 1].pixels, curr.pixels, curr.width, curr.height) ?? {
          x: 0,
          y: 0,
          w: 1,
          h: 1,
        };
    }

    const firstChunkCs = Math.min(remainingCs, MAX_DELAY_CS);
    writeGifFrame(
      out,
      rect,
      scale,
      curr.pixels,
      curr.width,
      curr.palette,
      !sameAsGlobal,
      firstChunkCs,
    );
    remainingCs -= firstChunkCs;

    // Split ultra-long static holds (> 655.35 s) into 1x1 no-op chunks
    while (remainingCs > 0) {
      const chunkCs = Math.min(remainingCs, MAX_DELAY_CS);
      writeGifFrame(
        out,
        { x: 0, y: 0, w: 1, h: 1 },
        scale,
        curr.pixels,
        curr.width,
        curr.palette,
        !sameAsGlobal,
        chunkCs,
      );
      remainingCs -= chunkCs;
    }
  }

  // GIF Trailer
  out.writeByte(0x3b);
  return out.toUint8Array();
}

export type CaptureOutcome = "captured" | "unchanged" | "throttled" | "limit_reached";

export class GifRecorder {
  private recording = false;
  private startMs = 0;
  private lastCaptureMs = 0;
  private frames: CapturedGifFrame[] = [];
  private readonly scale: number;

  constructor(scale = GIF_SCALE) {
    this.scale = scale;
  }

  isRecording(): boolean {
    return this.recording;
  }

  getFrameCount(): number {
    return this.frames.length;
  }

  getElapsedMs(now = performance.now()): number {
    return this.recording ? Math.max(0, now - this.startMs) : 0;
  }

  start(initialFrame: LcdIndexedFrame, now = performance.now()): void {
    this.recording = true;
    this.startMs = now;
    this.lastCaptureMs = now;
    this.frames = [
      {
        width: initialFrame.width,
        height: initialFrame.height,
        palette: clonePalette(initialFrame.palette),
        pixels: initialFrame.pixels.slice(),
        timeMs: now,
      },
    ];
  }

  captureIfChanged(frame: LcdIndexedFrame, now = performance.now()): CaptureOutcome {
    if (!this.recording) return "unchanged";
    if (now - this.lastCaptureMs < MIN_FRAME_INTERVAL_MS) return "throttled";

    const prev = this.frames[this.frames.length - 1];
    if (palettesEqual(prev.palette, frame.palette) && pixelsEqual(prev.pixels, frame.pixels)) {
      return "unchanged";
    }

    if (this.frames.length >= MAX_RECORDED_FRAMES) {
      return "limit_reached";
    }

    this.frames.push({
      width: frame.width,
      height: frame.height,
      palette: clonePalette(frame.palette),
      pixels: frame.pixels.slice(),
      timeMs: now,
    });
    this.lastCaptureMs = now;
    return "captured";
  }

  stopRaw(now = performance.now()): {
    frames: CapturedGifFrame[];
    endTimeMs: number;
    durationMs: number;
    scale: number;
    width: number;
    height: number;
  } | null {
    if (!this.recording) return null;
    const captured = this.frames;
    const startMs = this.startMs;
    this.recording = false;
    this.frames = [];
    this.startMs = 0;
    this.lastCaptureMs = 0;

    if (captured.length === 0) return null;
    return {
      frames: captured,
      endTimeMs: now,
      durationMs: Math.max(MIN_DELAY_CS * 10, now - startMs),
      scale: this.scale,
      width: captured[0].width * this.scale,
      height: captured[0].height * this.scale,
    };
  }

  stop(now = performance.now()): GifRecordingResult | null {
    const raw = this.stopRaw(now);
    if (!raw) return null;
    const bytes = encodeGif(raw.frames, raw.endTimeMs, raw.scale);
    const blob = new Blob([bytes as BlobPart], { type: "image/gif" });
    return {
      blob,
      bytes,
      frameCount: raw.frames.length,
      durationMs: raw.durationMs,
      width: raw.width,
      height: raw.height,
    };
  }
}
