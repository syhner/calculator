/**
 * Client-side Casio fx-9860GII (SH7305) ROM extraction over WebUSB.
 *
 * Stage 1 (Protocol 7.00):
 *   Connects to `07cf:6101` (CESG502) in `F1: DataTrans` mode, performs the Casio vendor
 *   handshake, checks the link (`0x05`), reads optional device info (`0x01`), and uploads
 *   a tiny read-only SH-4A stub into uncached RAM (`0xA803_0000`) via Command `0x56`.
 *   No flash sectors or `fls0` storage files are ever written.
 *
 * Stage 2 (ROM Stream):
 *   Reconnects to the running RAM stub, sends `"DMP?"`, streams the full 4 MiB NOR flash
 *   with `"SHRM"` header and `"DONE"` IEEE 802.3 CRC32 verification footer, then sends `'K'`
 *   so the calculator detaches USB and reboots cleanly.
 */

export const CASIO_VID = 0x07cf;
export const CASIO_PID = 0x6101;

const P7_TYPE_CMD = 0x01;
const P7_TYPE_DATA = 0x02;
const P7_TYPE_CHECK = 0x05;
const P7_TYPE_ACK = 0x06;
const P7_TYPE_NAK = 0x15;
const P7_TYPE_TERM = 0x18;

const P7_CHUNK_RAW_BYTES = 256;
const DUMPER_HANDSHAKE = new Uint8Array([0x44, 0x4d, 0x50, 0x3f]); // "DMP?"
const DUMPER_ACK = new Uint8Array([0x4b]); // 'K'

// Minimal WebUSB type definitions (zero extra @types dependency).
export interface WebUsbEndpoint {
  endpointNumber: number;
  direction: "in" | "out";
  type: "bulk" | "interrupt" | "isochronous";
  packetSize: number;
}

export interface WebUsbAlternateInterface {
  alternateSetting: number;
  endpoints: WebUsbEndpoint[];
}

export interface WebUsbInterface {
  interfaceNumber: number;
  alternates: WebUsbAlternateInterface[];
}

export interface WebUsbConfiguration {
  configurationValue: number;
  interfaces: WebUsbInterface[];
}

export interface WebUsbDevice {
  vendorId: number;
  productId: number;
  productName?: string;
  manufacturerName?: string;
  serialNumber?: string;
  opened: boolean;
  configuration: WebUsbConfiguration | null;
  open(): Promise<void>;
  close(): Promise<void>;
  selectConfiguration(configurationValue: number): Promise<void>;
  claimInterface(interfaceNumber: number): Promise<void>;
  releaseInterface(interfaceNumber: number): Promise<void>;
  clearHalt(direction: "in" | "out", endpointNumber: number): Promise<void>;
  controlTransferOut(setup: {
    requestType: "standard" | "class" | "vendor";
    recipient: "device" | "interface" | "endpoint" | "other";
    request: number;
    value: number;
    index: number;
  }): Promise<{ status: string }>;
  transferOut(
    endpointNumber: number,
    data: BufferSource,
  ): Promise<{ bytesWritten: number; status: string }>;
  transferIn(
    endpointNumber: number,
    length: number,
  ): Promise<{ data?: DataView; status: string }>;
}

interface WebUsbConnectionEvent extends Event {
  device: WebUsbDevice;
}

interface WebUsbApi extends EventTarget {
  requestDevice(options: {
    filters: Array<{ vendorId?: number; productId?: number }>;
  }): Promise<WebUsbDevice>;
  getDevices(): Promise<WebUsbDevice[]>;
}

function getWebUsb(): WebUsbApi | null {
  const nav = navigator as Navigator & { usb?: WebUsbApi };
  return nav.usb ?? null;
}

export function isWebUsbSupported(): boolean {
  return getWebUsb() !== null;
}

export interface CalcDeviceInfo {
  model: string;
  osVersion: string;
  rawStrings: string[];
}

