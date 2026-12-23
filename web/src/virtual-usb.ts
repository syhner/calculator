/**
 * Virtual USB Host Modal:
 * - Virtual VBUS cable attach/detach & standard USB 2.0 enumeration
 * - Casio Protocol 7.00 (CESG502) Device Info & file transfer (`fls0` / `main` / `crd0`)
 * - USB Mass Storage (Bulk-Only Transport / SCSI) inquiry & sector hex viewer
 */

import "./virtual-usb.css";

export interface VirtualUsbTransport {
  set_usb_vbus: (connected: boolean) => void | Promise<void>;
  is_usb_vbus: () => boolean | Promise<boolean>;
  usb_enumerate_json: () => Promise<string>;
  usb_p7_device_info_json: () => Promise<string>;
  usb_p7_send_file: (storage: string, filename: string, data: Uint8Array) => Promise<string>;
  usb_msc_info_json: () => Promise<string>;
  usb_msc_read_sectors: (lba: number, count: number) => Promise<Uint8Array>;
  usb_msc_write_sectors: (lba: number, data: Uint8Array) => Promise<void>;
}

export interface VirtualUsbCallbacks {
  onVbusChange?: (connected: boolean) => void;
  onFlashChanged?: () => Promise<void>;
  showToast: (message: string, variant?: "ok" | "error") => void;
}

export type VirtualUsbMode = "protocol7" | "mass_storage" | "unknown";

export interface VirtualUsbDeviceInfo {
  vid: number;
  vidHex: string;
  pid: number;
  pidHex: string;
  bcdDevice: number;
  deviceClass: number;
  deviceSubclass: number;
  deviceProtocol: number;
  manufacturer: string;
  product: string;
  serial: string;
  configurationValue: number;
  interfaceNumber: number;
  interfaceClass: number;
  interfaceSubclass: number;
  interfaceProtocol: number;
  bulkInEp: number | null;
  bulkInMaxPacket: number;
  bulkOutEp: number | null;
  bulkOutMaxPacket: number;
  interruptInEp: number | null;
  mode: VirtualUsbMode;
}

export interface VirtualP7DeviceInfo {
  hwid: string;
  cpu: string;
  romCapacityKb: number;
  ramCapacityKb: number;
  osVersion: string;
  protocolVersion: string;
  model: string;
  rawStrings: string[];
  device?: VirtualUsbDeviceInfo;
}

export interface VirtualP7SendResult {
  ok: boolean;
  storage: string;
  filename: string;
  bytes: number;
}

export interface VirtualMscInquiry {
  peripheralType: number;
  removable: boolean;
  vendor: string;
  product: string;
  revision: string;
}

export interface VirtualMscInfo {
  device: VirtualUsbDeviceInfo | null;
  inquiry: VirtualMscInquiry;
  blockCount: number;
  blockSize: number;
  totalBytes: number;
}

