import { describe, expect, it } from "vitest";
import {
  encodeGif,
  GIF_SCALE,
  GifRecorder,
  MAX_RECORDED_FRAMES,
  type CapturedGifFrame,
} from "../gif";
import type { LcdIndexedFrame, RgbColor } from "../lcd";

const CLASSIC_PALETTE: readonly RgbColor[] = [
  [194, 201, 198],
  [18, 22, 26],
];

const BACKLIT_PALETTE: readonly RgbColor[] = [
  [212, 236, 248],
  [12, 24, 38],
];

const GRAYSCALE_5_PALETTE: readonly RgbColor[] = [
  [194, 201, 198],
  [150, 156, 155],
  [106, 112, 112],
  [62, 67, 69],
  [18, 22, 26],
];

interface ParsedGifFrame {
  disposal: number;
  delayCs: number;
  left: number;
  top: number;
  width: number;
  height: number;
  hasLocalColorTable: boolean;
  localColorTable: RgbColor[];
  minCodeSize: number;
  clearCount: number;
  pixels: Uint8Array;
}

interface ParsedGif {
  header: string;
  width: number;
  height: number;
  hasGlobalColorTable: boolean;
  globalColorTable: RgbColor[];
  netscapeLoopCount: number | null;
  frames: ParsedGifFrame[];
  hasTrailer: boolean;
  trailingBytes: number;
}

function readAscii(bytes: Uint8Array, offset: number, length: number): string {
  let out = "";
  for (let i = 0; i < length; i++) {
    out += String.fromCharCode(bytes[offset + i]);
  }
  return out;
}

function readU16LE(bytes: Uint8Array, offset: number): number {
  return bytes[offset] | (bytes[offset + 1] << 8);
}

function readColorTable(bytes: Uint8Array, offset: number, entries: number): RgbColor[] {
  const table: RgbColor[] = [];
  for (let i = 0; i < entries; i++) {
    const p = offset + i * 3;
    table.push([bytes[p], bytes[p + 1], bytes[p + 2]]);
  }
  return table;
}

function decodeLzw(
  compressed: Uint8Array,
  minCodeSize: number,
  expectedPixels: number,
): { pixels: Uint8Array; clearCount: number } {
  const clearCode = 1 << minCodeSize;
  const eoiCode = clearCode + 1;

  let codeSize = minCodeSize + 1;
  let nextCode = eoiCode + 1;
  let dict: number[][] = [];

  const resetDict = () => {
    dict = new Array(clearCode);
    for (let i = 0; i < clearCode; i++) {
      dict[i] = [i];
    }
    dict[clearCode] = [];
    dict[eoiCode] = [];
    codeSize = minCodeSize + 1;
    nextCode = eoiCode + 1;
  };
  resetDict();

  let bitPos = 0;
  const totalBits = compressed.length * 8;
  const readCode = (size: number): number => {
    let val = 0;
    for (let b = 0; b < size; b++) {
      const idx = bitPos + b;
      if (idx >= totalBits) {
        throw new Error("Unexpected EOF in LZW bitstream");
      }
      const bit = (compressed[idx >>> 3] >>> (idx & 7)) & 1;
      val |= bit << b;
    }
    bitPos += size;
    return val;
  };

  const out = new Uint8Array(expectedPixels);
  let outPos = 0;
  let clearCount = 0;
  let prevEntry: number[] | null = null;

  while (bitPos + codeSize <= totalBits) {
    const code = readCode(codeSize);
    if (code === clearCode) {
      clearCount++;
      resetDict();
      prevEntry = null;
      continue;
    }
    if (code === eoiCode) {
      break;
    }

    let entry: number[];
    if (code < dict.length && dict[code] !== undefined) {
      entry = dict[code];
    } else if (code === nextCode && prevEntry !== null) {
      entry = [...prevEntry, prevEntry[0]];
    } else {
      throw new Error(`Invalid LZW code ${code} (nextCode=${nextCode})`);
    }

    for (let i = 0; i < entry.length; i++) {
      out[outPos++] = entry[i];
    }

    if (prevEntry !== null && nextCode < 4096) {
      dict[nextCode++] = [...prevEntry, entry[0]];
      if (nextCode === 1 << codeSize && codeSize < 12) {
        codeSize++;
      }
    }
    prevEntry = entry;
  }

  return { pixels: out.subarray(0, outPos), clearCount };
}

