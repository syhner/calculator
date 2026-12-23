/**
 * 128x64 monochrome LCD renderer with authentic neutral silver-sage monochrome palette,
 * crisp & frame-blended grayscale modes, contrast modulation, and LED backlight.
 */

export const LCD_WIDTH = 128;
export const LCD_HEIGHT = 64;
const LCD_W = LCD_WIDTH;
const LCD_H = LCD_HEIGHT;
const LCD_PIXELS = LCD_W * LCD_H;
const SCALE = 5; // 640x320 backing canvas -> crisp 320x160 CSS (exact 5x on 2x Retina)
const GRAYSCALE_FRAMES = 4;
const LCD_MODE_STORAGE_KEY = "sh7305-lcd-mode";

export type LcdMode = "crisp" | "grayscale";
export type RgbColor = readonly [number, number, number];

export interface LcdIndexedFrame {
  readonly width: number;
  readonly height: number;
  readonly palette: readonly RgbColor[];
  readonly pixels: Uint8Array;
}

interface Palette {
  bg: [number, number, number];
  fg: [number, number, number];
}

// Neutral cool silver-sage reflective LCD (matches USB Power Graphic 2 glass)
const PALETTE_CLASSIC: Palette = {
  bg: [194, 201, 198],
  fg: [18, 22, 26],
};

// Crisp pale ice-blue LED backlight
const PALETTE_BACKLIT: Palette = {
  bg: [212, 236, 248],
  fg: [12, 24, 38],
};

function loadPersistedMode(): LcdMode {
  try {
    return window.localStorage.getItem(LCD_MODE_STORAGE_KEY) === "grayscale" ? "grayscale" : "crisp";
  } catch {
    return "crisp";
  }
}

function savePersistedMode(mode: LcdMode): void {
  try {
    window.localStorage.setItem(LCD_MODE_STORAGE_KEY, mode);
  } catch {
    // Ignore storage quota / privacy mode errors
  }
}

export class LcdRenderer {
  private canvas: HTMLCanvasElement;
  private ctx: CanvasRenderingContext2D;
  private img: ImageData;
  private backlit = false;
  private mode: LcdMode;

  // Rolling 4-frame ring buffer for flicker-free multi-shade grayscale add-ins
  private ring: Uint8Array[] = Array.from({ length: GRAYSCALE_FRAMES }, () => new Uint8Array(LCD_PIXELS));
  private pixelSum = new Uint8Array(LCD_PIXELS);
  private ringIndex = 0;
  private ringPrimed = false;

  // Latest rendered 128x64 indexed pixels & palette (single source of truth for GIF capture)
  private lastPixels = new Uint8Array(LCD_PIXELS);
  private lastPalette: RgbColor[] = [PALETTE_CLASSIC.bg, PALETTE_CLASSIC.fg];

  constructor(canvas: HTMLCanvasElement) {
    this.canvas = canvas;
    canvas.width = LCD_W * SCALE;
    canvas.height = LCD_H * SCALE;
    const ctx = canvas.getContext("2d");
    if (!ctx) throw new Error("2D canvas context unavailable");
    this.ctx = ctx;
    this.img = ctx.createImageData(canvas.width, canvas.height);
    this.mode = loadPersistedMode();
  }

  setBacklight(enabled: boolean): void {
    this.backlit = enabled;
  }

  isBacklit(): boolean {
    return this.backlit;
  }

  setMode(mode: LcdMode): void {
    if (this.mode === mode) return;
    this.mode = mode;
    this.resetHistory();
    savePersistedMode(mode);
  }

  getMode(): LcdMode {
    return this.mode;
  }

  /** Clears the grayscale frame-blending history (e.g. on reset or ROM/state load). */
  resetHistory(): void {
    this.ringPrimed = false;
    this.ringIndex = 0;
  }

  /** Returns a read-only view of the latest rendered 128x64 indexed frame & palette. */
  getCurrentFrame(): LcdIndexedFrame {
    return {
      width: LCD_W,
      height: LCD_H,
      palette: this.lastPalette,
      pixels: this.lastPixels,
    };
  }

  /** Captures the current rendered LCD canvas as a crisp PNG Blob. */
  capturePngBlob(): Promise<Blob> {
    return new Promise((resolve, reject) => {
      this.canvas.toBlob((blob) => {
        if (blob) {
          resolve(blob);
        } else {
          reject(new Error("Failed to encode LCD screenshot as PNG"));
        }
      }, "image/png");
    });
  }

  /** Captures a compact 128x64 PNG data URL thumbnail for savestate slots. */
  captureThumbnailDataUrl(): string {
    const thumb = document.createElement("canvas");
    thumb.width = LCD_W;
    thumb.height = LCD_H;
    const tctx = thumb.getContext("2d");
    if (!tctx) return this.canvas.toDataURL("image/png");
    tctx.imageSmoothingEnabled = false;
    tctx.drawImage(this.canvas, 0, 0, LCD_W, LCD_H);
    return thumb.toDataURL("image/png");
  }

