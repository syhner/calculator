import { describe, expect, it } from "vitest";
import {
  buildP7DataPacket,
  buildP7Packet,
  buildP7UploadAndRunCommand,
  CASIO_PID,
  CASIO_VID,
  checksumP7,
  crc32Ieee,
  escapeP7,
  hexUpper,
  parseDeviceInfo,
  suggestRomFilename,
  unescapeP7,
} from "../usb-dump";

const ascii = (s: string) => new TextEncoder().encode(s);
const toAscii = (bytes: Uint8Array) => new TextDecoder().decode(bytes);

describe("IEEE 802.3 CRC32 (usb-dump.ts)", () => {
  it("matches standard IEEE 802.3 CRC32 test vectors", () => {
    expect(crc32Ieee(ascii("123456789"))).toBe(0xcbf43926);
    expect(crc32Ieee(new Uint8Array(0))).toBe(0x00000000);
    expect(crc32Ieee(new Uint8Array([0x00]))).toBe(0xd202ef8d);
    expect(crc32Ieee(new Uint8Array([0xff]))).toBe(0xff000000);
    expect(crc32Ieee(new Uint8Array([0x00, 0x00, 0x00, 0x00]))).toBe(0x2144df1c);

    const allBytes = new Uint8Array(256);
    for (let i = 0; i < 256; i++) allBytes[i] = i;
    expect(crc32Ieee(allBytes)).toBe(0x29058c73);
  });
});

describe("Protocol 7.00 escaping, checksums, and packet framing (usb-dump.ts)", () => {
  it("formats uppercase unsigned hex strings with zero padding", () => {
    expect(CASIO_VID).toBe(0x07cf);
    expect(CASIO_PID).toBe(0x6101);
    expect(hexUpper(0x0a, 2)).toBe("0A");
    expect(hexUpper(0x123, 4)).toBe("0123");
    expect(hexUpper(0xa8030000, 8)).toBe("A8030000");
    expect(hexUpper(-1, 8)).toBe("FFFFFFFF");
  });

  it("roundtrips all 256 byte values through Protocol 7.00 0x5C escaping", () => {
    const allBytes = new Uint8Array(256);
    for (let i = 0; i < 256; i++) allBytes[i] = i;

    const escaped = escapeP7(allBytes);
    // 32 control bytes (0x00..0x1F) + 1 backslash (0x5C) expand by +1 byte each
    expect(escaped.length).toBe(256 + 33);

    // No raw control byte 0x00..0x1F may appear on the wire
    for (let i = 0; i < escaped.length; i++) {
      expect(escaped[i]).toBeGreaterThanOrEqual(0x20);
    }

    // Spot-check specific escape sequences
    expect(escapeP7(new Uint8Array([0x00, 0x1f, 0x20, 0x5c, 0x7e, 0xff]))).toEqual(
      new Uint8Array([0x5c, 0x20, 0x5c, 0x3f, 0x20, 0x5c, 0x5c, 0x7e, 0xff]),
    );

    expect(unescapeP7(escaped)).toEqual(allBytes);
    expect(unescapeP7(new Uint8Array(0))).toEqual(new Uint8Array(0));
    expect(() => unescapeP7(new Uint8Array([0x41, 0x5c]))).toThrow("Truncated 0x5C escape sequence");
  });

  it("computes Protocol 7.00 two's-complement 8-bit checksums", () => {
    // Packet body: [type=0x05, '0', '0', '0'] -> sum('0','0','0') = 0x90 -> -0x90 & 0xFF = 0x70
    const checkPktPrefix = new Uint8Array([0x05, 0x30, 0x30, 0x30]);
    expect(checksumP7(checkPktPrefix)).toBe(0x70);
    expect(checksumP7(checkPktPrefix, 1, 4)).toBe(0x70);

    // Sum + checksum == 0 mod 256
    const sample = ascii("5610004ABCD");
    const cs = checksumP7(sample, 0, sample.length);
    let sum = 0;
    for (const b of sample) sum = (sum + b) & 0xff;
    expect((sum + cs) & 0xff).toBe(0);
  });

  it("builds basic and extended Protocol 7.00 packets with valid framing and checksums", () => {
    // Basic check packet: 0x05 "00" "0" "70"
    const basic = buildP7Packet(0x05, "00");
    expect(basic).toEqual(new Uint8Array([0x05, 0x30, 0x30, 0x30, 0x37, 0x30]));

    // Extended packet with raw payload needing escaping
    const payload = new Uint8Array([0x00, 0x5c, 0x41]);
    const ext = buildP7Packet(0x01, "ab", payload);
    expect(ext[0]).toBe(0x01);
    expect(toAscii(ext.subarray(1, 3))).toBe("AB"); // uppercased subtype
    expect(ext[3]).toBe(0x31); // EX = '1'
    expect(toAscii(ext.subarray(4, 8))).toBe("0005"); // escaped length: 5C 20 5C 5C 41
    const wireData = ext.subarray(8, 13);
    expect(unescapeP7(wireData)).toEqual(payload);
    const expectedCs = hexUpper(checksumP7(ext, 1, ext.length - 2), 2);
    expect(toAscii(ext.subarray(ext.length - 2))).toBe(expectedCs);

    // Invalid subtype length
    expect(() => buildP7Packet(0x01, "5")).toThrow("subtype must be 2 hex chars");
    expect(() => buildP7Packet(0x01, "123")).toThrow("subtype must be 2 hex chars");
  });

  it("builds Command 0x56 Upload-and-Run and Data packets accurately", () => {
    const cmd = buildP7UploadAndRunCommand(0x00000400, 0xa8030000, 0xa8030000);
    expect(cmd[0]).toBe(0x01);
    expect(toAscii(cmd.subarray(1, 4))).toBe("561");
    expect(toAscii(cmd.subarray(4, 8))).toBe("0018"); // 24 ASCII hex chars
    expect(toAscii(cmd.subarray(8, 32))).toBe("00000400A8030000A8030000");
    expect(toAscii(cmd.subarray(32, 34))).toBe(hexUpper(checksumP7(cmd, 1, 32), 2));

    const chunk = new Uint8Array([0x00, 0x09, 0x5c, 0xfe, 0x10]);
    const dataPkt = buildP7DataPacket("56", 4, 2, chunk);
    expect(dataPkt[0]).toBe(0x02);
    expect(toAscii(dataPkt.subarray(1, 4))).toBe("561");
    const wireLen = Number.parseInt(toAscii(dataPkt.subarray(4, 8)), 16);
    expect(wireLen).toBe(8 + escapeP7(chunk).length);
    // 8-byte ASCII tp/cp header (0004 0002) + escaped chunk
    expect(toAscii(dataPkt.subarray(8, 16))).toBe("00040002");
    expect(unescapeP7(dataPkt.subarray(16, 8 + wireLen))).toEqual(chunk);
    expect(toAscii(dataPkt.subarray(dataPkt.length - 2))).toBe(
      hexUpper(checksumP7(dataPkt, 1, dataPkt.length - 2), 2),
    );
  });
});