function parseGif(bytes: Uint8Array): ParsedGif {
  let pos = 0;
  const header = readAscii(bytes, pos, 6);
  pos += 6;

  const width = readU16LE(bytes, pos);
  const height = readU16LE(bytes, pos + 2);
  const lsdPacked = bytes[pos + 4];
  pos += 7;

  const hasGlobalColorTable = (lsdPacked & 0x80) !== 0;
  const gctSize = hasGlobalColorTable ? 1 << ((lsdPacked & 0x07) + 1) : 0;
  const globalColorTable = hasGlobalColorTable ? readColorTable(bytes, pos, gctSize) : [];
  pos += gctSize * 3;

  let netscapeLoopCount: number | null = null;
  const frames: ParsedGifFrame[] = [];
  let pendingDelayCs = 0;
  let pendingDisposal = 0;
  let hasTrailer = false;

  while (pos < bytes.length) {
    const intro = bytes[pos++];
    if (intro === 0x3b) {
      hasTrailer = true;
      break;
    }
    if (intro === 0x21) {
      const label = bytes[pos++];
      if (label === 0xf9) {
        const blockSize = bytes[pos++];
        expect(blockSize).toBe(4);
        const packed = bytes[pos++];
        pendingDisposal = (packed >>> 2) & 0x07;
        pendingDelayCs = readU16LE(bytes, pos);
        pos += 2;
        pos += 1; // transparent color index
        expect(bytes[pos++]).toBe(0x00); // terminator
      } else if (label === 0xff) {
        const appLen = bytes[pos++];
        const appId = readAscii(bytes, pos, appLen);
        pos += appLen;
        const subBlocks: Uint8Array[] = [];
        while (bytes[pos] !== 0x00) {
          const len = bytes[pos++];
          subBlocks.push(bytes.subarray(pos, pos + len));
          pos += len;
        }
        pos++; // terminator
        if (appId === "NETSCAPE2.0" && subBlocks.length === 1 && subBlocks[0].length === 3) {
          expect(subBlocks[0][0]).toBe(0x01);
          netscapeLoopCount = readU16LE(subBlocks[0], 1);
        }
      } else {
        while (bytes[pos] !== 0x00) {
          pos += bytes[pos] + 1;
        }
        pos++;
      }
      continue;
    }

    if (intro === 0x2c) {
      const left = readU16LE(bytes, pos);
      const top = readU16LE(bytes, pos + 2);
      const frameW = readU16LE(bytes, pos + 4);
      const frameH = readU16LE(bytes, pos + 6);
      const packed = bytes[pos + 8];
      pos += 9;

      const hasLocalColorTable = (packed & 0x80) !== 0;
      const lctSize = hasLocalColorTable ? 1 << ((packed & 0x07) + 1) : 0;
      const localColorTable = hasLocalColorTable ? readColorTable(bytes, pos, lctSize) : [];
      pos += lctSize * 3;

      const minCodeSize = bytes[pos++];
      const chunks: Uint8Array[] = [];
      let totalLen = 0;
      while (bytes[pos] !== 0x00) {
        const len = bytes[pos++];
        chunks.push(bytes.subarray(pos, pos + len));
        totalLen += len;
        pos += len;
      }
      pos++; // sub-block terminator

      const compressed = new Uint8Array(totalLen);
      let off = 0;
      for (const c of chunks) {
        compressed.set(c, off);
        off += c.length;
      }

      const decoded = decodeLzw(compressed, minCodeSize, frameW * frameH);
      frames.push({
        disposal: pendingDisposal,
        delayCs: pendingDelayCs,
        left,
        top,
        width: frameW,
        height: frameH,
        hasLocalColorTable,
        localColorTable,
        minCodeSize,
        clearCount: decoded.clearCount,
        pixels: decoded.pixels,
      });
      pendingDelayCs = 0;
      pendingDisposal = 0;
      continue;
    }

    throw new Error(`Unexpected GIF block introducer 0x${intro.toString(16)} at offset ${pos - 1}`);
  }

  return {
    header,
    width,
    height,
    hasGlobalColorTable,
    globalColorTable,
    netscapeLoopCount,
    frames,
    hasTrailer,
    trailingBytes: bytes.length - pos,
  };
}