  /**
   * Renders the packed framebuffer and returns the exact CSS background color
   * so the surrounding inactive LCD glass margin stays seamless.
   */
  render(packed: Uint8Array, displayOn: boolean, contrast = 39, sampleFrame = true): string {
    const pal = this.backlit ? PALETTE_BACKLIT : PALETTE_CLASSIC;
    // Casio T6K11 contrast (R6) centers around 39 (0x27).
    const delta = Math.max(-16, Math.min(16, contrast - 39));
    const fgBlend = delta < 0 ? Math.max(0.35, 1.0 + delta * 0.04) : 1.0;
    const bgDarken = delta > 0 ? Math.min(0.25, delta * 0.016) : 0;

    const bg: [number, number, number] = [
      Math.round(pal.bg[0] * (1 - bgDarken)),
      Math.round(pal.bg[1] * (1 - bgDarken)),
      Math.round(pal.bg[2] * (1 - bgDarken)),
    ];
    const fg: [number, number, number] = [
      Math.round(bg[0] + (pal.fg[0] - bg[0]) * fgBlend),
      Math.round(bg[1] + (pal.fg[1] - bg[1]) * fgBlend),
      Math.round(bg[2] + (pal.fg[2] - bg[2]) * fgBlend),
    ];

    const data = this.img.data;
    const stride = LCD_W * SCALE;

    if (this.mode === "grayscale") {
      if (!this.ringPrimed) {
        for (let y = 0; y < LCD_H; y++) {
          const rowOff = y * 16;
          const pixRow = y * LCD_W;
          for (let x = 0; x < LCD_W; x++) {
            const bit = displayOn && (packed[rowOff + (x >> 3)] & (0x80 >> (x & 7))) !== 0 ? 1 : 0;
            const idx = pixRow + x;
            for (let f = 0; f < GRAYSCALE_FRAMES; f++) {
              this.ring[f][idx] = bit;
            }
            this.pixelSum[idx] = bit * GRAYSCALE_FRAMES;
          }
        }
        this.ringIndex = 0;
        this.ringPrimed = true;
      } else if (sampleFrame) {
        const slot = this.ring[this.ringIndex];
        for (let y = 0; y < LCD_H; y++) {
          const rowOff = y * 16;
          const pixRow = y * LCD_W;
          for (let x = 0; x < LCD_W; x++) {
            const bit = displayOn && (packed[rowOff + (x >> 3)] & (0x80 >> (x & 7))) !== 0 ? 1 : 0;
            const idx = pixRow + x;
            this.pixelSum[idx] += bit - slot[idx];
            slot[idx] = bit;
          }
        }
        this.ringIndex = (this.ringIndex + 1) % GRAYSCALE_FRAMES;
      }

      // Precompute interpolated RGB shades for intensities 0..GRAYSCALE_FRAMES
      const shades: [number, number, number][] = [];
      for (let level = 0; level <= GRAYSCALE_FRAMES; level++) {
        const t = level / GRAYSCALE_FRAMES;
        shades.push([
          Math.round(bg[0] + (fg[0] - bg[0]) * t),
          Math.round(bg[1] + (fg[1] - bg[1]) * t),
          Math.round(bg[2] + (fg[2] - bg[2]) * t),
        ]);
      }

      this.lastPalette = shades;
      this.lastPixels.set(this.pixelSum);

      for (let y = 0; y < LCD_H; y++) {
        const pixRow = y * LCD_W;
        for (let x = 0; x < LCD_W; x++) {
          const c = shades[this.pixelSum[pixRow + x]];
          for (let sy = 0; sy < SCALE; sy++) {
            const py = y * SCALE + sy;
            for (let sx = 0; sx < SCALE; sx++) {
              const px = x * SCALE + sx;
              const i = (py * stride + px) * 4;
              data[i] = c[0];
              data[i + 1] = c[1];
              data[i + 2] = c[2];
              data[i + 3] = 255;
            }
          }
        }
      }
    } else {
      this.lastPalette = [bg, fg];
      for (let y = 0; y < LCD_H; y++) {
        const rowOff = y * 16;
        const pixRow = y * LCD_W;
        for (let x = 0; x < LCD_W; x++) {
          const on = displayOn && (packed[rowOff + (x >> 3)] & (0x80 >> (x & 7))) !== 0;
          this.lastPixels[pixRow + x] = on ? 1 : 0;
          const c = on ? fg : bg;

          for (let sy = 0; sy < SCALE; sy++) {
            const py = y * SCALE + sy;
            for (let sx = 0; sx < SCALE; sx++) {
              const px = x * SCALE + sx;
              const i = (py * stride + px) * 4;
              data[i] = c[0];
              data[i + 1] = c[1];
              data[i + 2] = c[2];
              data[i + 3] = 255;
            }
          }
        }
      }
    }

    this.ctx.putImageData(this.img, 0, 0);
    return `rgb(${bg[0]}, ${bg[1]}, ${bg[2]})`;
  }
}