export interface DumpProgress {
  phase:
    | "connecting"
    | "handshaking"
    | "uploading"
    | "reconnecting"
    | "awaiting_reconnect"
    | "streaming"
    | "verifying"
    | "done";
  message: string;
  bytesDone: number;
  bytesTotal: number;
  bytesPerSec: number;
  deviceInfo?: CalcDeviceInfo;
}

export interface DumpResult {
  bytes: Uint8Array;
  crc32: number;
  filename: string;
  deviceInfo?: CalcDeviceInfo;
}

// ---------------------------------------------------------------------------
// Pure Protocol 7.00 & CRC32 utilities (exported for unit tests)
// ---------------------------------------------------------------------------

export function hexUpper(value: number, width: number): string {
  return (value >>> 0).toString(16).toUpperCase().padStart(width, "0");
}

function asciiBytes(s: string): Uint8Array {
  const out = new Uint8Array(s.length);
  for (let i = 0; i < s.length; i++) {
    out[i] = s.charCodeAt(i) & 0xff;
  }
  return out;
}

function bytesToAscii(bytes: Uint8Array): string {
  let s = "";
  for (let i = 0; i < bytes.length; i++) {
    s += String.fromCharCode(bytes[i]);
  }
  return s;
}

/** Applies Casio Protocol 7.00 `0x5C` escaping (`0x00..0x1F` -> `0x5C, b+0x20`; `0x5C` -> `0x5C, 0x5C`). */
export function escapeP7(raw: Uint8Array): Uint8Array {
  let outLen = 0;
  for (let i = 0; i < raw.length; i++) {
    const b = raw[i];
    outLen += b <= 0x1f || b === 0x5c ? 2 : 1;
  }
  const out = new Uint8Array(outLen);
  let pos = 0;
  for (let i = 0; i < raw.length; i++) {
    const b = raw[i];
    if (b <= 0x1f) {
      out[pos++] = 0x5c;
      out[pos++] = b + 0x20;
    } else if (b === 0x5c) {
      out[pos++] = 0x5c;
      out[pos++] = 0x5c;
    } else {
      out[pos++] = b;
    }
  }
  return out;
}

/** Reverses Casio Protocol 7.00 `0x5C` escaping. */
export function unescapeP7(escaped: Uint8Array): Uint8Array {
  const out: number[] = [];
  for (let i = 0; i < escaped.length; i++) {
    const b = escaped[i];
    if (b === 0x5c) {
      if (i + 1 >= escaped.length) {
        throw new Error("Truncated 0x5C escape sequence in Protocol 7.00 packet");
      }
      const next = escaped[++i];
      out.push(next === 0x5c ? 0x5c : (next - 0x20) & 0xff);
    } else {
      out.push(b);
    }
  }
  return new Uint8Array(out);
}

/** Computes Casio Protocol 7.00 8-bit two's-complement checksum over `bytes[start..end]`. */
export function checksumP7(bytes: Uint8Array, start = 1, end = bytes.length): number {
  let sum = 0;
  for (let i = start; i < end; i++) {
    sum = (sum + bytes[i]) & 0xff;
  }
  return (-sum) & 0xff;
}

/** Encodes a Casio Protocol 7.00 packet with optional extended data payload. */
export function buildP7Packet(
  type: number,
  subtypeHex: string,
  payload?: Uint8Array,
  alreadyEscaped = false,
): Uint8Array {
  if (subtypeHex.length !== 2) {
    throw new Error(`Protocol 7.00 subtype must be 2 hex chars, got "${subtypeHex}"`);
  }
  const st = asciiBytes(subtypeHex.toUpperCase());
  const wireData =
    payload && payload.length > 0 ? (alreadyEscaped ? payload : escapeP7(payload)) : null;

  const totalLen = wireData ? 1 + 2 + 1 + 4 + wireData.length + 2 : 1 + 2 + 1 + 2;
  const pkt = new Uint8Array(totalLen);
  let pos = 0;
  pkt[pos++] = type & 0xff;
  pkt[pos++] = st[0];
  pkt[pos++] = st[1];
  if (wireData) {
    pkt[pos++] = 0x31; // '1' (extended)
    const ds = asciiBytes(hexUpper(wireData.length, 4));
    pkt.set(ds, pos);
    pos += 4;
    pkt.set(wireData, pos);
    pos += wireData.length;
  } else {
    pkt[pos++] = 0x30; // '0' (basic)
  }
  const cs = asciiBytes(hexUpper(checksumP7(pkt, 1, pos), 2));
  pkt[pos++] = cs[0];
  pkt[pos++] = cs[1];
  return pkt;
}

