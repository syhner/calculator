import { describe, expect, it } from "vitest";
import {
  formatSectorHexDump,
  formatUsbId,
  parseMscInfo,
  parseP7DeviceInfo,
  parseP7SendResult,
  parseUsbDeviceInfo,
  sanitizeCasioFilename,
} from "../virtual-usb";

const SAMPLE_DEVICE_OBJ = {
  vid: 0x07cf,
  pid: 0x6101,
  bcdDevice: 0x0200,
  deviceClass: 0x00,
  deviceSubclass: 0x00,
  deviceProtocol: 0x00,
  manufacturer: "CASIO",
  product: "CESG502",
  serial: "0001",
  configurationValue: 1,
  interfaceNumber: 0,
  interfaceClass: 0xff,
  interfaceSubclass: 0x00,
  interfaceProtocol: 0x00,
  bulkInEp: 2,
  bulkInMaxPacket: 512,
  bulkOutEp: 1,
  bulkOutMaxPacket: 512,
  interruptInEp: null,
  mode: "protocol7",
};

describe("formatUsbId (virtual-usb.ts)", () => {
  it("formats 16-bit USB IDs as uppercase 0xXXXX and handles edge inputs", () => {
    expect(formatUsbId(0x07cf)).toBe("0x07CF");
    expect(formatUsbId(0x6101)).toBe("0x6101");
    expect(formatUsbId(0)).toBe("0x0000");
    expect(formatUsbId(0xffff)).toBe("0xFFFF");
    expect(formatUsbId(0x12345)).toBe("0x2345");
    expect(formatUsbId(7.9)).toBe("0x0007");
    expect(formatUsbId(Number.NaN)).toBe("0x0000");
    expect(formatUsbId(Number.POSITIVE_INFINITY)).toBe("0x0000");
  });
});

describe("parseUsbDeviceInfo (virtual-usb.ts)", () => {
  it("parses valid USB descriptor JSON, derives missing hex IDs, and validates endpoints", () => {
    const parsed = parseUsbDeviceInfo(JSON.stringify(SAMPLE_DEVICE_OBJ));
    expect(parsed).toEqual({
      ...SAMPLE_DEVICE_OBJ,
      vidHex: "0x07CF",
      pidHex: "0x6101",
      mode: "protocol7",
    });

    // Mass storage mode + out-of-range endpoints rejected to null
    const mscDev = parseUsbDeviceInfo(
      JSON.stringify({
        vid: 0x07cf,
        vidHex: "0x07CF",
        pid: 0x6102,
        pidHex: "0x6102",
        bulkInEp: 16, // invalid (> 15)
        bulkOutEp: -1, // invalid (< 0)
        interruptInEp: 3.9, // truncated to 3
        mode: "mass_storage",
      }),
    );
    expect(mscDev?.mode).toBe("mass_storage");
    expect(mscDev?.bulkInEp).toBeNull();
    expect(mscDev?.bulkOutEp).toBeNull();
    expect(mscDev?.interruptInEp).toBe(3);

    // Unknown mode falls back to "unknown"
    const unknownMode = parseUsbDeviceInfo(JSON.stringify({ vid: 1, pid: 2, mode: "cdc" }));
    expect(unknownMode?.mode).toBe("unknown");
  });

  it("returns null for malformed JSON or invalid vid/pid", () => {
    expect(parseUsbDeviceInfo("{bad json")).toBeNull();
    expect(parseUsbDeviceInfo("null")).toBeNull();
    expect(parseUsbDeviceInfo("[]")).toBeNull();
    expect(parseUsbDeviceInfo(JSON.stringify({ vid: 0x07cf }))).toBeNull();
    expect(parseUsbDeviceInfo(JSON.stringify({ vid: -1, pid: 1 }))).toBeNull();
    expect(parseUsbDeviceInfo(JSON.stringify({ vid: 1, pid: 0x10000 }))).toBeNull();
  });
});

describe("parseP7DeviceInfo (virtual-usb.ts)", () => {
  it("parses both wrapped { device, p7 } and unwrapped standalone P7 JSON objects", () => {
    const p7Payload = {
      hwid: "Gy363007",
      cpu: "SH7305",
      romCapacityKb: 4096,
      ramCapacityKb: 512,
      osVersion: "02.09.0701",
      protocolVersion: "7.00",
      model: "fx-9860GII",
      rawStrings: ["Gy363007", 42, "02.09.0701"],
    };

    const wrapped = parseP7DeviceInfo(
      JSON.stringify({ device: SAMPLE_DEVICE_OBJ, p7: p7Payload }),
    );
    expect(wrapped).not.toBeNull();
    expect(wrapped?.hwid).toBe("Gy363007");
    expect(wrapped?.model).toBe("fx-9860GII");
    expect(wrapped?.romCapacityKb).toBe(4096);
    expect(wrapped?.ramCapacityKb).toBe(512);
    expect(wrapped?.rawStrings).toEqual(["Gy363007", "02.09.0701"]);
    expect(wrapped?.device?.vidHex).toBe("0x07CF");

    const unwrapped = parseP7DeviceInfo(
      JSON.stringify({
        model: "fx-9860GII",
        osVersion: "02.04.0701",
        romCapacityKb: -5, // clamped to 0
      }),
    );
    expect(unwrapped).toEqual({
      hwid: "",
      cpu: "",
      romCapacityKb: 0,
      ramCapacityKb: 0,
      osVersion: "02.04.0701",
      protocolVersion: "",
      model: "fx-9860GII",
      rawStrings: [],
    });
    expect(unwrapped?.device).toBeUndefined();
  });

  it("returns null on malformed JSON, missing identity fields, or invalid capacities", () => {
    expect(parseP7DeviceInfo("not-json")).toBeNull();
    expect(parseP7DeviceInfo("[]")).toBeNull();
    expect(parseP7DeviceInfo(JSON.stringify({ romCapacityKb: 4096 }))).toBeNull();
    expect(
      parseP7DeviceInfo(JSON.stringify({ hwid: "Gy363007", romCapacityKb: "4096" })),
    ).toBeNull();
    expect(
      parseP7DeviceInfo(JSON.stringify({ p7: { model: "fx-9860GII", ramCapacityKb: null } })),
    ).toBeNull();
  });
});

