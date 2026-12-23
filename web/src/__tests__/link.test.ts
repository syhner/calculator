import { afterEach, describe, expect, it } from "vitest";
import {
  formatAsciiChunk,
  formatByteCount,
  formatHexDump,
  formatHexDumpRows,
  isWebSerialSupported,
  parseHexBytes,
  type NavigatorWithSerial,
} from "../link";

describe("parseHexBytes (link.ts)", () => {
  it("parses space, comma, semicolon, and whitespace-separated hex tokens", () => {
    const res = parseHexBytes("  5A a5, 0D;0a\tFF\n00 ");
    expect(res).toEqual({
      ok: true,
      bytes: new Uint8Array([0x5a, 0xa5, 0x0d, 0x0a, 0xff, 0x00]),
    });
  });

  it("supports 0x/0X prefixes, single-nibble tokens, and contiguous even-length hex runs", () => {
    expect(parseHexBytes("0x5a 0X01 0xAB")).toEqual({
      ok: true,
      bytes: new Uint8Array([0x5a, 0x01, 0xab]),
    });

    expect(parseHexBytes("0 5 a F")).toEqual({
      ok: true,
      bytes: new Uint8Array([0x00, 0x05, 0x0a, 0x0f]),
    });

    expect(parseHexBytes("DEADBEEF 0x01020304")).toEqual({
      ok: true,
      bytes: new Uint8Array([0xde, 0xad, 0xbe, 0xef, 0x01, 0x02, 0x03, 0x04]),
    });
  });

  it("rejects empty input, non-hex tokens, and odd-length multi-byte tokens", () => {
    const empty = parseHexBytes("   \t\n  ");
    expect(empty.ok).toBe(false);
    if (!empty.ok) expect(empty.error).toContain("Enter one or more hex bytes");

    const invalid = parseHexBytes("5A ZZ 01");
    expect(invalid.ok).toBe(false);
    if (!invalid.ok) expect(invalid.error).toContain('"ZZ"');

    const barePrefix = parseHexBytes("0x");
    expect(barePrefix.ok).toBe(false);

    const odd = parseHexBytes("5A 123");
    expect(odd.ok).toBe(false);
    if (!odd.ok) expect(odd.error).toContain("odd number of digits");

    const oddPrefixed = parseHexBytes("0xABCDE");
    expect(oddPrefixed.ok).toBe(false);
    if (!oddPrefixed.ok) expect(oddPrefixed.error).toContain("odd number of digits");
  });
});

describe("formatAsciiChunk, formatHexDumpRows, and formatHexDump (link.ts)", () => {
  it("renders printable ASCII 0x20..0x7E verbatim and replaces control/high bytes with dots", () => {
    expect(formatAsciiChunk(new Uint8Array(0))).toBe("");
    const sample = new Uint8Array([
      0x00, 0x0a, 0x0d, 0x1f, 0x20, 0x41, 0x7a, 0x7e, 0x7f, 0x80, 0xff,
    ]);
    expect(formatAsciiChunk(sample)).toBe(".... Az~...");
  });

  it("formats hex dump rows with proper padding, wrapping, and custom row widths", () => {
    expect(formatHexDumpRows(new Uint8Array(0))).toEqual([]);
    expect(formatHexDump(new Uint8Array(0))).toBe("");

    // Partial single row with default width 16 (hex column width = 16*3 - 1 = 47)
    const hello = new Uint8Array([0x48, 0x69, 0x21, 0x0d, 0x0a]);
    const rows = formatHexDumpRows(hello);
    expect(rows).toHaveLength(1);
    expect(rows[0]!.hex).toBe("48 69 21 0D 0A".padEnd(47, " "));
    expect(rows[0]!.hex).toHaveLength(47);
    expect(rows[0]!.ascii).toBe("Hi!..");
    expect(formatHexDump(hello)).toBe(`${rows[0]!.hex}  Hi!..`);

    // Multi-row dump with custom width 4 (hex column width = 4*3 - 1 = 11)
    const sixBytes = new Uint8Array([0x00, 0x41, 0x42, 0x7f, 0x30, 0xff]);
    const rows4 = formatHexDumpRows(sixBytes, 4);
    expect(rows4).toEqual([
      { hex: "00 41 42 7F", ascii: ".AB." },
      { hex: "30 FF      ", ascii: "0." },
    ]);
    expect(formatHexDump(sixBytes, 4)).toBe("00 41 42 7F  .AB.\n30 FF        0.");

    // Full 16-byte row + 2-byte spillover
    const eighteen = new Uint8Array(18);
    for (let i = 0; i < 18; i++) eighteen[i] = 0x30 + i;
    const rows16 = formatHexDumpRows(eighteen);
    expect(rows16).toHaveLength(2);
    expect(rows16[0]!.hex).toHaveLength(47);
    expect(rows16[1]!.hex).toHaveLength(47);
    expect(rows16[0]!.ascii).toBe("0123456789:;<=>?");
    expect(rows16[1]!.ascii).toBe("@A");

    // Non-positive bytesPerRow clamps to 1 byte per row
    expect(formatHexDumpRows(new Uint8Array([0x41, 0x42]), 0)).toEqual([
      { hex: "41", ascii: "A" },
      { hex: "42", ascii: "B" },
    ]);
  });
});

describe("formatByteCount (link.ts)", () => {
  it("formats bytes, KiB, and MiB thresholds accurately", () => {
    expect(formatByteCount(0)).toBe("0 B");
    expect(formatByteCount(1)).toBe("1 B");
    expect(formatByteCount(1023)).toBe("1023 B");
    expect(formatByteCount(1024)).toBe("1.0 KiB");
    expect(formatByteCount(1536)).toBe("1.5 KiB");
    expect(formatByteCount(1024 * 1024 - 1)).toBe("1024.0 KiB");
    expect(formatByteCount(1024 * 1024)).toBe("1.00 MiB");
    expect(formatByteCount(4 * 1024 * 1024)).toBe("4.00 MiB");
  });
});

describe("isWebSerialSupported (link.ts)", () => {
  const nav = navigator as NavigatorWithSerial;
  const originalSerialDescriptor = Object.getOwnPropertyDescriptor(nav, "serial");

  afterEach(() => {
    if (originalSerialDescriptor) {
      Object.defineProperty(nav, "serial", originalSerialDescriptor);
    } else {
      delete nav.serial;
    }
  });

  it("returns false when navigator.serial is absent or lacks requestPort()", () => {
    delete nav.serial;
    expect(isWebSerialSupported()).toBe(false);

    Object.defineProperty(nav, "serial", {
      value: {},
      configurable: true,
      writable: true,
    });
    expect(isWebSerialSupported()).toBe(false);
  });

  it("returns true when navigator.serial.requestPort is a function", () => {
    Object.defineProperty(nav, "serial", {
      value: {
        requestPort: async () => {
          throw new Error("stub");
        },
      },
      configurable: true,
      writable: true,
    });
    expect(isWebSerialSupported()).toBe(true);
  });
});