/** Builds the Protocol 7.00 Command `0x56` ("Upload and run") packet. */
export function buildP7UploadAndRunCommand(
  uploadSize: number,
  loadAddr: number,
  startAddr: number,
): Uint8Array {
  const payload = asciiBytes(
    hexUpper(uploadSize, 8) + hexUpper(loadAddr, 8) + hexUpper(startAddr, 8),
  );
  return buildP7Packet(P7_TYPE_CMD, "56", payload, true);
}

/** Builds a Protocol 7.00 Data (`0x02`, subtype `56`) packet for 1-based packet `cp` of `tp`. */
export function buildP7DataPacket(
  subtypeHex: string,
  totalPackets: number,
  currentPacket: number,
  rawChunk: Uint8Array,
): Uint8Array {
  const header = asciiBytes(hexUpper(totalPackets, 4) + hexUpper(currentPacket, 4));
  const escapedChunk = escapeP7(rawChunk);
  const wire = new Uint8Array(header.length + escapedChunk.length);
  wire.set(header, 0);
  wire.set(escapedChunk, header.length);
  return buildP7Packet(P7_TYPE_DATA, subtypeHex, wire, true);
}

const CRC32_TABLE = (() => {
  const tab = new Uint32Array(256);
  for (let i = 0; i < 256; i++) {
    let c = i;
    for (let k = 0; k < 8; k++) {
      c = (c & 1) !== 0 ? (c >>> 1) ^ 0xedb88320 : c >>> 1;
    }
    tab[i] = c >>> 0;
  }
  return tab;
})();

/** Standard IEEE 802.3 CRC32 (matches our SH-4A stub). */
export function crc32Ieee(data: Uint8Array): number {
  let crc = 0xffffffff;
  for (let i = 0; i < data.length; i++) {
    crc = CRC32_TABLE[(crc ^ data[i]) & 0xff] ^ (crc >>> 8);
  }
  return (~crc) >>> 0;
}

/** Best-effort parser for Protocol 7.00 Device Info (`0x06` `02`) EACK payloads. */
export function parseDeviceInfo(raw: Uint8Array): CalcDeviceInfo {
  const strings: string[] = [];
  let cur = "";
  for (let i = 0; i < raw.length; i++) {
    const b = raw[i];
    if (b >= 0x20 && b <= 0x7e) {
      cur += String.fromCharCode(b);
    } else {
      if (cur.length >= 3) strings.push(cur.trim());
      cur = "";
    }
  }
  if (cur.length >= 3) strings.push(cur.trim());

  // Device info contains bootcode version before OS version; take the last XX.YY.ZZZZ string.
  const versions = strings.filter((s) => /^\d{2}\.\d{2}\.\d{4}$/.test(s));
  const osMatch = versions[versions.length - 1] ?? "";

  // Bytes 0..8 hold the fixed 8-char Casio hardware ID (e.g. "Gy363007") immediately followed
  // by the CPU/capacity fields with no separator byte.
  const hwid =
    raw.length >= 8
      ? bytesToAscii(raw.subarray(0, 8))
          .replace(/[^\x20-\x7e]/g, "")
          .trim()
      : "";
  const fxModel = strings.find((s) => /^fx-[a-z0-9-]+$/i.test(s));
  const model = fxModel ?? (hwid ? `fx-9860GII (${hwid})` : "fx-9860GII");

  return {
    model,
    osVersion: osMatch,
    rawStrings: strings,
  };
}