describe("parseP7SendResult (virtual-usb.ts)", () => {
  it("parses valid Protocol 7.00 send summaries and rejects invalid inputs", () => {
    expect(
      parseP7SendResult(
        JSON.stringify({ ok: true, storage: "fls0", filename: "DEMO.G1A", bytes: 4096.8 }),
      ),
    ).toEqual({
      ok: true,
      storage: "fls0",
      filename: "DEMO.G1A",
      bytes: 4096,
    });

    expect(parseP7SendResult(JSON.stringify({ ok: false, bytes: 0 }))).toEqual({
      ok: false,
      storage: "",
      filename: "",
      bytes: 0,
    });

    expect(parseP7SendResult("{")).toBeNull();
    expect(parseP7SendResult(JSON.stringify({ ok: "yes", bytes: 10 }))).toBeNull();
    expect(parseP7SendResult(JSON.stringify({ ok: true, bytes: -1 }))).toBeNull();
    expect(parseP7SendResult(JSON.stringify({ ok: true }))).toBeNull();
  });
});

describe("parseMscInfo (virtual-usb.ts)", () => {
  it("parses valid MSC/SCSI info, computes totalBytes, and rejects malformed payloads", () => {
    const valid = parseMscInfo(
      JSON.stringify({
        device: { ...SAMPLE_DEVICE_OBJ, mode: "mass_storage" },
        inquiry: {
          peripheralType: 0,
          removable: true,
          vendor: "CASIO",
          product: "fx-9860GII",
          revision: "1.00",
        },
        blockCount: 3072,
        blockSize: 512,
      }),
    );

    expect(valid).not.toBeNull();
    expect(valid?.device?.mode).toBe("mass_storage");
    expect(valid?.inquiry).toEqual({
      peripheralType: 0,
      removable: true,
      vendor: "CASIO",
      product: "fx-9860GII",
      revision: "1.00",
    });
    expect(valid?.blockCount).toBe(3072);
    expect(valid?.blockSize).toBe(512);
    expect(valid?.totalBytes).toBe(3072 * 512);

    // Without device descriptor
    const noDev = parseMscInfo(
      JSON.stringify({
        inquiry: { vendor: "CASIO" },
        blockCount: 10,
        blockSize: 512,
      }),
    );
    expect(noDev?.device).toBeNull();
    expect(noDev?.totalBytes).toBe(5120);

    // Invalid inputs
    expect(parseMscInfo("invalid")).toBeNull();
    expect(parseMscInfo(JSON.stringify({ blockCount: 10, blockSize: 512 }))).toBeNull();
    expect(
      parseMscInfo(JSON.stringify({ inquiry: { vendor: "CASIO" }, blockCount: -1, blockSize: 512 })),
    ).toBeNull();
    expect(
      parseMscInfo(JSON.stringify({ inquiry: { removable: true }, blockCount: 10, blockSize: 512 })),
    ).toBeNull();
  });
});

describe("sanitizeCasioFilename (virtual-usb.ts)", () => {
  it("normalizes arbitrary filenames into uppercase 8.3 Casio fls0 names", () => {
    expect(sanitizeCasioFilename("hello.g1a")).toBe("HELLO.G1A");
    expect(sanitizeCasioFilename("/path/to/my-cool_addin.g1a")).toBe("MY-COOL_.G1A");
    expect(sanitizeCasioFilename("C:\\Users\\test\\Space Name!.longext")).toBe("SPACENAM.LON");
    expect(sanitizeCasioFilename("verylongnamewithoutext")).toBe("VERYLONG");
    expect(sanitizeCasioFilename("a.b.c.g2a")).toBe("ABC.G2A");
    expect(sanitizeCasioFilename(".g1a")).toBe("FILE.G1A");
    expect(sanitizeCasioFilename("   ")).toBe("FILE");
    expect(sanitizeCasioFilename("!!!.???")).toBe("FILE");
  });
});

describe("formatSectorHexDump (virtual-usb.ts)", () => {
  it("formats 16-byte rows with 8-digit hex offsets, 8+8 hex split, and ASCII sidebar", () => {
    expect(formatSectorHexDump(new Uint8Array(0))).toBe("");

    // Full 16-byte row + 3-byte partial row starting at offset 0x200
    const bytes = new Uint8Array([
      0x00, 0x01, 0x41, 0x42, 0x43, 0x20, 0x7e, 0x7f, 0x80, 0x30, 0x31, 0x32, 0x33, 0x34, 0x35,
      0xff, 0x48, 0x69, 0x0a,
    ]);

    expect(formatSectorHexDump(bytes, 0x200)).toBe(
      [
        "00000200  00 01 41 42 43 20 7E 7F  80 30 31 32 33 34 35 FF  |..ABC ~..012345.|",
        "00000210  48 69 0A                                          |Hi.|",
      ].join("\n"),
    );

    // Negative / NaN baseOffset falls back to 0
    expect(formatSectorHexDump(new Uint8Array([0x41]), -16)).toBe(
      "00000000  41                                                |A|",
    );
    expect(formatSectorHexDump(new Uint8Array([0x42]), Number.NaN)).toBe(
      "00000000  42                                                |B|",
    );
  });
});