type BannerVariant = "ok" | "error" | "info";

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function readFiniteNumber(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

function readOptionalEndpoint(value: unknown): number | null {
  if (value === null || value === undefined) return null;
  const num = readFiniteNumber(value);
  return num !== null && num >= 0 && num <= 15 ? Math.trunc(num) : null;
}

function readString(value: unknown, fallback = ""): string {
  return typeof value === "string" ? value : fallback;
}

function parseMode(value: unknown): VirtualUsbMode {
  if (value === "protocol7" || value === "mass_storage") return value;
  return "unknown";
}

function formatByteSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "0 B";
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(2)} MiB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${Math.trunc(bytes)} B`;
}

function formatHexByte(byte: number): string {
  return `0x${(byte & 0xff).toString(16).toUpperCase().padStart(2, "0")}`;
}

function errorMessage(err: unknown): string {
  if (err instanceof Error) return err.message;
  return String(err);
}

/** Formats a 16-bit USB vendor or product ID as uppercase `0xXXXX` (e.g. `0x07CF`). */
export function formatUsbId(id: number): string {
  const clamped = Number.isFinite(id) ? (Math.trunc(id) >>> 0) & 0xffff : 0;
  return `0x${clamped.toString(16).toUpperCase().padStart(4, "0")}`;
}

function extractUsbDeviceInfo(raw: unknown): VirtualUsbDeviceInfo | null {
  if (!isRecord(raw)) return null;
  const vid = readFiniteNumber(raw.vid);
  const pid = readFiniteNumber(raw.pid);
  if (vid === null || pid === null || vid < 0 || vid > 0xffff || pid < 0 || pid > 0xffff) {
    return null;
  }

  return {
    vid: Math.trunc(vid),
    vidHex: readString(raw.vidHex) || formatUsbId(vid),
    pid: Math.trunc(pid),
    pidHex: readString(raw.pidHex) || formatUsbId(pid),
    bcdDevice: Math.trunc(readFiniteNumber(raw.bcdDevice) ?? 0),
    deviceClass: Math.trunc(readFiniteNumber(raw.deviceClass) ?? 0),
    deviceSubclass: Math.trunc(readFiniteNumber(raw.deviceSubclass) ?? 0),
    deviceProtocol: Math.trunc(readFiniteNumber(raw.deviceProtocol) ?? 0),
    manufacturer: readString(raw.manufacturer),
    product: readString(raw.product),
    serial: readString(raw.serial),
    configurationValue: Math.trunc(readFiniteNumber(raw.configurationValue) ?? 0),
    interfaceNumber: Math.trunc(readFiniteNumber(raw.interfaceNumber) ?? 0),
    interfaceClass: Math.trunc(readFiniteNumber(raw.interfaceClass) ?? 0),
    interfaceSubclass: Math.trunc(readFiniteNumber(raw.interfaceSubclass) ?? 0),
    interfaceProtocol: Math.trunc(readFiniteNumber(raw.interfaceProtocol) ?? 0),
    bulkInEp: readOptionalEndpoint(raw.bulkInEp),
    bulkInMaxPacket: Math.trunc(readFiniteNumber(raw.bulkInMaxPacket) ?? 0),
    bulkOutEp: readOptionalEndpoint(raw.bulkOutEp),
    bulkOutMaxPacket: Math.trunc(readFiniteNumber(raw.bulkOutMaxPacket) ?? 0),
    interruptInEp: readOptionalEndpoint(raw.interruptInEp),
    mode: parseMode(raw.mode),
  };
}

/** Parses `usb_enumerate_json()` output into a typed `VirtualUsbDeviceInfo` (or `null`). */
export function parseUsbDeviceInfo(json: string): VirtualUsbDeviceInfo | null {
  try {
    const parsed: unknown = JSON.parse(json);
    return extractUsbDeviceInfo(parsed);
  } catch {
    return null;
  }
}

/**
 * Parses `usb_p7_device_info_json()` output (`{ device, p7 }`) or a standalone `P7DeviceInfo`
 * object into a typed `VirtualP7DeviceInfo` (or `null`).
 */
export function parseP7DeviceInfo(json: string): VirtualP7DeviceInfo | null {
  try {
    const parsed: unknown = JSON.parse(json);
    if (!isRecord(parsed)) return null;

    const wrapped = isRecord(parsed.p7);
    const target: Record<string, unknown> = wrapped ? (parsed.p7 as Record<string, unknown>) : parsed;

    const hasIdentityField =
      typeof target.hwid === "string" ||
      typeof target.model === "string" ||
      typeof target.cpu === "string" ||
      typeof target.osVersion === "string";
    if (!hasIdentityField) return null;

    const romCapacityKb =
      target.romCapacityKb === undefined ? 0 : readFiniteNumber(target.romCapacityKb);
    const ramCapacityKb =
      target.ramCapacityKb === undefined ? 0 : readFiniteNumber(target.ramCapacityKb);
    if (romCapacityKb === null || ramCapacityKb === null) return null;

    const rawStrings: string[] = [];
    if (Array.isArray(target.rawStrings)) {
      for (const item of target.rawStrings) {
        if (typeof item === "string") rawStrings.push(item);
      }
    }

    const result: VirtualP7DeviceInfo = {
      hwid: readString(target.hwid),
      cpu: readString(target.cpu),
      romCapacityKb: Math.max(0, Math.trunc(romCapacityKb)),
      ramCapacityKb: Math.max(0, Math.trunc(ramCapacityKb)),
      osVersion: readString(target.osVersion),
      protocolVersion: readString(target.protocolVersion),
      model: readString(target.model),
      rawStrings,
    };

    if (wrapped) {
      const dev = extractUsbDeviceInfo(parsed.device);
      if (dev) result.device = dev;
    }

    return result;
  } catch {
    return null;
  }
}

/** Parses `usb_p7_send_file()` JSON summary (or `null`). */
export function parseP7SendResult(json: string): VirtualP7SendResult | null {
  try {
    const parsed: unknown = JSON.parse(json);
    if (!isRecord(parsed)) return null;
    if (typeof parsed.ok !== "boolean") return null;
    const bytes = readFiniteNumber(parsed.bytes);
    if (bytes === null || bytes < 0) return null;
    return {
      ok: parsed.ok,
      storage: readString(parsed.storage),
      filename: readString(parsed.filename),
      bytes: Math.trunc(bytes),
    };
  } catch {
    return null;
  }
}

/** Parses `usb_msc_info_json()` output into a typed `VirtualMscInfo` (or `null`). */
export function parseMscInfo(json: string): VirtualMscInfo | null {
  try {
    const parsed: unknown = JSON.parse(json);
    if (!isRecord(parsed) || !isRecord(parsed.inquiry)) return null;

    const blockCount = readFiniteNumber(parsed.blockCount);
    const blockSize = readFiniteNumber(parsed.blockSize);
    if (blockCount === null || blockSize === null || blockCount < 0 || blockSize < 0) {
      return null;
    }

    const inq = parsed.inquiry;
    if (
      typeof inq.vendor !== "string" &&
      typeof inq.product !== "string" &&
      typeof inq.revision !== "string"
    ) {
      return null;
    }

    const countInt = Math.trunc(blockCount);
    const sizeInt = Math.trunc(blockSize);

    return {
      device: extractUsbDeviceInfo(parsed.device),
      inquiry: {
        peripheralType: Math.trunc(readFiniteNumber(inq.peripheralType) ?? 0),
        removable: Boolean(inq.removable),
        vendor: readString(inq.vendor),
        product: readString(inq.product),
        revision: readString(inq.revision),
      },
      blockCount: countInt,
      blockSize: sizeInt,
      totalBytes: countInt * sizeInt,
    };
  } catch {
    return null;
  }
}

/**
 * Sanitizes an arbitrary filename into an uppercase 8.3-friendly Casio `fls0` filename
 * (keeping `[A-Z0-9_-]`, max 8-char stem, max 3-char extension).
 */
export function sanitizeCasioFilename(name: string): string {
  const baseSegment = name.trim().split(/[/\\]/).pop() ?? "";
  const trimmed = baseSegment.trim();

  const lastDot = trimmed.lastIndexOf(".");
  let rawStem: string;
  let rawExt: string;
  if (lastDot > 0) {
    rawStem = trimmed.slice(0, lastDot);
    rawExt = trimmed.slice(lastDot + 1);
  } else if (lastDot === 0) {
    rawStem = "";
    rawExt = trimmed.slice(1);
  } else {
    rawStem = trimmed;
    rawExt = "";
  }

  const cleanStem = rawStem
    .toUpperCase()
    .replace(/[^A-Z0-9_-]/g, "")
    .slice(0, 8);
  const cleanExt = rawExt
    .toUpperCase()
    .replace(/[^A-Z0-9_-]/g, "")
    .slice(0, 3);

  const stem = cleanStem || "FILE";
  return cleanExt ? `${stem}.${cleanExt}` : stem;
}

/**
 * Formats a byte buffer as a classic 16-byte-per-row hex + ASCII dump with 8-digit hex offsets.
 */
export function formatSectorHexDump(bytes: Uint8Array, baseOffset = 0): string {
  if (bytes.length === 0) return "";
  const start = Number.isFinite(baseOffset) && baseOffset >= 0 ? Math.trunc(baseOffset) : 0;
  const lines: string[] = [];

  for (let i = 0; i < bytes.length; i += 16) {
    const addr = (start + i).toString(16).toUpperCase().padStart(8, "0");
    let hexLeft = "";
    let hexRight = "";
    let ascii = "";

    for (let j = 0; j < 16; j++) {
      const idx = i + j;
      if (idx < bytes.length) {
        const b = bytes[idx]!;
        const hex = b.toString(16).toUpperCase().padStart(2, "0");
        if (j < 8) {
          hexLeft += (j > 0 ? " " : "") + hex;
        } else {
          hexRight += (j > 8 ? " " : "") + hex;
        }
        ascii += b >= 0x20 && b <= 0x7e ? String.fromCharCode(b) : ".";
      } else if (j < 8) {
        hexLeft += (j > 0 ? " " : "") + "  ";
      } else {
        hexRight += (j > 8 ? " " : "") + "  ";
      }
    }

    lines.push(`${addr}  ${hexLeft}  ${hexRight}  |${ascii}|`);
  }

  return lines.join("\n");
}

function createKvCell(label: string, value: string): HTMLElement {
  const cell = document.createElement("div");
  cell.className = "vusb-kv";

  const labelEl = document.createElement("span");
  labelEl.className = "vusb-kv-label";
  labelEl.textContent = label;

  const valueEl = document.createElement("span");
  valueEl.className = "vusb-kv-value";
  valueEl.textContent = value;
  valueEl.title = value;

  cell.append(labelEl, valueEl);
  return cell;
}

function modeLabel(mode: VirtualUsbMode): string {
  if (mode === "protocol7") return "Protocol 7.00";
  if (mode === "mass_storage") return "Mass Storage";
  return "Unknown";
}

export class VirtualUsbModal {
  private readonly dialog: HTMLDialogElement;
  private readonly transport: VirtualUsbTransport;
  private readonly callbacks: VirtualUsbCallbacks;

  private vbusAttached = false;
  private busy = false;
  private deviceInfo: VirtualUsbDeviceInfo | null = null;
  private p7Info: VirtualP7DeviceInfo | null = null;
  private mscInfo: VirtualMscInfo | null = null;
  private selectedFile: { name: string; bytes: Uint8Array } | null = null;

  // Header & status DOM
  private statusPillEl!: HTMLElement;
  private statusTextEl!: HTMLElement;
  private bannerEl!: HTMLElement;

  // Cable & enumeration DOM
  private toggleVbusBtn!: HTMLButtonElement;
  private enumerateBtn!: HTMLButtonElement;

  // Device descriptors DOM
  private modePillEl!: HTMLElement;
  private descEmptyEl!: HTMLElement;
  private descGridEl!: HTMLElement;

  // Protocol 7.00 DOM
  private p7InfoBtn!: HTMLButtonElement;
  private p7InfoGridEl!: HTMLElement;
  private p7DropzoneEl!: HTMLElement;
  private p7FileInputEl!: HTMLInputElement;
  private p7StorageEl!: HTMLSelectElement;
  private p7FilenameEl!: HTMLInputElement;
  private p7SendBtn!: HTMLButtonElement;
  private p7SendFormEl!: HTMLFormElement;

  // USB Mass Storage DOM
  private mscDetailsEl!: HTMLDetailsElement;
  private mscSummaryBadgeEl!: HTMLElement;
  private mscInfoBtn!: HTMLButtonElement;
  private mscInfoGridEl!: HTMLElement;
  private mscLbaEl!: HTMLInputElement;
  private mscCountEl!: HTMLInputElement;
  private mscReadBtn!: HTMLButtonElement;
  private mscDumpEl!: HTMLPreElement;

  constructor(
    dialog: HTMLDialogElement,
    transport: VirtualUsbTransport,
    callbacks: VirtualUsbCallbacks,
    signal: AbortSignal,
  ) {
    this.dialog = dialog;
    this.transport = transport;
    this.callbacks = callbacks;

    this.dialog.classList.add("modal", "modal-wide", "vusb-dialog");
    this.buildDom();
    this.bindEvents(signal);
    this.updateVbusUi();
    this.renderDeviceDescriptors();
    this.renderP7DeviceInfo();
    this.renderMscInfo();
    this.updateControlsState();
  }

  open(): void {
    this.clearBanner();
    void this.syncVbusFromTransport(false);
    if (!this.dialog.open) {
      this.dialog.showModal();
    }
  }

  close(): void {
    if (this.dialog.open) {
      this.dialog.close();
    }
  }

  /** Syncs the VBUS status pill and cable toggle button when VBUS changes externally. */
  setVbusAttached(connected: boolean): void {
    this.vbusAttached = connected;
    if (!connected) {
      this.deviceInfo = null;
      this.renderDeviceDescriptors();
    }
    this.updateVbusUi();
    this.updateControlsState();
  }

  private buildDom(): void {
    this.dialog.innerHTML = `
      <div class="modal-header">
        <div class="vusb-header-title">
          <h2>Virtual USB Host</h2>
          <span class="vusb-status-pill" data-vusb="status-pill">
            <span class="vusb-status-dot"></span>
            <span data-vusb="status-text">Cable Detached</span>
          </span>
        </div>
        <button class="icon-btn" type="button" data-vusb="close" aria-label="Close">&times;</button>
      </div>

      <div class="modal-body vusb-body">
        <div class="vusb-banner hidden" data-vusb="banner" role="status" aria-live="polite"></div>

        <section class="vusb-card">
          <div class="vusb-cable-bar">
            <div class="vusb-actions-row">
              <button class="vusb-btn vusb-btn-primary" type="button" data-vusb="toggle-vbus">
                Attach USB Cable
              </button>
              <button class="vusb-btn" type="button" data-vusb="enumerate">
                Enumerate Device
              </button>
            </div>
          </div>
          <p class="vusb-note">
            In Casio OS, open <strong>LINK &rarr; F2 (RECV)</strong> (or choose
            <strong>F1: DataTrans</strong> on plug-in), then click <strong>Enumerate</strong> or
            send a file directly.
          </p>
        </section>

        <section class="vusb-card">
          <div class="vusb-card-head">
            <h3 class="vusb-section-title">Device Descriptors</h3>
            <span class="vusb-mode-pill" data-vusb="mode-pill">Not Enumerated</span>
          </div>
          <div class="vusb-empty" data-vusb="desc-empty">
            No USB device enumerated yet. Attach the cable and click Enumerate Device.
          </div>
          <div class="vusb-kv-grid hidden" data-vusb="desc-grid"></div>
        </section>

        <section class="vusb-card">
          <div class="vusb-card-head">
            <h3 class="vusb-section-title">Protocol 7.00 Transfer</h3>
            <button class="vusb-btn" type="button" data-vusb="p7-info">
              Query Device Info (0x01)
            </button>
          </div>
          <div class="vusb-kv-grid hidden" data-vusb="p7-info-grid"></div>

          <div class="vusb-divider"></div>
          <h4 class="vusb-subtitle">Send File over USB Protocol 7.00</h4>

          <form class="vusb-send-form" data-vusb="p7-send-form">
            <input
              type="file"
              class="hidden"
              data-vusb="p7-file-input"
              accept=".g1a,.g2a,.g1m,.g2m,.bin,*"
            />
            <div
              class="vusb-dropzone"
              tabindex="0"
              role="button"
              data-vusb="p7-dropzone"
              aria-label="Choose or drop a file to send over USB Protocol 7.00"
            >
              Drop a file here or click to choose (.g1a, .g2a, .g1m, .g2m, .bin)
            </div>

            <div class="vusb-form-row">
              <label class="vusb-field">
                Storage
                <select class="vusb-select" data-vusb="p7-storage" aria-label="Target storage">
                  <option value="fls0" selected>fls0 (Storage)</option>
                  <option value="main">main (Main Mem)</option>
                  <option value="crd0">crd0 (SD Card)</option>
                </select>
              </label>

              <label class="vusb-field vusb-field-grow">
                Casio Filename
                <input
                  class="vusb-input"
                  type="text"
                  maxlength="32"
                  spellcheck="false"
                  autocomplete="off"
                  placeholder="ADDIN.G1A"
                  data-vusb="p7-filename"
                  aria-label="Destination filename"
                />
              </label>

              <button class="vusb-btn vusb-btn-primary" type="submit" data-vusb="p7-send-btn">
                Send via Protocol 7.00
              </button>
            </div>
          </form>
        </section>

        <details class="vusb-card vusb-details" data-vusb="msc-details">
          <summary class="vusb-details-summary">
            <span class="vusb-summary-left">
              <span class="vusb-chevron">&#9654;</span>
              <span class="vusb-section-title">USB Mass Storage (BOT/SCSI)</span>
            </span>
            <span class="vusb-mode-pill hidden" data-vusb="msc-summary-badge"></span>
          </summary>

          <div class="vusb-details-body">
            <div class="vusb-actions-row">
              <button class="vusb-btn" type="button" data-vusb="msc-info">
                Query SCSI Info
              </button>
            </div>
            <div class="vusb-kv-grid hidden" data-vusb="msc-info-grid"></div>

            <div class="vusb-divider"></div>
            <div class="vusb-form-row">
              <label class="vusb-field">
                LBA
                <input
                  class="vusb-input vusb-num-input"
                  type="number"
                  min="0"
                  step="1"
                  value="0"
                  data-vusb="msc-lba"
                  aria-label="Starting logical block address"
                />
              </label>

              <label class="vusb-field">
                Count (1–4)
                <input
                  class="vusb-input vusb-num-input"
                  type="number"
                  min="1"
                  max="4"
                  step="1"
                  value="1"
                  data-vusb="msc-count"
                  aria-label="Number of sectors to read"
                />
              </label>

              <button class="vusb-btn" type="button" data-vusb="msc-read">
                Read Sector
              </button>
            </div>

            <pre class="vusb-hexdump hidden" data-vusb="msc-dump"></pre>
          </div>
        </details>
      </div>

      <div class="modal-footer">
        <span class="vusb-footer-hint">SH7305 Virtual USB 2.0 Host &middot; Protocol 7.00 &amp; BOT/SCSI</span>
        <div class="modal-footer-actions">
          <button class="vusb-btn" type="button" data-vusb="done">Done</button>
        </div>
      </div>
    `;

    this.statusPillEl = this.dialog.querySelector('[data-vusb="status-pill"]')!;
    this.statusTextEl = this.dialog.querySelector('[data-vusb="status-text"]')!;
    this.bannerEl = this.dialog.querySelector('[data-vusb="banner"]')!;

    this.toggleVbusBtn = this.dialog.querySelector('[data-vusb="toggle-vbus"]')!;
    this.enumerateBtn = this.dialog.querySelector('[data-vusb="enumerate"]')!;

    this.modePillEl = this.dialog.querySelector('[data-vusb="mode-pill"]')!;
    this.descEmptyEl = this.dialog.querySelector('[data-vusb="desc-empty"]')!;
    this.descGridEl = this.dialog.querySelector('[data-vusb="desc-grid"]')!;

    this.p7InfoBtn = this.dialog.querySelector('[data-vusb="p7-info"]')!;
    this.p7InfoGridEl = this.dialog.querySelector('[data-vusb="p7-info-grid"]')!;
    this.p7DropzoneEl = this.dialog.querySelector('[data-vusb="p7-dropzone"]')!;
    this.p7FileInputEl = this.dialog.querySelector('[data-vusb="p7-file-input"]')!;
    this.p7StorageEl = this.dialog.querySelector('[data-vusb="p7-storage"]')!;
    this.p7FilenameEl = this.dialog.querySelector('[data-vusb="p7-filename"]')!;
    this.p7SendBtn = this.dialog.querySelector('[data-vusb="p7-send-btn"]')!;
    this.p7SendFormEl = this.dialog.querySelector('[data-vusb="p7-send-form"]')!;

    this.mscDetailsEl = this.dialog.querySelector('[data-vusb="msc-details"]')!;
    this.mscSummaryBadgeEl = this.dialog.querySelector('[data-vusb="msc-summary-badge"]')!;
    this.mscInfoBtn = this.dialog.querySelector('[data-vusb="msc-info"]')!;
    this.mscInfoGridEl = this.dialog.querySelector('[data-vusb="msc-info-grid"]')!;
    this.mscLbaEl = this.dialog.querySelector('[data-vusb="msc-lba"]')!;
    this.mscCountEl = this.dialog.querySelector('[data-vusb="msc-count"]')!;
    this.mscReadBtn = this.dialog.querySelector('[data-vusb="msc-read"]')!;
    this.mscDumpEl = this.dialog.querySelector('[data-vusb="msc-dump"]')!;
  }

  private bindEvents(signal: AbortSignal): void {
    const close = () => this.close();
    this.dialog.querySelector('[data-vusb="close"]')!.addEventListener("click", close, { signal });
    this.dialog.querySelector('[data-vusb="done"]')!.addEventListener("click", close, { signal });

    // Close on backdrop click
    this.dialog.addEventListener(
      "click",
      (e) => {
        if (e.target === this.dialog) this.close();
      },
      { signal },
    );

    this.toggleVbusBtn.addEventListener(
      "click",
      () => {
        void this.handleToggleVbus();
      },
      { signal },
    );

    this.enumerateBtn.addEventListener(
      "click",
      () => {
        void this.handleEnumerate();
      },
      { signal },
    );

    this.p7InfoBtn.addEventListener(
      "click",
      () => {
        void this.handleQueryP7Info();
      },
      { signal },
    );

    const openPicker = () => {
      if (this.busy) return;
      this.p7FileInputEl.click();
    };
    this.p7DropzoneEl.addEventListener("click", openPicker, { signal });
    this.p7DropzoneEl.addEventListener(
      "keydown",
      (e) => {
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault();
          openPicker();
        }
      },
      { signal },
    );

    this.p7FileInputEl.addEventListener(
      "change",
      () => {
        const file = this.p7FileInputEl.files?.[0];
        this.p7FileInputEl.value = "";
        if (file) void this.selectFile(file);
      },
      { signal },
    );

    this.p7DropzoneEl.addEventListener(
      "dragover",
      (e) => {
        e.preventDefault();
        if (!this.busy) this.p7DropzoneEl.classList.add("drag-over");
      },
      { signal },
    );
    this.p7DropzoneEl.addEventListener(
      "dragleave",
      () => {
        this.p7DropzoneEl.classList.remove("drag-over");
      },
      { signal },
    );
    this.p7DropzoneEl.addEventListener(
      "drop",
      (e) => {
        e.preventDefault();
        this.p7DropzoneEl.classList.remove("drag-over");
        if (this.busy) return;
        const file = e.dataTransfer?.files?.[0];
        if (file) void this.selectFile(file);
      },
      { signal },
    );

    this.p7FilenameEl.addEventListener(
      "input",
      () => {
        this.updateControlsState();
      },
      { signal },
    );

    this.p7SendFormEl.addEventListener(
      "submit",
      (e) => {
        e.preventDefault();
        void this.handleSendFile();
      },
      { signal },
    );

    this.mscInfoBtn.addEventListener(
      "click",
      () => {
        void this.handleQueryMscInfo();
      },
      { signal },
    );

    this.mscReadBtn.addEventListener(
      "click",
      () => {
        void this.handleReadSectors();
      },
      { signal },
    );
  }

  private async syncVbusFromTransport(notifyOnChange: boolean): Promise<void> {
    try {
      const next = Boolean(await this.transport.is_usb_vbus());
      const changed = next !== this.vbusAttached;
      this.vbusAttached = next;
      this.updateVbusUi();
      if (changed && notifyOnChange) {
        this.callbacks.onVbusChange?.(next);
      }
    } catch {
      // Ignore transient query errors.
    }
  }

  private setBusy(nextBusy: boolean): void {
    this.busy = nextBusy;
    this.updateControlsState();
  }

  private updateControlsState(): void {
    this.toggleVbusBtn.disabled = this.busy;
    this.enumerateBtn.disabled = this.busy;
    this.p7InfoBtn.disabled = this.busy;
    this.p7StorageEl.disabled = this.busy;
    this.p7FilenameEl.disabled = this.busy;
    this.mscInfoBtn.disabled = this.busy;
    this.mscLbaEl.disabled = this.busy;
    this.mscCountEl.disabled = this.busy;
    this.mscReadBtn.disabled = this.busy;

    const hasFile = this.selectedFile !== null;
    const hasName = this.p7FilenameEl.value.trim().length > 0;
    this.p7SendBtn.disabled = this.busy || !hasFile || !hasName;
  }

  private updateVbusUi(): void {
    this.statusPillEl.classList.toggle("attached", this.vbusAttached);
    this.statusTextEl.textContent = this.vbusAttached ? "VBUS Attached" : "Cable Detached";
    this.toggleVbusBtn.textContent = this.vbusAttached ? "Detach USB Cable" : "Attach USB Cable";
    this.toggleVbusBtn.classList.toggle("vusb-btn-attached", this.vbusAttached);
    this.toggleVbusBtn.classList.toggle("vusb-btn-primary", !this.vbusAttached);
  }

  private clearBanner(): void {
    this.bannerEl.textContent = "";
    this.bannerEl.classList.add("hidden");
    this.bannerEl.classList.remove("ok", "error", "info");
  }

  private setBanner(message: string, variant: BannerVariant): void {
    this.bannerEl.textContent = message;
    this.bannerEl.classList.remove("hidden", "ok", "error", "info");
    this.bannerEl.classList.add(variant);
  }

  private renderDeviceDescriptors(): void {
    const info = this.deviceInfo;
    this.modePillEl.classList.remove("protocol7", "mass_storage", "unknown");

    if (!info) {
      this.modePillEl.textContent = "Not Enumerated";
      this.descEmptyEl.classList.remove("hidden");
      this.descGridEl.classList.add("hidden");
      this.descGridEl.replaceChildren();
      return;
    }

    this.modePillEl.textContent = modeLabel(info.mode);
    this.modePillEl.classList.add(info.mode);
    this.descEmptyEl.classList.add("hidden");
    this.descGridEl.classList.remove("hidden");

    const vidPid = `${formatUsbId(info.vid)}:${formatUsbId(info.pid)}`;
    const bulkIn =
      info.bulkInEp !== null ? `EP${info.bulkInEp} (${info.bulkInMaxPacket} B)` : "None";
    const bulkOut =
      info.bulkOutEp !== null ? `EP${info.bulkOutEp} (${info.bulkOutMaxPacket} B)` : "None";
    const ifaceSummary = `#${info.interfaceNumber} (${formatHexByte(info.interfaceClass)}/${formatHexByte(info.interfaceSubclass)}/${formatHexByte(info.interfaceProtocol)})`;

    const cells: HTMLElement[] = [
      createKvCell("VID : PID", vidPid),
      createKvCell("Product", info.product || "—"),
      createKvCell("Manufacturer", info.manufacturer || "—"),
      createKvCell("Serial", info.serial || "—"),
      createKvCell("Bulk IN Endpoint", bulkIn),
      createKvCell("Bulk OUT Endpoint", bulkOut),
      createKvCell("Interface", ifaceSummary),
    ];

    if (info.interruptInEp !== null) {
      cells.push(createKvCell("Interrupt IN", `EP${info.interruptInEp}`));
    }

    this.descGridEl.replaceChildren(...cells);

    if (info.mode === "mass_storage") {
      this.mscDetailsEl.open = true;
    }
  }

  private renderP7DeviceInfo(): void {
    const info = this.p7Info;
    if (!info) {
      this.p7InfoGridEl.classList.add("hidden");
      this.p7InfoGridEl.replaceChildren();
      return;
    }

    this.p7InfoGridEl.classList.remove("hidden");
    const romStr = info.romCapacityKb > 0 ? `${info.romCapacityKb} KiB` : "—";
    const ramStr = info.ramCapacityKb > 0 ? `${info.ramCapacityKb} KiB` : "—";

    this.p7InfoGridEl.replaceChildren(
      createKvCell("Model", info.model || "—"),
      createKvCell("HWID", info.hwid || "—"),
      createKvCell("CPU", info.cpu || "—"),
      createKvCell("OS Version", info.osVersion || "—"),
      createKvCell("Protocol", info.protocolVersion || "7.00"),
      createKvCell("ROM / RAM", `${romStr} / ${ramStr}`),
    );
  }

  private renderMscInfo(): void {
    const info = this.mscInfo;
    if (!info) {
      this.mscInfoGridEl.classList.add("hidden");
      this.mscInfoGridEl.replaceChildren();
      this.mscSummaryBadgeEl.classList.add("hidden");
      this.mscSummaryBadgeEl.textContent = "";
      return;
    }

    const capLabel = formatByteSize(info.totalBytes);
    this.mscSummaryBadgeEl.textContent = capLabel;
    this.mscSummaryBadgeEl.classList.remove("hidden");
    this.mscInfoGridEl.classList.remove("hidden");

    const vendorProd = [info.inquiry.vendor, info.inquiry.product].filter(Boolean).join(" ") || "—";
    this.mscInfoGridEl.replaceChildren(
      createKvCell("Vendor / Product", vendorProd),
      createKvCell("Revision", info.inquiry.revision || "—"),
      createKvCell("Block Count", info.blockCount.toLocaleString()),
      createKvCell("Block Size", `${info.blockSize} B`),
      createKvCell("Total Capacity", `${capLabel} (${info.totalBytes.toLocaleString()} B)`),
      createKvCell("Removable", info.inquiry.removable ? "Yes" : "No"),
    );
  }

  private async selectFile(file: File): Promise<void> {
    try {
      const bytes = new Uint8Array(await file.arrayBuffer());
      this.selectedFile = { name: file.name, bytes };

      const sanitized = sanitizeCasioFilename(file.name);
      this.p7FilenameEl.value = sanitized;

      this.p7DropzoneEl.classList.add("has-file");
      this.p7DropzoneEl.replaceChildren();
      const title = document.createElement("span");
      title.textContent = file.name;
      const sub = document.createElement("span");
      sub.className = "vusb-dropzone-sub";
      sub.textContent = `${formatByteSize(bytes.length)} (${bytes.length.toLocaleString()} B) · Click or drop to replace`;
      this.p7DropzoneEl.append(title, sub);

      this.updateControlsState();
    } catch (err) {
      this.setBanner(`Failed to read file: ${errorMessage(err)}`, "error");
    }
  }

  private async handleToggleVbus(): Promise<void> {
    if (this.busy) return;
    const next = !this.vbusAttached;
    this.setBusy(true);
    try {
      await this.transport.set_usb_vbus(next);
      this.vbusAttached = next;
      if (!next) {
        this.deviceInfo = null;
        this.p7Info = null;
        this.mscInfo = null;
        this.renderDeviceDescriptors();
        this.renderP7DeviceInfo();
        this.renderMscInfo();
        this.setBanner("USB cable detached (VBUS low).", "info");
      } else {
        this.setBanner(
          "USB cable attached (VBUS high). If Casio OS shows the USB menu, press F1: DataTrans.",
          "info",
        );
      }
      this.updateVbusUi();
      this.callbacks.onVbusChange?.(next);
    } catch (err) {
      const msg = errorMessage(err);
      this.setBanner(msg, "error");
      this.callbacks.showToast(msg, "error");
    } finally {
      this.setBusy(false);
    }
  }

  private async handleEnumerate(): Promise<void> {
    if (this.busy) return;
    this.setBusy(true);
    this.setBanner("Enumerating USB device…", "info");
    try {
      const raw = await this.transport.usb_enumerate_json();
      const parsed = parseUsbDeviceInfo(raw);
      if (!parsed) {
        throw new Error("Received invalid USB device descriptor JSON.");
      }
      this.deviceInfo = parsed;
      this.renderDeviceDescriptors();
      const label = `${formatUsbId(parsed.vid)}:${formatUsbId(parsed.pid)} (${modeLabel(parsed.mode)})`;
      this.setBanner(`Enumerated ${label}.`, "ok");
      this.callbacks.showToast(`USB enumerated: ${label}`, "ok");
    } catch (err) {
      const msg = errorMessage(err);
      this.setBanner(msg, "error");
      this.callbacks.showToast(msg, "error");
    } finally {
      await this.syncVbusFromTransport(true);
      this.setBusy(false);
    }
  }

  private async handleQueryP7Info(): Promise<void> {
    if (this.busy) return;
    this.setBusy(true);
    this.setBanner("Querying Casio Protocol 7.00 Device Info (0x01)…", "info");
    try {
      const raw = await this.transport.usb_p7_device_info_json();
      const parsed = parseP7DeviceInfo(raw);
      if (!parsed) {
        throw new Error("Received invalid Protocol 7.00 device info JSON.");
      }
      this.p7Info = parsed;
      if (parsed.device) {
        this.deviceInfo = parsed.device;
        this.renderDeviceDescriptors();
      }
      this.renderP7DeviceInfo();
      const summary = [parsed.model, parsed.osVersion ? `OS ${parsed.osVersion}` : ""]
        .filter(Boolean)
        .join(" · ");
      this.setBanner(`Protocol 7.00 ready: ${summary || "Device info received"}.`, "ok");
    } catch (err) {
      const msg = errorMessage(err);
      this.setBanner(msg, "error");
      this.callbacks.showToast(msg, "error");
    } finally {
      await this.syncVbusFromTransport(true);
      this.setBusy(false);
    }
  }

  private async handleSendFile(): Promise<void> {
    if (this.busy || !this.selectedFile) return;
    const storage = this.p7StorageEl.value.trim() || "fls0";
    const filename = this.p7FilenameEl.value.trim();
    if (!filename) {
      this.setBanner("Enter a destination filename before sending.", "error");
      return;
    }

    this.setBusy(true);
    this.setBanner(
      `Sending ${filename} (${formatByteSize(this.selectedFile.bytes.length)}) to ${storage} over Protocol 7.00…`,
      "info",
    );
    try {
      const raw = await this.transport.usb_p7_send_file(storage, filename, this.selectedFile.bytes);
      const parsed = parseP7SendResult(raw);
      const sentName = parsed?.filename || filename;
      const sentStorage = parsed?.storage || storage;
      const sentBytes = parsed?.bytes ?? this.selectedFile.bytes.length;
      const okMsg = `Sent ${sentName} (${formatByteSize(sentBytes)}) to ${sentStorage} over USB Protocol 7.00.`;
      this.setBanner(okMsg, "ok");
      this.callbacks.showToast(okMsg, "ok");
      await this.callbacks.onFlashChanged?.();
    } catch (err) {
      const msg = errorMessage(err);
      this.setBanner(msg, "error");
      this.callbacks.showToast(msg, "error");
    } finally {
      await this.syncVbusFromTransport(true);
      this.setBusy(false);
    }
  }

  private async handleQueryMscInfo(): Promise<void> {
    if (this.busy) return;
    this.setBusy(true);
    this.setBanner("Querying USB Mass Storage SCSI INQUIRY & READ CAPACITY(10)…", "info");
    try {
      const raw = await this.transport.usb_msc_info_json();
      const parsed = parseMscInfo(raw);
      if (!parsed) {
        throw new Error("Received invalid USB Mass Storage info JSON.");
      }
      this.mscInfo = parsed;
      if (parsed.device) {
        this.deviceInfo = parsed.device;
        this.renderDeviceDescriptors();
      }
      this.renderMscInfo();
      this.mscDetailsEl.open = true;
      const msg = `SCSI ready: ${parsed.inquiry.vendor} ${parsed.inquiry.product} (${formatByteSize(parsed.totalBytes)}).`.trim();
      this.setBanner(msg, "ok");
    } catch (err) {
      const msg = errorMessage(err);
      this.setBanner(msg, "error");
      this.callbacks.showToast(msg, "error");
    } finally {
      await this.syncVbusFromTransport(true);
      this.setBusy(false);
    }
  }

  private async handleReadSectors(): Promise<void> {
    if (this.busy) return;
    const rawLba = Number.parseInt(this.mscLbaEl.value, 10);
    const rawCount = Number.parseInt(this.mscCountEl.value, 10);
    const lba = Number.isFinite(rawLba) && rawLba >= 0 ? rawLba : 0;
    const count = Number.isFinite(rawCount) ? Math.min(4, Math.max(1, rawCount)) : 1;
    this.mscLbaEl.value = String(lba);
    this.mscCountEl.value = String(count);

    this.setBusy(true);
    this.setBanner(`Reading ${count} sector${count === 1 ? "" : "s"} from LBA ${lba}…`, "info");
    try {
      const data = await this.transport.usb_msc_read_sectors(lba, count);
      const blockSize = this.mscInfo?.blockSize && this.mscInfo.blockSize > 0 ? this.mscInfo.blockSize : 512;
      const baseOffset = lba * blockSize;
      const dump = formatSectorHexDump(data, baseOffset);
      this.mscDumpEl.textContent = dump || "(0 bytes returned)";
      this.mscDumpEl.classList.remove("hidden");
      this.setBanner(
        `Read ${data.length.toLocaleString()} bytes (${count} sector${count === 1 ? "" : "s"} at LBA ${lba}).`,
        "ok",
      );
    } catch (err) {
      const msg = errorMessage(err);
      this.setBanner(msg, "error");
      this.callbacks.showToast(msg, "error");
    } finally {
      await this.syncVbusFromTransport(true);
      this.setBusy(false);
    }
  }
}