export function suggestRomFilename(info?: CalcDeviceInfo): string {
  if (!info) return "fx9860gii.rom";
  const baseModel = info.model.replace(/\s*\([^)]*\)\s*/g, "");
  const slug = baseModel
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "");
  const ver = info.osVersion.replace(/[^0-9.]+/g, "");
  if (slug && ver) return `${slug}-${ver}.rom`;
  if (slug) return `${slug}.rom`;
  return "fx9860gii.rom";
}

// ---------------------------------------------------------------------------
// WebUSB bulk transport wrapper (CESG502)
// ---------------------------------------------------------------------------

class CasioUsbConnection {
  readonly device: WebUsbDevice;
  readonly ifaceNum: number;
  readonly epIn: number;
  readonly epOut: number;
  private rxBuf: Uint8Array = new Uint8Array(0);
  private rxPos = 0;
  private closed = false;

  private constructor(device: WebUsbDevice, ifaceNum: number, epIn: number, epOut: number) {
    this.device = device;
    this.ifaceNum = ifaceNum;
    this.epIn = epIn;
    this.epOut = epOut;
  }

  static async open(device: WebUsbDevice): Promise<CasioUsbConnection> {
    if (!device.opened) {
      await device.open();
    }
    if (!device.configuration) {
      await device.selectConfiguration(1);
    }
    const cfg = device.configuration;
    if (!cfg) {
      throw new Error("USB device has no active configuration");
    }

    let ifaceNum = -1;
    let epIn = 0;
    let epOut = 0;
    for (const iface of cfg.interfaces) {
      const alt = iface.alternates[0];
      if (!alt) continue;
      let foundIn = 0;
      let foundOut = 0;
      for (const ep of alt.endpoints) {
        if (ep.type !== "bulk") continue;
        if (ep.direction === "in") foundIn = ep.endpointNumber;
        if (ep.direction === "out") foundOut = ep.endpointNumber;
      }
      if (foundIn && foundOut) {
        ifaceNum = iface.interfaceNumber;
        epIn = foundIn;
        epOut = foundOut;
        break;
      }
    }
    if (ifaceNum < 0 || !epIn || !epOut) {
      throw new Error("Casio bulk IN/OUT endpoints not found on USB device");
    }

    await device.claimInterface(ifaceNum);

    // Casio CESG502 vendor-specific interface request 0x01 (same handshake as cahute & calc_rpc).
    try {
      await device.controlTransferOut({
        requestType: "vendor",
        recipient: "interface",
        request: 0x01,
        value: 0x0000,
        index: ifaceNum,
      });
    } catch (err) {
      console.warn("CESG502 vendor control request 0x01 warning (continuing):", err);
    }

    return new CasioUsbConnection(device, ifaceNum, epIn, epOut);
  }

  async close(): Promise<void> {
    if (this.closed) return;
    this.closed = true;
    try {
      await this.device.releaseInterface(this.ifaceNum);
    } catch {
      // Ignore disconnect/detach errors on cleanup.
    }
    try {
      await this.device.close();
    } catch {
      // Ignore already-closed errors.
    }
  }

  async writeAll(data: Uint8Array): Promise<void> {
    let off = 0;
    while (off < data.length) {
      const chunk = data.slice(off, Math.min(off + 512, data.length));
      const res = await this.device.transferOut(this.epOut, chunk);
      if (res.status === "stall") {
        await this.device.clearHalt("out", this.epOut);
        continue;
      }
      if (res.status !== "ok") {
        throw new Error(`USB bulk OUT failed with status "${res.status}"`);
      }
      if (res.bytesWritten <= 0) {
        throw new Error("USB bulk OUT transferred 0 bytes");
      }
      off += res.bytesWritten;
    }
  }