function makeFrame(
  pixels: Uint8Array,
  timeMs: number,
  palette: readonly RgbColor[] = CLASSIC_PALETTE,
  width = 128,
  height = 64,
): CapturedGifFrame {
  return { width, height, palette, pixels, timeMs };
}

describe("GIF89a encoder (gif.ts)", () => {
  it("writes valid GIF89a header, 128x64 logical screen descriptor, NETSCAPE2.0 loop, GCE, LZW, and 0x3B trailer", () => {
    const pixels = new Uint8Array(128 * 64);
    for (let y = 0; y < 64; y++) {
      for (let x = 0; x < 128; x++) {
        pixels[y * 128 + x] = (x < 64 ? 0 : 1);
      }
    }

    const bytes = encodeGif([makeFrame(pixels, 1000)], 1500, 1);
    const parsed = parseGif(bytes);

    expect(parsed.header).toBe("GIF89a");
    expect(parsed.width).toBe(128);
    expect(parsed.height).toBe(64);
    expect(parsed.hasGlobalColorTable).toBe(true);
    expect(parsed.globalColorTable).toEqual(CLASSIC_PALETTE);
    expect(parsed.netscapeLoopCount).toBe(0);
    expect(parsed.hasTrailer).toBe(true);
    expect(parsed.trailingBytes).toBe(0);
    expect(bytes[bytes.length - 1]).toBe(0x3b);

    expect(parsed.frames).toHaveLength(1);
    const f0 = parsed.frames[0];
    expect(f0.disposal).toBe(1);
    expect(f0.delayCs).toBe(50); // 500 ms -> 50 centiseconds
    expect(f0.left).toBe(0);
    expect(f0.top).toBe(0);
    expect(f0.width).toBe(128);
    expect(f0.height).toBe(64);
    expect(f0.hasLocalColorTable).toBe(false);
    expect(f0.minCodeSize).toBe(2);
    expect(f0.pixels).toEqual(pixels);
  });

  it("defaults to integer 4x upscaling (512x256) and throws on zero frames", () => {
    expect(() => encodeGif([], 0)).toThrow("Cannot encode GIF with zero frames");

    const pixels = new Uint8Array(128 * 64);
    pixels[0] = 1;
    pixels[128 * 64 - 1] = 1;

    const bytes = encodeGif([makeFrame(pixels, 0)], 0);
    const parsed = parseGif(bytes);

    expect(GIF_SCALE).toBe(4);
    expect(parsed.width).toBe(512);
    expect(parsed.height).toBe(256);
    expect(parsed.frames).toHaveLength(1);
    // Clamped to minimum 2 centiseconds (20 ms) when endTimeMs === startTimeMs
    expect(parsed.frames[0].delayCs).toBe(2);
    // Top-left 4x4 block should all be index 1; pixel (4, 0) should be index 0
    for (let sy = 0; sy < 4; sy++) {
      for (let sx = 0; sx < 4; sx++) {
        expect(parsed.frames[0].pixels[sy * 512 + sx]).toBe(1);
      }
    }
    expect(parsed.frames[0].pixels[4]).toBe(0);
    expect(parsed.frames[0].pixels[256 * 512 - 1]).toBe(1);
  });

  it("crops subsequent frames with the same palette to their dirty rectangle", () => {
    const f0Pixels = new Uint8Array(128 * 64);
    const f1Pixels = f0Pixels.slice();
    f1Pixels[10 * 128 + 20] = 1;
    f1Pixels[12 * 128 + 25] = 1;

    const bytes = encodeGif(
      [makeFrame(f0Pixels, 0), makeFrame(f1Pixels, 250)],
      600,
      2,
    );
    const parsed = parseGif(bytes);

    expect(parsed.frames).toHaveLength(2);
    expect(parsed.frames[0].delayCs).toBe(25);
    expect(parsed.frames[1].delayCs).toBe(35);

    const dirty = parsed.frames[1];
    expect(dirty.hasLocalColorTable).toBe(false);
    expect(dirty.left).toBe(20 * 2);
    expect(dirty.top).toBe(10 * 2);
    expect(dirty.width).toBe((25 - 20 + 1) * 2);
    expect(dirty.height).toBe((12 - 10 + 1) * 2);
    expect(dirty.pixels[0]).toBe(1);
    expect(dirty.pixels[dirty.pixels.length - 1]).toBe(1);
  });

  it("deduplicates identical consecutive frames via GifRecorder and merges their duration", () => {
    const recorder = new GifRecorder(1);
    const frameA: LcdIndexedFrame = {
      width: 128,
      height: 64,
      palette: CLASSIC_PALETTE,
      pixels: new Uint8Array(128 * 64),
    };
    const frameB: LcdIndexedFrame = {
      width: 128,
      height: 64,
      palette: CLASSIC_PALETTE,
      pixels: new Uint8Array(128 * 64),
    };
    frameB.pixels[5 * 128 + 5] = 1;

    expect(recorder.isRecording()).toBe(false);
    expect(recorder.stop(100)).toBeNull();

    recorder.start(frameA, 1000);
    expect(recorder.isRecording()).toBe(true);
    expect(recorder.getFrameCount()).toBe(1);

    // Within MIN_FRAME_INTERVAL_MS (30 ms) -> throttled even if pixels differ
    expect(recorder.captureIfChanged(frameB, 1015)).toBe("throttled");
    // Identical consecutive frames after interval -> unchanged (duration merges into frame 0)
    expect(recorder.captureIfChanged(frameA, 1100)).toBe("unchanged");
    expect(recorder.captureIfChanged(frameA, 1200)).toBe("unchanged");
    expect(recorder.getFrameCount()).toBe(1);

    // Mutate to frameB at t=1400 -> captured
    expect(recorder.captureIfChanged(frameB, 1400)).toBe("captured");
    expect(recorder.getFrameCount()).toBe(2);

    // More identical frameB polls -> unchanged (duration merges into frame 1)
    expect(recorder.captureIfChanged(frameB, 1600)).toBe("unchanged");
    expect(recorder.captureIfChanged(frameB, 1800)).toBe("unchanged");
    expect(recorder.getElapsedMs(1900)).toBe(900);

    const result = recorder.stop(1900);
    expect(result).not.toBeNull();
    expect(recorder.isRecording()).toBe(false);
    expect(result!.frameCount).toBe(2);
    expect(result!.durationMs).toBe(900);
    expect(result!.width).toBe(128);
    expect(result!.height).toBe(64);
    expect(result!.blob.type).toBe("image/gif");

    const parsed = parseGif(result!.bytes);
    expect(parsed.frames).toHaveLength(2);
    expect(parsed.frames[0].delayCs).toBe(40); // 1000 -> 1400 ms merged
    expect(parsed.frames[1].delayCs).toBe(50); // 1400 -> 1900 ms merged
  });

  it("handles palette transitions across classic, backlit, and 5-shade grayscale palettes", () => {
    const p0 = new Uint8Array(128 * 64);
    p0.fill(0);
    p0[0] = 1;

    const p2 = new Uint8Array(128 * 64);
    for (let i = 0; i < p2.length; i++) {
      p2[i] = i % 5; // All 5 grayscale shades (0..4)
    }

    const bytes = encodeGif(
      [
        makeFrame(p0, 0, CLASSIC_PALETTE),
        makeFrame(p0, 100, BACKLIT_PALETTE), // same pixels, different palette -> full frame + LCT
        makeFrame(p2, 200, GRAYSCALE_5_PALETTE), // 5-shade -> 8-entry (3-bit) LCT
        makeFrame(p0, 300, CLASSIC_PALETTE), // back to GCT -> full frame, no LCT
      ],
      400,
      1,
    );

    const parsed = parseGif(bytes);
    expect(parsed.globalColorTable).toEqual(CLASSIC_PALETTE);
    expect(parsed.frames).toHaveLength(4);

    // Frame 0: global classic palette
    expect(parsed.frames[0].hasLocalColorTable).toBe(false);
    expect(parsed.frames[0].pixels).toEqual(p0);

    // Frame 1: backlit LCT + full-frame redraw
    expect(parsed.frames[1].hasLocalColorTable).toBe(true);
    expect(parsed.frames[1].localColorTable).toEqual(BACKLIT_PALETTE);
    expect(parsed.frames[1].width).toBe(128);
    expect(parsed.frames[1].height).toBe(64);
    expect(parsed.frames[1].pixels).toEqual(p0);

    // Frame 2: 5-shade grayscale LCT (padded to 8 entries = 2^3) + minCodeSize 3
    expect(parsed.frames[2].hasLocalColorTable).toBe(true);
    expect(parsed.frames[2].localColorTable).toHaveLength(8);
    expect(parsed.frames[2].localColorTable.slice(0, 5)).toEqual(GRAYSCALE_5_PALETTE);
    expect(parsed.frames[2].localColorTable.slice(5)).toEqual([
      [0, 0, 0],
      [0, 0, 0],
      [0, 0, 0],
    ]);
    expect(parsed.frames[2].minCodeSize).toBe(3);
    expect(parsed.frames[2].pixels).toEqual(p2);

    // Frame 3: back to classic GCT -> no LCT, still full-frame redraw
    expect(parsed.frames[3].hasLocalColorTable).toBe(false);
    expect(parsed.frames[3].width).toBe(128);
    expect(parsed.frames[3].height).toBe(64);
    expect(parsed.frames[3].pixels).toEqual(p0);
  });

  it("splits ultra-long static holds (> 655.35s) into valid uint16 delay chunks", () => {
    const pixels = new Uint8Array(128 * 64);
    const bytes = encodeGif([makeFrame(pixels, 0)], 700_000, 1);
    const parsed = parseGif(bytes);

    expect(parsed.frames).toHaveLength(2);
    expect(parsed.frames[0].delayCs).toBe(65535);
    expect(parsed.frames[1].delayCs).toBe(70000 - 65535);
    expect(parsed.frames[1].width).toBe(1);
    expect(parsed.frames[1].height).toBe(1);
  });

  it("exercises LZW dictionary overflow and clear-code table reset on complex checkerboard & 8-bit frames", () => {
    // 1) High-entropy alternating checkerboard/LFSR 128x64 5-shade frame scaled 4x (512x256 = 131,072 pixels)
    const pixels5 = new Uint8Array(128 * 64);
    let state = 0x13579bdf;
    for (let y = 0; y < 64; y++) {
      for (let x = 0; x < 128; x++) {
        state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
        const checker = (x ^ y) & 1;
        pixels5[y * 128 + x] = checker ? (state >>> 28) % 5 : ((state >>> 24) + 1) % 5;
      }
    }

    const bytes5 = encodeGif([makeFrame(pixels5, 0, GRAYSCALE_5_PALETTE)], 100, GIF_SCALE);
    const parsed5 = parseGif(bytes5);

    expect(parsed5.frames).toHaveLength(1);
    // Initial clear code + at least one mid-stream clear code after hitting 4096 LZW codes
    expect(parsed5.frames[0].clearCount).toBeGreaterThan(1);
    expect(parsed5.frames[0].pixels.length).toBe(512 * 256);

    // Verify lossless pixel-exact match against 4x upscaled source
    for (let y = 0; y < 64; y++) {
      for (let x = 0; x < 128; x++) {
        const expected = pixels5[y * 128 + x];
        expect(parsed5.frames[0].pixels[y * 4 * 512 + x * 4]).toBe(expected);
        expect(parsed5.frames[0].pixels[(y * 4 + 3) * 512 + x * 4 + 3]).toBe(expected);
      }
    }

    // 2) 256-color (8-bit, minCodeSize=8 -> clearCode === 256) frame exercising clear code 256 reset
    const palette256: RgbColor[] = Array.from({ length: 256 }, (_, i) => [i, (i * 3) & 0xff, (255 - i) & 0xff]);
    const w = 128;
    const h = 128;
    const pixels256 = new Uint8Array(w * h);
    let rng = 0xdeadbeef;
    for (let i = 0; i < pixels256.length; i++) {
      rng = (Math.imul(rng, 1103515245) + 12345) >>> 0;
      pixels256[i] = (i & 1) === 0 ? (rng >>> 24) & 0xff : ((rng >>> 16) ^ i) & 0xff;
    }

    const bytes256 = encodeGif([makeFrame(pixels256, 0, palette256, w, h)], 100, 1);
    const parsed256 = parseGif(bytes256);

    expect(parsed256.frames).toHaveLength(1);
    expect(parsed256.frames[0].minCodeSize).toBe(8);
    expect(parsed256.frames[0].clearCount).toBeGreaterThan(1);
    expect(parsed256.frames[0].pixels).toEqual(pixels256);
    expect(MAX_RECORDED_FRAMES).toBeGreaterThan(0);
  });
});
