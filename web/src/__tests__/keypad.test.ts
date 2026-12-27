import { describe, expect, it } from "vitest";
import {
  ALL_KEYS,
  buildPcKeyMap,
  KEYPAD_ROWS,
  renderKeypadHtml,
  resolveDpadDirection,
} from "../keypad";

describe("Calculator keypad definition (keypad.ts)", () => {
  it("defines 50 keys with unique ids and unique, valid SH7305 KEYSC matrix coordinates", () => {
    const flattened = KEYPAD_ROWS.flatMap((g) => g.keys);
    expect(ALL_KEYS).toHaveLength(50);
    expect(ALL_KEYS).toEqual(flattened);

    const seenIds = new Set<string>();
    const seenCoords = new Set<string>();
    const seenMatrixBits = new Set<string>();

    for (const key of ALL_KEYS) {
      expect(key.id.length).toBeGreaterThan(0);
      expect(key.label.length).toBeGreaterThan(0);
      expect(seenIds.has(key.id), `duplicate key id "${key.id}"`).toBe(false);
      seenIds.add(key.id);

      // SH7305 KEYSC hardware matrix: 10 rows (0..9) x 7 columns (0..6)
      expect(Number.isInteger(key.row)).toBe(true);
      expect(Number.isInteger(key.col)).toBe(true);
      expect(key.row).toBeGreaterThanOrEqual(0);
      expect(key.row).toBeLessThanOrEqual(9);
      expect(key.col).toBeGreaterThanOrEqual(0);
      expect(key.col).toBeLessThanOrEqual(6);

      const coordKey = `${key.row},${key.col}`;
      expect(seenCoords.has(coordKey), `duplicate matrix coordinate (${coordKey}) on "${key.id}"`).toBe(false);
      seenCoords.add(coordKey);

      // Verify KIUDATA word/bit mapping matches crates/sh7305/src/keysc.rs
      const word = key.row >> 1;
      const bit = key.col + ((key.row & 1) << 3);
      expect(word).toBeGreaterThanOrEqual(0);
      expect(word).toBeLessThanOrEqual(4);
      expect(bit).toBeGreaterThanOrEqual(0);
      expect(bit).toBeLessThanOrEqual(15);

      const bitKey = `${word}:${bit}`;
      expect(seenMatrixBits.has(bitKey), `duplicate KIUDATA bit (${bitKey}) on "${key.id}"`).toBe(false);
      seenMatrixBits.add(bitKey);

      // CSS grid placement is 1-based
      expect(key.gridCol).toBeGreaterThanOrEqual(1);
      expect(key.gridRow).toBeGreaterThanOrEqual(1);
    }

    // AC/ON sits at hardware (row = 0, col = 0) -> KIUDATA0 bit 0
    const ac = ALL_KEYS.find((k) => k.id === "ac");
    expect(ac).toBeDefined();
    expect(ac?.row).toBe(0);
    expect(ac?.col).toBe(0);
  });

  it("maps expected PC keyboard shortcuts cleanly without collisions", () => {
    const map = buildPcKeyMap();

    const declaredCount = ALL_KEYS.reduce((n, k) => n + (k.pcKeys?.length ?? 0), 0);
    expect(map.size).toBe(declaredCount);

    // Digits 0..9
    for (let d = 0; d <= 9; d++) {
      expect(map.get(String(d))?.id).toBe(`k${d}`);
    }

    // Function keys F1..F6
    for (let f = 1; f <= 6; f++) {
      expect(map.get(`F${f}`)?.id).toBe(`f${f}`);
    }

    // Arithmetic & punctuation operators
    expect(map.get("+")?.id).toBe("add");
    expect(map.get("-")?.id).toBe("sub");
    expect(map.get("*")?.id).toBe("mul");
    expect(map.get("/")?.id).toBe("div");
    expect(map.get(".")?.id).toBe("dot");
    expect(map.get("(")?.id).toBe("lparen");
    expect(map.get(")")?.id).toBe("rparen");
    expect(map.get(",")?.id).toBe("comma");
    expect(map.get("^")?.id).toBe("pow");

    // Navigation arrows
    expect(map.get("ArrowUp")?.id).toBe("up");
    expect(map.get("ArrowDown")?.id).toBe("down");
    expect(map.get("ArrowLeft")?.id).toBe("left");
    expect(map.get("ArrowRight")?.id).toBe("right");

    // Core control shortcuts
    expect(map.get("Enter")?.id).toBe("exe");
    expect(map.get("Escape")?.id).toBe("exit");
    expect(map.get("Backspace")?.id).toBe("del");
    expect(map.get("Delete")?.id).toBe("ac");
    expect(map.get("s")?.id).toBe("shift");
    expect(map.get("a")?.id).toBe("alpha");
    expect(map.get("m")?.id).toBe("menu");
    expect(map.get("o")?.id).toBe("optn");
    expect(map.get("v")?.id).toBe("vars");
    expect(map.get("x")?.id).toBe("xtt");
    expect(map.get("e")?.id).toBe("exp");
    expect(map.get("_")?.id).toBe("neg");
  });

  it("renders valid upper and lower HTML containing every key button and REPLAY D-pad", () => {
    const { upper, lower } = renderKeypadHtml();

    expect(upper).toContain('class="key-grid key-grid-fn"');
    expect(upper).toContain('class="key-grid key-grid-top"');
    expect(upper).toContain('class="replay-dpad"');
    expect(upper).toContain("REPLAY");

    expect(lower).toContain('class="key-grid key-grid-sci"');
    expect(lower).toContain('class="key-grid key-grid-num"');

    const extractButtonIds = (html: string): string[] => {
      const ids: string[] = [];
      const re = /<button\b[^>]*\bdata-key-id="([^"]+)"[^>]*>/g;
      let match: RegExpExecArray | null;
      while ((match = re.exec(html)) !== null) {
        ids.push(match[1]);
      }
      return ids;
    };

    const upperIds = extractButtonIds(upper);
    const lowerIds = extractButtonIds(lower);

    const expectedUpperIds = KEYPAD_ROWS.filter((g) => g.section === "fn" || g.section === "top")
      .flatMap((g) => g.keys)
      .map((k) => k.id)
      .sort();
    const expectedLowerIds = KEYPAD_ROWS.filter((g) => g.section === "sci" || g.section === "num")
      .flatMap((g) => g.keys)
      .map((k) => k.id)
      .sort();

    expect(upperIds.slice().sort()).toEqual(expectedUpperIds);
    expect(lowerIds.slice().sort()).toEqual(expectedLowerIds);
    expect(upperIds.length + lowerIds.length).toBe(ALL_KEYS.length);

    // Nav buttons render directional SVG arrows with dpad-* classes
    for (const dir of ["up", "down", "left", "right"]) {
      expect(upper).toContain(`dpad-${dir}`);
      expect(upper).toContain(`aria-label="${dir}"`);
    }

    // HTML escaping handles quote character in exp key's alphaLabel (`"`)
    expect(lower).toContain('<span class="legend-alpha">&quot;</span>');
  });

  it("resolves circular REPLAY D-pad coordinates into cardinal directions with center deadzone", () => {
    const r = 50;

    // Invalid / zero radius and center deadzone
    expect(resolveDpadDirection(10, 0, 0)).toBeNull();
    expect(resolveDpadDirection(10, 0, -5)).toBeNull();
    expect(resolveDpadDirection(0, 0, r)).toBeNull();
    expect(resolveDpadDirection(5, 5, r)).toBeNull(); // hypot ~7.07 < 8 (16% of 50)

    // Four cardinal wedges (including off-axis taps inside the 45-degree quadrant)
    expect(resolveDpadDirection(0, -30, r)).toBe("up");
    expect(resolveDpadDirection(15, -30, r)).toBe("up");
    expect(resolveDpadDirection(-15, -30, r)).toBe("up");

    expect(resolveDpadDirection(0, 30, r)).toBe("down");
    expect(resolveDpadDirection(15, 30, r)).toBe("down");
    expect(resolveDpadDirection(-15, 30, r)).toBe("down");

    expect(resolveDpadDirection(-30, 0, r)).toBe("left");
    expect(resolveDpadDirection(-30, 15, r)).toBe("left");
    expect(resolveDpadDirection(-30, -15, r)).toBe("left");

    expect(resolveDpadDirection(30, 0, r)).toBe("right");
    expect(resolveDpadDirection(30, 15, r)).toBe("right");
    expect(resolveDpadDirection(30, -15, r)).toBe("right");

    // Diagonal tie breaks deterministically to horizontal
    expect(resolveDpadDirection(20, -20, r)).toBe("right");
    expect(resolveDpadDirection(-20, 20, r)).toBe("left");
  });
});