  async readExact(
    length: number,
    opts?: {
      transferSize?: number;
      timeoutMs?: number;
      signal?: AbortSignal;
      onChunk?: (filled: number) => void;
    },
  ): Promise<Uint8Array> {
    const out = new Uint8Array(length);
    const transferSize = opts?.transferSize ?? 512;
    const timeoutMs = opts?.timeoutMs ?? 10_000;
    const signal = opts?.signal;
    const deadline = performance.now() + timeoutMs;

    let filled = 0;
    while (filled < length) {
      if (signal?.aborted) {
        throw new Error("Cancelled");
      }
      if (this.rxPos < this.rxBuf.length) {
        const take = Math.min(this.rxBuf.length - this.rxPos, length - filled);
        out.set(this.rxBuf.subarray(this.rxPos, this.rxPos + take), filled);
        this.rxPos += take;
        filled += take;
        opts?.onChunk?.(filled);
        continue;
      }

      const remainingMs = deadline - performance.now();
      if (remainingMs <= 0) {
        throw new Error(`USB read timed out after ${filled}/${length} bytes`);
      }

      let timerId = 0;
      const onAbort = () => {
        void this.close();
      };
      signal?.addEventListener("abort", onAbort, { once: true });
      try {
        const res = await new Promise<{ data?: DataView; status: string }>((resolve, reject) => {
          timerId = window.setTimeout(() => {
            void this.close();
            reject(new Error(`USB read timed out after ${filled}/${length} bytes`));
          }, remainingMs);
          this.device.transferIn(this.epIn, transferSize).then(
            (r) => {
              clearTimeout(timerId);
              resolve(r);
            },
            (e) => {
              clearTimeout(timerId);
              reject(e);
            },
          );
        });

        if (res.status === "stall") {
          await this.device.clearHalt("in", this.epIn);
          continue;
        }
        if (res.status !== "ok") {
          throw new Error(`USB bulk IN failed with status "${res.status}"`);
        }
        if (res.data && res.data.byteLength > 0) {
          this.rxBuf = new Uint8Array(
            res.data.buffer.slice(res.data.byteOffset, res.data.byteOffset + res.data.byteLength),
          );
          this.rxPos = 0;
        }
      } finally {
        clearTimeout(timerId);
        signal?.removeEventListener("abort", onAbort);
      }
    }
    return out;
  }
}

interface P7Packet {
  type: number;
  subtype: string;
  extended: boolean;
  rawData: Uint8Array;
}

async function readP7Packet(
  conn: CasioUsbConnection,
  timeoutMs: number,
  signal?: AbortSignal,
): Promise<P7Packet> {
  const validTypes = new Set([
    P7_TYPE_CMD,
    P7_TYPE_DATA,
    P7_TYPE_CHECK,
    P7_TYPE_ACK,
    P7_TYPE_NAK,
    P7_TYPE_TERM,
  ]);
  let type = 0;
  for (let tries = 0; tries < 64; tries++) {
    const b = (await conn.readExact(1, { timeoutMs, signal }))[0];
    if (validTypes.has(b)) {
      type = b;
      break;
    }
  }
  if (type === 0) {
    throw new Error("No valid Protocol 7.00 packet start byte received");
  }

  const hdr = await conn.readExact(3, { timeoutMs, signal });
  const subtype = bytesToAscii(hdr.subarray(0, 2)).toUpperCase();
  const exChar = hdr[2];
  if (exChar !== 0x30 && exChar !== 0x31) {
    throw new Error(`Invalid Protocol 7.00 EX flag: 0x${hexUpper(exChar, 2)}`);
  }
  const extended = exChar === 0x31;

  let wireData: Uint8Array = new Uint8Array(0);
  let dsBytes: Uint8Array = new Uint8Array(0);
  if (extended) {
    dsBytes = await conn.readExact(4, { timeoutMs, signal });
    const dataLen = Number.parseInt(bytesToAscii(dsBytes), 16);
    if (!Number.isFinite(dataLen) || dataLen < 0 || dataLen > 0x4000) {
      throw new Error(`Invalid Protocol 7.00 data size "${bytesToAscii(dsBytes)}"`);
    }
    wireData = await conn.readExact(dataLen, { timeoutMs, signal });
  }

  const csBytes = await conn.readExact(2, { timeoutMs, signal });
  const gotCs = Number.parseInt(bytesToAscii(csBytes), 16);

  const checkBuf = new Uint8Array(3 + dsBytes.length + wireData.length);
  checkBuf.set(hdr, 0);
  checkBuf.set(dsBytes, 3);
  checkBuf.set(wireData, 3 + dsBytes.length);
  const expectedCs = checksumP7(checkBuf, 0, checkBuf.length);
  if (gotCs !== expectedCs) {
    throw new Error(
      `Protocol 7.00 checksum mismatch (got ${hexUpper(gotCs, 2)}, expected ${hexUpper(expectedCs, 2)})`,
    );
  }

  return {
    type,
    subtype,
    extended,
    rawData: extended ? unescapeP7(wireData) : new Uint8Array(0),
  };
}

