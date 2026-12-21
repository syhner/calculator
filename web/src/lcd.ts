/**
 * 128x64 monochrome LCD renderer with authentic neutral silver-sage monochrome palette,
 * full-ink crisp pixels, contrast modulation, and LED backlight.
 */

const LCD_W = 128;
const LCD_H = 64;
const SCALE = 5; // 640x320 backing canvas -> crisp 320x160 CSS (exact 5x on 2x Retina)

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

export class LcdRenderer {
  private ctx: CanvasRenderingContext2D;
  private img: ImageData;
  private backlit = false;

  constructor(canvas: HTMLCanvasElement) {
    canvas.width = LCD_W * SCALE;
    canvas.height = LCD_H * SCALE;
    const ctx = canvas.getContext("2d");
    if (!ctx) throw new Error("2D canvas context unavailable");
    this.ctx = ctx;
    this.img = ctx.createImageData(canvas.width, canvas.height);
  }

  setBacklight(enabled: boolean): void {
    this.backlit = enabled;
  }

  isBacklit(): boolean {
    return this.backlit;
  }

  /**
   * Renders the packed framebuffer and returns the exact CSS background color
   * so the surrounding inactive LCD glass margin stays seamless.
   */
  render(packed: Uint8Array, displayOn: boolean, contrast = 39): string {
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

    for (let y = 0; y < LCD_H; y++) {
      const rowOff = y * 16;
      for (let x = 0; x < LCD_W; x++) {
        const on = displayOn && (packed[rowOff + (x >> 3)] & (0x80 >> (x & 7))) !== 0;

        for (let sy = 0; sy < SCALE; sy++) {
          const py = y * SCALE + sy;
          for (let sx = 0; sx < SCALE; sx++) {
            const px = x * SCALE + sx;
            const i = (py * stride + px) * 4;
            const c = on ? fg : bg;
            data[i] = c[0];
            data[i + 1] = c[1];
            data[i + 2] = c[2];
            data[i + 3] = 255;
          }
        }
      }
    }

    this.ctx.putImageData(this.img, 0, 0);
    return `rgb(${bg[0]}, ${bg[1]}, ${bg[2]})`;
  }
}