describe("Device info parsing and ROM filename suggestion (usb-dump.ts)", () => {
  it("extracts model, hardware ID, and OS version (last XX.YY.ZZZZ) from EACK payload", () => {
    const eack = new Uint8Array([
      ...ascii("Gy363007"),
      0x00,
      ...ascii("01.02.0000"), // bootcode version
      0x00,
      ...ascii("fx-9860GII"),
      0x00,
      ...ascii("02.09.0701"), // OS version
      0x00,
    ]);

    const info = parseDeviceInfo(eack);
    expect(info.model).toBe("fx-9860GII");
    expect(info.osVersion).toBe("02.09.0701");
    expect(info.rawStrings).toContain("01.02.0000");
    expect(info.rawStrings).toContain("02.09.0701");
    expect(suggestRomFilename(info)).toBe("fx-9860gii-02.09.0701.rom");
  });

  it("falls back to hardware ID or default filename when explicit model/version are absent", () => {
    const hwidOnly = new Uint8Array([...ascii("Gy363007"), 0x00, 0x01, ...ascii("02.04.0701")]);
    const info = parseDeviceInfo(hwidOnly);
    expect(info.model).toBe("fx-9860GII (Gy363007)");
    expect(info.osVersion).toBe("02.04.0701");
    expect(suggestRomFilename(info)).toBe("fx-9860gii-02.04.0701.rom");

    const emptyInfo = parseDeviceInfo(new Uint8Array(0));
    expect(emptyInfo.model).toBe("fx-9860GII");
    expect(emptyInfo.osVersion).toBe("");
    expect(suggestRomFilename(emptyInfo)).toBe("fx-9860gii.rom");
    expect(suggestRomFilename(undefined)).toBe("fx9860gii.rom");
  });
});