// ---------------------------------------------------------------------------
// High-level 2-stage ROM extraction session
// ---------------------------------------------------------------------------

export async function requestCasioDevice(): Promise<WebUsbDevice> {
  const usb = getWebUsb();
  if (!usb) {
    throw new Error("WebUSB is not supported in this browser. Please use Chrome, Edge, or Brave.");
  }
  return usb.requestDevice({
    filters: [{ vendorId: CASIO_VID, productId: CASIO_PID }],
  });
}

/**
 * Stage 1: Uploads the read-only SH-4A ROM dumper stub into RAM via Protocol 7.00 `0x56`
 * and hands off execution. Returns optional calculator device info if queried.
 */
export async function uploadRomDumperStub(
  device: WebUsbDevice,
  stub: Uint8Array,
  loadAddr: number,
  onProgress: (p: DumpProgress) => void,
  signal?: AbortSignal,
): Promise<CalcDeviceInfo | undefined> {
  onProgress({
    phase: "connecting",
    message: "Opening USB connection to calculator…",
    bytesDone: 0,
    bytesTotal: stub.length,
    bytesPerSec: 0,
  });

  const conn = await CasioUsbConnection.open(device);
  let deviceInfo: CalcDeviceInfo | undefined;

  try {
    onProgress({
      phase: "handshaking",
      message: "Checking Protocol 7.00 link (make sure calculator shows Receiving…)…",
      bytesDone: 0,
      bytesTotal: stub.length,
      bytesPerSec: 0,
    });

    // Initial check packet (0x05, ST="00", EX='0').
    await conn.writeAll(buildP7Packet(P7_TYPE_CHECK, "00"));
    const checkAck = await readP7Packet(conn, 5000, signal);
    if (checkAck.type !== P7_TYPE_ACK) {
      throw new Error(
        `Calculator rejected initial check (packet 0x${hexUpper(checkAck.type, 2)}/${checkAck.subtype}). Make sure it is in LINK → F2 (RECV) mode.`,
      );
    }

    // Best-effort Device Info query (0x01, ST="01") to display model & OS version.
    try {
      await conn.writeAll(buildP7Packet(P7_TYPE_CMD, "01"));
      const infoPkt = await readP7Packet(conn, 2500, signal);
      if (infoPkt.type === P7_TYPE_ACK && infoPkt.subtype === "02" && infoPkt.rawData.length > 0) {
        deviceInfo = parseDeviceInfo(infoPkt.rawData);
      }
    } catch {
      // Non-fatal: continue even if device info is unsupported.
    }

    const totalPackets = Math.ceil(stub.length / P7_CHUNK_RAW_BYTES);
    onProgress({
      phase: "uploading",
      message: deviceInfo
        ? `Detected ${deviceInfo.model}${deviceInfo.osVersion ? ` (OS ${deviceInfo.osVersion})` : ""}. Uploading read-only RAM dumper…`
        : "Uploading read-only RAM dumper…",
      bytesDone: 0,
      bytesTotal: stub.length,
      bytesPerSec: 0,
      deviceInfo,
    });

    // Send Command 0x56 ("Upload and run").
    await conn.writeAll(buildP7UploadAndRunCommand(stub.length, loadAddr, loadAddr));
    const cmdAck = await readP7Packet(conn, 5000, signal);
    if (cmdAck.type !== P7_TYPE_ACK) {
      throw new Error(
        `Calculator rejected upload command 0x56 (packet 0x${hexUpper(cmdAck.type, 2)}/${cmdAck.subtype}).`,
      );
    }

    // Stream stub in 256-byte Protocol 7.00 data packets.
    for (let cp = 1; cp <= totalPackets; cp++) {
      if (signal?.aborted) throw new Error("Cancelled");
      const start = (cp - 1) * P7_CHUNK_RAW_BYTES;
      const end = Math.min(start + P7_CHUNK_RAW_BYTES, stub.length);
      const chunk = stub.subarray(start, end);

      await conn.writeAll(buildP7DataPacket("56", totalPackets, cp, chunk));
      const dataAck = await readP7Packet(conn, 5000, signal);
      if (dataAck.type !== P7_TYPE_ACK) {
        throw new Error(
          `Upload packet ${cp}/${totalPackets} rejected (packet 0x${hexUpper(dataAck.type, 2)}/${dataAck.subtype}).`,
        );
      }
      onProgress({
        phase: "uploading",
        message: `Uploading RAM dumper (${cp}/${totalPackets})…`,
        bytesDone: end,
        bytesTotal: stub.length,
        bytesPerSec: 0,
        deviceInfo,
      });
    }
  } finally {
    await conn.close();
  }

  return deviceInfo;
}

/**
 * Waits for the calculator to briefly close USB (~500 ms) and re-enumerate from the RAM stub.
 * Returns the re-enumerated WebUsbDevice if Chrome auto-reauthorizes it, or `null` if the
 * user needs to click once to select the re-enumerated device.
 */
export async function waitForAutoReconnect(
  previousDevice: WebUsbDevice,
  timeoutMs = 3500,
  signal?: AbortSignal,
): Promise<WebUsbDevice | null> {
  const usb = getWebUsb();
  if (!usb) return null;

  let connectedDev: WebUsbDevice | null = null;
  let detached = false;

  const onDisconnect = (ev: Event) => {
    const dev = (ev as WebUsbConnectionEvent).device;
    if (dev === previousDevice || (dev.vendorId === CASIO_VID && dev.productId === CASIO_PID)) {
      detached = true;
    }
  };
  const onConnect = (ev: Event) => {
    const dev = (ev as WebUsbConnectionEvent).device;
    if (dev.vendorId === CASIO_VID && dev.productId === CASIO_PID) {
      connectedDev = dev;
    }
  };

  usb.addEventListener("disconnect", onDisconnect);
  usb.addEventListener("connect", onConnect);

  try {
    const start = performance.now();
    // Casio 07cf:6101 descriptors set iSerialNumber=0, so Chromium revokes ephemeral WebUSB
    // grants on physical USB disconnect. Only wait long enough for re-enumeration (~1.1 s)
    // unless the device exposes a serial number that Chromium can auto-reauthorize.
    const effectiveTimeoutMs = previousDevice.serialNumber ? timeoutMs : Math.min(timeoutMs, 1150);
    // Wait at least 850 ms for the calculator's 500 ms banner + Comm_Close(0) + Comm_Open(0x20).
    while (performance.now() - start < effectiveTimeoutMs) {
      if (signal?.aborted) throw new Error("Cancelled");
      if (connectedDev) return connectedDev;

      const elapsed = performance.now() - start;
      if (elapsed >= 900) {
        const devices = await usb.getDevices();
        const match = devices.find((d) => d.vendorId === CASIO_VID && d.productId === CASIO_PID);
        if (match && (detached || match !== previousDevice || elapsed >= 1600)) {
          return match;
        }
      }
      await new Promise((r) => setTimeout(r, 120));
    }
    return null;
  } finally {
    usb.removeEventListener("disconnect", onDisconnect);
    usb.removeEventListener("connect", onConnect);
  }
}

/**
 * Stage 2: Connects to the running SH-4A ROM dumper stub, sends `"DMP?"`, streams the
 * entire NOR flash, verifies the IEEE 802.3 CRC32 footer, and sends `'K'` for clean reboot.
 */
export async function streamRomFromStub(
  device: WebUsbDevice,
  expectedSize: number,
  onProgress: (p: DumpProgress) => void,
  deviceInfo?: CalcDeviceInfo,
  signal?: AbortSignal,
): Promise<DumpResult> {
  const conn = await CasioUsbConnection.open(device);
  try {
    onProgress({
      phase: "streaming",
      message: "Connected to RAM dumper. Requesting flash image…",
      bytesDone: 0,
      bytesTotal: expectedSize,
      bytesPerSec: 0,
      deviceInfo,
    });

    await conn.writeAll(DUMPER_HANDSHAKE);

    // Read 16-byte "SHRM" header.
    const hdr = await conn.readExact(16, { timeoutMs: 8000, signal });
    const hdrMagic = bytesToAscii(hdr.subarray(0, 4));
    if (hdrMagic !== "SHRM") {
      throw new Error(`Unexpected ROM stream header magic "${hdrMagic}" (expected "SHRM")`);
    }
    const hdrView = new DataView(hdr.buffer, hdr.byteOffset, hdr.byteLength);
    const version = hdrView.getUint32(4, false);
    const flashSize = hdrView.getUint32(12, false);
    if (version !== 1) {
      throw new Error(`Unsupported ROM dumper protocol version ${version}`);
    }
    if (flashSize === 0 || flashSize > 16 * 1024 * 1024) {
      throw new Error(`Invalid ROM size reported by calculator: ${flashSize} bytes`);
    }

    const startTime = performance.now();
    let lastReportTime = startTime;

    // Stream full flash image using 4 KiB USB bulk IN reads.
    const rom = await conn.readExact(flashSize, {
      transferSize: 4096,
      timeoutMs: 60_000,
      signal,
      onChunk: (filled) => {
        const now = performance.now();
        if (now - lastReportTime >= 60 || filled === flashSize) {
          lastReportTime = now;
          const elapsedSec = Math.max((now - startTime) / 1000, 0.001);
          onProgress({
            phase: "streaming",
            message: "Extracting NOR flash ROM over USB…",
            bytesDone: filled,
            bytesTotal: flashSize,
            bytesPerSec: filled / elapsedSec,
            deviceInfo,
          });
        }
      },
    });

    // Read 16-byte "DONE" footer with IEEE 802.3 CRC32.
    onProgress({
      phase: "verifying",
      message: "Verifying CRC32 checksum…",
      bytesDone: flashSize,
      bytesTotal: flashSize,
      bytesPerSec: 0,
      deviceInfo,
    });

    const ftr = await conn.readExact(16, { timeoutMs: 5000, signal });
    const ftrMagic = bytesToAscii(ftr.subarray(0, 4));
    if (ftrMagic !== "DONE") {
      throw new Error(`Unexpected ROM stream footer magic "${ftrMagic}" (expected "DONE")`);
    }
    const ftrView = new DataView(ftr.buffer, ftr.byteOffset, ftr.byteLength);
    const expectedCrc = ftrView.getUint32(4, false);
    const footerSize = ftrView.getUint32(8, false);
    if (footerSize !== flashSize) {
      throw new Error(`Footer size mismatch (${footerSize} vs ${flashSize})`);
    }

    const actualCrc = crc32Ieee(rom);
    if (actualCrc !== expectedCrc) {
      throw new Error(
        `ROM CRC32 verification failed (got ${hexUpper(actualCrc, 8)}, calculator sent ${hexUpper(expectedCrc, 8)})`,
      );
    }

    // Confirm receipt so the calculator immediately detaches USB and reboots cleanly.
    try {
      await conn.writeAll(DUMPER_ACK);
    } catch {
      // Calculator may already be detaching/rebooting.
    }

    const filename = suggestRomFilename(deviceInfo);
    onProgress({
      phase: "done",
      message: `Extracted ${(flashSize / (1024 * 1024)).toFixed(1)} MiB ROM (CRC32 ${hexUpper(actualCrc, 8)}). Calculator is rebooting.`,
      bytesDone: flashSize,
      bytesTotal: flashSize,
      bytesPerSec: 0,
      deviceInfo,
    });

    return {
      bytes: rom,
      crc32: actualCrc,
      filename,
      deviceInfo,
    };
  } finally {
    await conn.close();
  }
}
