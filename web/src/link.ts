/**
 * 3-Pin Serial Link (SCIF0):
 * - Virtual tab-to-tab cable via BroadcastChannel
 * - Physical USB-to-Serial / 3-pin adapter bridge via WebSerial API
 * - Live Hex/ASCII serial console and manual RX injection
 */

import "./link.css";

export interface SerialLinkTransport {
  scif_drain_tx?: () => Uint8Array | Promise<Uint8Array>;
  scif_inject_rx?: (bytes: Uint8Array) => void | Promise<void>;
}

export type LinkTransportMode = "tabs" | "serial";
export type SerialParity = "none" | "even" | "odd";
export type SerialStopBits = 1 | 2;

export interface SerialOptionsLike {
  baudRate: number;
  dataBits?: 7 | 8;
  stopBits?: SerialStopBits;
  parity?: SerialParity;
  bufferSize?: number;
  flowControl?: "none" | "hardware";
}

export interface SerialPortInfoLike {
  usbVendorId?: number;
  usbProductId?: number;
}

export interface SerialPortLike {
  readable: ReadableStream<Uint8Array> | null;
  writable: WritableStream<Uint8Array> | null;
  open(options: SerialOptionsLike): Promise<void>;
  close(): Promise<void>;
  getInfo?: () => SerialPortInfoLike;
  addEventListener?: (
    type: string,
    listener: EventListenerOrEventListenerObject,
    options?: boolean | AddEventListenerOptions,
  ) => void;
  removeEventListener?: (
    type: string,
    listener: EventListenerOrEventListenerObject,
    options?: boolean | EventListenerOptions,
  ) => void;
}

export interface SerialApiLike {
  requestPort(options?: {
    filters?: Array<{ usbVendorId?: number; usbProductId?: number }>;
  }): Promise<SerialPortLike>;
  getPorts?: () => Promise<SerialPortLike[]>;
}

export interface NavigatorWithSerial extends Navigator {
  serial?: SerialApiLike;
}

export interface HexDumpRow {
  hex: string;
  ascii: string;
}

type LinkMessage =
  | { type: "hello"; peerId: string }
  | { type: "ping"; peerId: string }
  | { type: "pong"; peerId: string }
  | { type: "bye"; peerId: string }
  | { type: "data"; peerId: string; bytes: Uint8Array };

type LogEntry =
  | { kind: "data"; ts: string; dir: "tx" | "rx"; source: string; bytes: Uint8Array }
  | { kind: "sys"; ts: string; message: string };

type SendMode = "ascii" | "hex";
type LineEnding = "none" | "cr" | "lf" | "crlf";

const CHANNEL_PREFIX = "sh7305-serial-link:";
const DEFAULT_CHANNEL = "default";
const HEARTBEAT_MS = 2500;
const PEER_TTL_MS = 7500;
const MAX_LOG_ENTRIES = 300;
const BYTES_PER_ROW = 16;

const BAUD_RATES = [9600, 38400, 57600, 115200] as const;

export function isWebSerialSupported(): boolean {
  return (
    typeof navigator !== "undefined" &&
    typeof (navigator as NavigatorWithSerial).serial?.requestPort === "function"
  );
}

function makePeerId(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  return `peer-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

function formatTimestamp(now = new Date()): string {
  const hh = String(now.getHours()).padStart(2, "0");
  const mm = String(now.getMinutes()).padStart(2, "0");
  const ss = String(now.getSeconds()).padStart(2, "0");
  const ms = String(now.getMilliseconds()).padStart(3, "0");
  return `${hh}:${mm}:${ss}.${ms}`;
}

export function formatByteCount(n: number): string {
  if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(2)} MiB`;
  if (n >= 1024) return `${(n / 1024).toFixed(1)} KiB`;
  return `${n} B`;
}

function toUint8Array(value: unknown): Uint8Array | null {
  if (value instanceof Uint8Array) return value;
  if (value instanceof ArrayBuffer) return new Uint8Array(value);
  if (ArrayBuffer.isView(value)) {
    return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
  }
  if (Array.isArray(value)) {
    return Uint8Array.from(value.map((n) => Number(n) & 0xff));
  }
  return null;
}

export function parseHexBytes(
  raw: string,
): { ok: true; bytes: Uint8Array } | { ok: false; error: string } {
  const trimmed = raw.trim();
  if (!trimmed) {
    return { ok: false, error: "Enter one or more hex bytes (e.g. 5A A5 0D 0A)." };
  }

  const tokens = trimmed.split(/[\s,;]+/).filter(Boolean);
  const out: number[] = [];

  for (const rawToken of tokens) {
    const token = rawToken.replace(/^0x/i, "");
    if (!/^[0-9a-fA-F]+$/.test(token)) {
      return { ok: false, error: `Invalid hex token "${rawToken}".` };
    }
    if (token.length <= 2) {
      out.push(Number.parseInt(token, 16));
    } else if (token.length % 2 === 0) {
      for (let i = 0; i < token.length; i += 2) {
        out.push(Number.parseInt(token.slice(i, i + 2), 16));
      }
    } else {
      return {
        ok: false,
        error: `Hex token "${rawToken}" has an odd number of digits.`,
      };
    }
  }

  return { ok: true, bytes: new Uint8Array(out) };
}

export function formatAsciiChunk(bytes: Uint8Array): string {
  let ascii = "";
  for (let i = 0; i < bytes.length; i++) {
    const b = bytes[i]!;
    ascii += b >= 0x20 && b <= 0x7e ? String.fromCharCode(b) : ".";
  }
  return ascii;
}

export function formatHexDumpRows(bytes: Uint8Array, bytesPerRow = BYTES_PER_ROW): HexDumpRow[] {
  const width = Math.max(1, Math.floor(bytesPerRow));
  const rows: HexDumpRow[] = [];
  for (let offset = 0; offset < bytes.length; offset += width) {
    const slice = bytes.subarray(offset, offset + width);
    const hexParts: string[] = [];
    for (let i = 0; i < slice.length; i++) {
      hexParts.push(slice[i]!.toString(16).toUpperCase().padStart(2, "0"));
    }
    rows.push({
      hex: hexParts.join(" ").padEnd(width * 3 - 1, " "),
      ascii: formatAsciiChunk(slice),
    });
  }
  return rows;
}

export function formatHexDump(bytes: Uint8Array, bytesPerRow = BYTES_PER_ROW): string {
  return formatHexDumpRows(bytes, bytesPerRow)
    .map((row) => `${row.hex}  ${row.ascii}`)
    .join("\n");
}

function encodeAscii(text: string, eol: LineEnding): Uint8Array {
  const suffix = eol === "cr" ? "\r" : eol === "lf" ? "\n" : eol === "crlf" ? "\r\n" : "";
  return new TextEncoder().encode(text + suffix);
}

function formatFraming(baudRate: number, parity: SerialParity, stopBits: SerialStopBits): string {
  const parityChar = parity === "even" ? "E" : parity === "odd" ? "O" : "N";
  return `${baudRate} 8${parityChar}${stopBits}`;
}

function formatPortInfoTag(info: SerialPortInfoLike | undefined): string {
  if (!info || info.usbVendorId === undefined || info.usbProductId === undefined) return "";
  const vid = info.usbVendorId.toString(16).toUpperCase().padStart(4, "0");
  const pid = info.usbProductId.toString(16).toUpperCase().padStart(4, "0");
  return ` (USB ${vid}:${pid})`;
}

function buildEntryElement(entry: LogEntry): HTMLElement {
  const row = document.createElement("div");
  if (entry.kind === "sys") {
    row.className = "slink-entry sys";
    const head = document.createElement("div");
    head.className = "slink-entry-head";

    const ts = document.createElement("span");
    ts.className = "slink-ts";
    ts.textContent = entry.ts;

    const dir = document.createElement("span");
    dir.className = "slink-dir sys";
    dir.textContent = "SYS";

    const msg = document.createElement("span");
    msg.className = "slink-sys-msg";
    msg.textContent = entry.message;

    head.append(ts, dir, msg);
    row.append(head);
    return row;
  }

  row.className = `slink-entry ${entry.dir}`;

  const head = document.createElement("div");
  head.className = "slink-entry-head";

  const ts = document.createElement("span");
  ts.className = "slink-ts";
  ts.textContent = entry.ts;

  const dir = document.createElement("span");
  dir.className = `slink-dir ${entry.dir}`;
  dir.textContent = entry.dir.toUpperCase();

  const meta = document.createElement("span");
  const countLabel = entry.bytes.length === 1 ? "1 B" : `${entry.bytes.length} B`;
  meta.textContent = entry.source ? `${countLabel} · ${entry.source}` : countLabel;

  head.append(ts, dir, meta);

  const dump = document.createElement("div");
  dump.className = "slink-dump";

  for (const dumpRow of formatHexDumpRows(entry.bytes, BYTES_PER_ROW)) {
    const line = document.createElement("div");
    line.className = "slink-dump-row";

    const hexEl = document.createElement("span");
    hexEl.className = "slink-hex";
    hexEl.textContent = dumpRow.hex;

    const asciiEl = document.createElement("span");
    asciiEl.className = "slink-ascii";
    asciiEl.textContent = dumpRow.ascii;

    line.append(hexEl, asciiEl);
    dump.append(line);
  }

  row.append(head, dump);
  return row;
}

export class SerialLinkModal {
  private readonly dialog: HTMLDialogElement;
  private readonly emu: SerialLinkTransport;
  private readonly signal: AbortSignal;
  private readonly peerId = makePeerId();

  private mode: LinkTransportMode = "tabs";
  private draining = false;

  // BroadcastChannel state
  private channel: BroadcastChannel | null = null;
  private channelName = DEFAULT_CHANNEL;
  private peers = new Map<string, number>();
  private heartbeatTimer: number | null = null;

  // WebSerial state
  private serialPort: SerialPortLike | null = null;
  private serialReader: ReadableStreamDefaultReader<Uint8Array> | null = null;
  private serialWriter: WritableStreamDefaultWriter<Uint8Array> | null = null;
  private serialReadLoopPromise: Promise<void> | null = null;
  private serialWriteChain: Promise<void> = Promise.resolve();
  private serialDisconnectHandler: (() => void) | null = null;
  private serialConnected = false;
  private serialBusy = false;
  private serialClosing = false;
  private serialFramingLabel = "";
  private serialPortTag = "";

  // Console state
  private entries: LogEntry[] = [];
  private renderedCount = 0;
  private needsFullRender = true;
  private txBytes = 0;
  private rxBytes = 0;

  // DOM elements
  private txPillEl!: HTMLElement;
  private rxPillEl!: HTMLElement;
  private unsupportedBannerEl!: HTMLElement;
  private modeTabButtons!: HTMLButtonElement[];
  private tabsPanelEl!: HTMLElement;
  private serialPanelEl!: HTMLElement;
  private tabsBadgeDotEl!: HTMLElement;
  private serialBadgeDotEl!: HTMLElement;

  // Tabs mode DOM
  private statusDotEl!: HTMLElement;
  private statusTextEl!: HTMLElement;
  private channelInputEl!: HTMLInputElement;
  private toggleCableBtn!: HTMLButtonElement;

  // WebSerial mode DOM
  private serialUnsupportedEl!: HTMLElement;
  private serialStatusDotEl!: HTMLElement;
  private serialStatusTextEl!: HTMLElement;
  private serialBadgeEl!: HTMLElement;
  private serialBaudEl!: HTMLSelectElement;
  private serialStopBitsEl!: HTMLSelectElement;
  private serialParityEl!: HTMLSelectElement;
  private serialToggleBtn!: HTMLButtonElement;

  // Console + footer DOM
  private autoScrollEl!: HTMLInputElement;
  private logEl!: HTMLElement;
  private sendModeEl!: HTMLSelectElement;
  private sendEolEl!: HTMLSelectElement;
  private sendInputEl!: HTMLInputElement;
  private sendErrorEl!: HTMLElement;
  private footerHintEl!: HTMLElement;

  constructor(dialog: HTMLDialogElement, emu: SerialLinkTransport, signal: AbortSignal) {
    this.dialog = dialog;
    this.emu = emu;
    this.signal = signal;

    this.dialog.classList.add("modal", "slink-dialog");
    this.buildDom();
    this.bindEvents(signal);
    this.updateModeUi();
    this.updateStatusUi();
    this.updateSerialUi();
    this.updateCountersUi();
    this.updateSendModeUi();
  }

  open(): void {
    this.pruneStalePeers();
    this.updateStatusUi();
    this.updateSerialUi();
    this.updateCountersUi();
    this.syncLogDom();
    if (!this.dialog.open) {
      this.dialog.showModal();
    }
  }

  close(): void {
    if (this.dialog.open) {
      this.dialog.close();
    }
  }

  /** Returns the active transport mode tab shown in the modal. */
  getMode(): LinkTransportMode {
    return this.mode;
  }

  /** Switches the transport mode tab ("tabs" or "serial"). */
  setMode(mode: LinkTransportMode): void {
    if (this.mode === mode) return;
    this.mode = mode;
    this.updateModeUi();
  }

  /**
   * Returns true when EITHER a BroadcastChannel peer tab is linked
   * OR a hardware WebSerial port is open.
   */
  isLinked(): boolean {
    return (this.channel !== null && this.peers.size > 0) || this.serialConnected;
  }

  /**
   * Accepts SCIF0 TX bytes drained from the emulator (e.g. pushed by a Web Worker
   * on frame updates), logs them, and forwards them to connected BroadcastChannel
   * peers and/or the open WebSerial port.
   */
  handleEmulatedTx(bytes: Uint8Array): void {
    if (!bytes || bytes.length === 0) return;

    // Copy out of WASM linear memory view before logging, posting, or writing.
    const copy = new Uint8Array(bytes);
    this.txBytes += copy.length;

    const hasChannel = this.channel !== null;
    if (hasChannel) {
      try {
        const msg: LinkMessage = { type: "data", peerId: this.peerId, bytes: copy };
        this.channel!.postMessage(msg);
      } catch {
        // Ignore transient channel post errors if tab is closing.
      }
    }

    const hasSerial = this.serialConnected && this.serialWriter !== null;
    if (hasSerial) {
      this.enqueueSerialWrite(copy);
    }

    const sources: string[] = [];
    if (hasSerial) sources.push("serial");
    if (hasChannel) sources.push(this.peers.size > 0 ? "peer" : "channel");

    this.pushLog({
      kind: "data",
      ts: formatTimestamp(),
      dir: "tx",
      source: sources.length > 0 ? sources.join(" + ") : "local",
      bytes: copy,
    });
  }

  /**
   * Polls `scif_drain_tx()` (sync or async) and forwards any drained bytes via `handleEmulatedTx`.
   */
  poll(): void {
    if (this.draining) return;
    const drained = this.emu.scif_drain_tx?.();
    if (!drained) return;

    if (drained instanceof Uint8Array) {
      if (drained.length > 0) {
        this.handleEmulatedTx(drained);
      }
      return;
    }

    this.draining = true;
    void Promise.resolve(drained)
      .then((bytes) => {
        if (bytes && bytes.length > 0) {
          this.handleEmulatedTx(bytes);
        }
      })
      .catch(() => {
        // Ignore transient worker drain errors.
      })
      .finally(() => {
        this.draining = false;
      });
  }

  /** Alias for `poll()` preserved for frame-loop callers. */
  tick(): void {
    this.poll();
  }

  private injectRx(bytes: Uint8Array, source: string): void {
    if (bytes.length === 0) return;
    try {
      const result = this.emu.scif_inject_rx?.(bytes);
      if (result && typeof (result as Promise<void>).catch === "function") {
        void (result as Promise<void>).catch(() => {
          // Ignore transient worker RX injection errors.
        });
      }
    } catch {
      // Ignore transient synchronous RX injection errors.
    }
    this.rxBytes += bytes.length;
    this.pushLog({
      kind: "data",
      ts: formatTimestamp(),
      dir: "rx",
      source,
      bytes,
    });
  }

  private buildDom(): void {
    const baudOptionsHtml = BAUD_RATES.map(
      (rate) => `<option value="${rate}"${rate === 9600 ? " selected" : ""}>${rate}</option>`,
    ).join("");

    this.dialog.innerHTML = `
      <div class="modal-header">
        <div class="slink-header-title">
          <h2>Serial Link (SCIF0 · 3-Pin)</h2>
          <div class="slink-counters">
            <span class="slink-pill slink-pill-tx" data-slink="tx-pill">TX 0 B</span>
            <span class="slink-pill slink-pill-rx" data-slink="rx-pill">RX 0 B</span>
          </div>
        </div>
        <button class="icon-btn" type="button" data-slink="close" aria-label="Close">&times;</button>
      </div>

      <div class="modal-body slink-body">
        <div class="slink-banner warn hidden" data-slink="unsupported-banner"></div>

        <div class="slink-mode-bar" role="tablist" aria-label="Serial transport mode">
          <button
            class="slink-mode-btn active"
            type="button"
            role="tab"
            aria-selected="true"
            data-slink-mode="tabs"
          >
            <span class="slink-mode-dot hidden" data-slink="tabs-dot"></span>
            Virtual Tabs
          </button>
          <button
            class="slink-mode-btn"
            type="button"
            role="tab"
            aria-selected="false"
            data-slink-mode="serial"
          >
            <span class="slink-mode-dot hidden" data-slink="serial-dot"></span>
            Hardware Serial (WebSerial)
          </button>
        </div>

        <div class="slink-cable-card" data-slink="panel-tabs">
          <div class="slink-cable-top">
            <div class="slink-status-wrap">
              <span class="slink-dot" data-slink="status-dot"></span>
              <span class="slink-status-text" data-slink="status-text">Cable disconnected</span>
            </div>
            <div class="slink-cable-controls">
              <label class="slink-channel-label">
                Channel
                <input
                  class="slink-input slink-channel-input"
                  type="text"
                  value="${DEFAULT_CHANNEL}"
                  maxlength="48"
                  spellcheck="false"
                  data-slink="channel-input"
                  aria-label="Serial link channel name"
                />
              </label>
              <button class="slink-btn slink-btn-primary" type="button" data-slink="toggle-cable">
                Connect Cable
              </button>
            </div>
          </div>
        </div>

        <div class="slink-cable-card hidden" data-slink="panel-serial">
          <div class="slink-banner warn hidden" data-slink="serial-unsupported"></div>
          <div class="slink-cable-top">
            <div class="slink-status-wrap">
              <span class="slink-dot" data-slink="serial-status-dot"></span>
              <span class="slink-status-text" data-slink="serial-status-text">Serial port disconnected</span>
              <span class="slink-conn-badge hidden" data-slink="serial-badge"></span>
            </div>
            <button class="slink-btn slink-btn-primary" type="button" data-slink="serial-toggle">
              Connect Serial Port…
            </button>
          </div>
          <div class="slink-serial-config">
            <label class="slink-field-label">
              Baud
              <select class="slink-select" data-slink="serial-baud" aria-label="Baud rate">
                ${baudOptionsHtml}
              </select>
            </label>
            <label class="slink-field-label">
              Stop bits
              <select class="slink-select" data-slink="serial-stopbits" aria-label="Stop bits">
                <option value="2" selected>2 (Casio 8N2)</option>
                <option value="1">1</option>
              </select>
            </label>
            <label class="slink-field-label">
              Parity
              <select class="slink-select" data-slink="serial-parity" aria-label="Parity">
                <option value="none" selected>None</option>
                <option value="even">Even</option>
                <option value="odd">Odd</option>
              </select>
            </label>
          </div>
        </div>

        <div class="slink-console-section">
          <div class="slink-console-bar">
            <span class="slink-console-title">Live Traffic Console</span>
            <div class="slink-console-actions">
              <label class="slink-check">
                <input type="checkbox" checked data-slink="autoscroll" />
                Auto-scroll
              </label>
              <button class="slink-btn" type="button" data-slink="clear-log">Clear</button>
            </div>
          </div>
          <div class="slink-log" data-slink="log" role="log" aria-live="off"></div>
        </div>

        <form class="slink-send-form" data-slink="send-form">
          <div class="slink-send-row">
            <select class="slink-select" data-slink="send-mode" aria-label="Input format">
              <option value="ascii">ASCII</option>
              <option value="hex">Hex</option>
            </select>
            <select class="slink-select" data-slink="send-eol" aria-label="Line ending">
              <option value="none">No EOL</option>
              <option value="cr">CR (\\r)</option>
              <option value="lf">LF (\\n)</option>
              <option value="crlf">CRLF (\\r\\n)</option>
            </select>
            <input
              class="slink-input slink-send-input"
              type="text"
              spellcheck="false"
              autocomplete="off"
              data-slink="send-input"
              aria-label="Bytes to send to SCIF0 RX"
            />
            <button class="slink-btn slink-btn-primary" type="submit" data-slink="send-btn">
              Send RX
            </button>
          </div>
          <div class="slink-send-error" data-slink="send-error"></div>
        </form>
      </div>

      <div class="modal-footer">
        <span class="slink-footer-hint" data-slink="footer-hint"></span>
        <div class="modal-footer-actions">
          <button class="slink-btn" type="button" data-slink="done">Done</button>
        </div>
      </div>
    `;

    this.txPillEl = this.dialog.querySelector('[data-slink="tx-pill"]')!;
    this.rxPillEl = this.dialog.querySelector('[data-slink="rx-pill"]')!;
    this.unsupportedBannerEl = this.dialog.querySelector('[data-slink="unsupported-banner"]')!;
    this.modeTabButtons = Array.from(
      this.dialog.querySelectorAll<HTMLButtonElement>("[data-slink-mode]"),
    );
    this.tabsPanelEl = this.dialog.querySelector('[data-slink="panel-tabs"]')!;
    this.serialPanelEl = this.dialog.querySelector('[data-slink="panel-serial"]')!;
    this.tabsBadgeDotEl = this.dialog.querySelector('[data-slink="tabs-dot"]')!;
    this.serialBadgeDotEl = this.dialog.querySelector('[data-slink="serial-dot"]')!;

    this.statusDotEl = this.dialog.querySelector('[data-slink="status-dot"]')!;
    this.statusTextEl = this.dialog.querySelector('[data-slink="status-text"]')!;
    this.channelInputEl = this.dialog.querySelector('[data-slink="channel-input"]')!;
    this.toggleCableBtn = this.dialog.querySelector('[data-slink="toggle-cable"]')!;

    this.serialUnsupportedEl = this.dialog.querySelector('[data-slink="serial-unsupported"]')!;
    this.serialStatusDotEl = this.dialog.querySelector('[data-slink="serial-status-dot"]')!;
    this.serialStatusTextEl = this.dialog.querySelector('[data-slink="serial-status-text"]')!;
    this.serialBadgeEl = this.dialog.querySelector('[data-slink="serial-badge"]')!;
    this.serialBaudEl = this.dialog.querySelector('[data-slink="serial-baud"]')!;
    this.serialStopBitsEl = this.dialog.querySelector('[data-slink="serial-stopbits"]')!;
    this.serialParityEl = this.dialog.querySelector('[data-slink="serial-parity"]')!;
    this.serialToggleBtn = this.dialog.querySelector('[data-slink="serial-toggle"]')!;

    this.autoScrollEl = this.dialog.querySelector('[data-slink="autoscroll"]')!;
    this.logEl = this.dialog.querySelector('[data-slink="log"]')!;
    this.sendModeEl = this.dialog.querySelector('[data-slink="send-mode"]')!;
    this.sendEolEl = this.dialog.querySelector('[data-slink="send-eol"]')!;
    this.sendInputEl = this.dialog.querySelector('[data-slink="send-input"]')!;
    this.sendErrorEl = this.dialog.querySelector('[data-slink="send-error"]')!;
    this.footerHintEl = this.dialog.querySelector('[data-slink="footer-hint"]')!;

    if (
      typeof this.emu.scif_drain_tx !== "function" ||
      typeof this.emu.scif_inject_rx !== "function"
    ) {
      this.unsupportedBannerEl.textContent =
        "SCIF0 serial bridge is not available in the current WASM build yet. Rebuild WASM to enable TX/RX.";
      this.unsupportedBannerEl.classList.remove("hidden");
    }

    if (!isWebSerialSupported()) {
      this.serialUnsupportedEl.textContent =
        "WebSerial is unavailable in this browser (e.g. Firefox or Safari). Open this page in Chrome, Edge, or another Chromium browser over HTTPS or localhost to bridge a physical 3-pin serial adapter.";
      this.serialUnsupportedEl.classList.remove("hidden");
    }
  }

  private bindEvents(signal: AbortSignal): void {
    const close = () => this.close();
    this.dialog.querySelector('[data-slink="close"]')!.addEventListener("click", close, { signal });
    this.dialog.querySelector('[data-slink="done"]')!.addEventListener("click", close, { signal });

    // Close on backdrop click
    this.dialog.addEventListener(
      "click",
      (e) => {
        if (e.target === this.dialog) this.close();
      },
      { signal },
    );

    for (const btn of this.modeTabButtons) {
      btn.addEventListener(
        "click",
        () => {
          const nextMode = btn.dataset.slinkMode as LinkTransportMode | undefined;
          if (nextMode === "tabs" || nextMode === "serial") {
            this.setMode(nextMode);
          }
        },
        { signal },
      );
    }

    this.toggleCableBtn.addEventListener(
      "click",
      () => {
        if (this.channel !== null) {
          this.disconnectCable();
        } else {
          this.connectCable();
        }
      },
      { signal },
    );

    this.channelInputEl.addEventListener(
      "change",
      () => {
        const nextName = this.channelInputEl.value.trim() || DEFAULT_CHANNEL;
        this.channelInputEl.value = nextName;
        if (nextName === this.channelName) return;
        this.channelName = nextName;
        if (this.channel !== null) {
          this.disconnectCable(true);
          this.connectCable();
        }
      },
      { signal },
    );

    this.serialToggleBtn.addEventListener(
      "click",
      () => {
        if (this.serialBusy) return;
        if (this.serialConnected || this.serialPort !== null) {
          void this.disconnectSerial(false);
        } else {
          void this.connectSerial();
        }
      },
      { signal },
    );

    this.dialog.querySelector('[data-slink="clear-log"]')!.addEventListener(
      "click",
      () => {
        this.entries = [];
        this.renderedCount = 0;
        this.needsFullRender = true;
        this.txBytes = 0;
        this.rxBytes = 0;
        this.updateCountersUi();
        this.syncLogDom();
      },
      { signal },
    );

    this.sendModeEl.addEventListener(
      "change",
      () => {
        this.sendErrorEl.textContent = "";
        this.updateSendModeUi();
      },
      { signal },
    );

    this.sendInputEl.addEventListener(
      "input",
      () => {
        if (this.sendErrorEl.textContent) {
          this.sendErrorEl.textContent = "";
        }
      },
      { signal },
    );

    this.dialog.querySelector('[data-slink="send-form"]')!.addEventListener(
      "submit",
      (e) => {
        e.preventDefault();
        this.handleManualSend();
      },
      { signal },
    );

    const teardown = () => {
      this.disconnectCable(true);
      void this.disconnectSerial(true);
    };
    window.addEventListener("pagehide", teardown, { signal });
    window.addEventListener("beforeunload", teardown, { signal });
    signal.addEventListener("abort", teardown, { once: true });
  }

  // ── BroadcastChannel virtual 3-pin cable ───────────────────────────────

  private connectCable(): void {
    if (typeof BroadcastChannel === "undefined") {
      this.unsupportedBannerEl.textContent =
        "BroadcastChannel is unavailable in this browser; two-tab cable linking cannot start.";
      this.unsupportedBannerEl.classList.remove("hidden");
      return;
    }

    const name = this.channelInputEl.value.trim() || DEFAULT_CHANNEL;
    this.channelName = name;
    this.channelInputEl.value = name;

    const ch = new BroadcastChannel(CHANNEL_PREFIX + name);
    this.channel = ch;
    this.peers.clear();

    ch.onmessage = (event: MessageEvent<unknown>) => {
      this.handleChannelMessage(event.data);
    };

    this.postChannel({ type: "hello", peerId: this.peerId });

    this.heartbeatTimer = window.setInterval(() => {
      this.pruneStalePeers();
      this.postChannel({ type: "ping", peerId: this.peerId });
    }, HEARTBEAT_MS);

    this.pushLog({
      kind: "sys",
      ts: formatTimestamp(),
      message: `Cable connected on channel "${name}"`,
    });
    this.updateStatusUi();
  }

  private disconnectCable(silent = false): void {
    if (this.heartbeatTimer !== null) {
      window.clearInterval(this.heartbeatTimer);
      this.heartbeatTimer = null;
    }
    if (this.channel !== null) {
      this.postChannel({ type: "bye", peerId: this.peerId });
      this.channel.onmessage = null;
      this.channel.close();
      this.channel = null;
    }
    this.peers.clear();
    if (!silent) {
      this.pushLog({
        kind: "sys",
        ts: formatTimestamp(),
        message: "Cable disconnected",
      });
    }
    this.updateStatusUi();
  }

  private postChannel(msg: LinkMessage): void {
    if (!this.channel) return;
    try {
      this.channel.postMessage(msg);
    } catch {
      // Ignore closed channel errors during teardown.
    }
  }

  private handleChannelMessage(raw: unknown): void {
    if (!raw || typeof raw !== "object") return;
    const msg = raw as Partial<LinkMessage>;
    if (typeof msg.peerId !== "string" || msg.peerId === this.peerId) return;

    const prevCount = this.peers.size;

    switch (msg.type) {
      case "hello":
      case "ping": {
        this.peers.set(msg.peerId, Date.now());
        this.postChannel({ type: "pong", peerId: this.peerId });
        if (this.peers.size !== prevCount) {
          this.pushLog({
            kind: "sys",
            ts: formatTimestamp(),
            message: `Peer joined (${this.peers.size} linked)`,
          });
          this.updateStatusUi();
        }
        break;
      }
      case "pong": {
        this.peers.set(msg.peerId, Date.now());
        if (this.peers.size !== prevCount) {
          this.pushLog({
            kind: "sys",
            ts: formatTimestamp(),
            message: `Peer linked (${this.peers.size} linked)`,
          });
          this.updateStatusUi();
        }
        break;
      }
      case "bye": {
        if (this.peers.delete(msg.peerId)) {
          this.pushLog({
            kind: "sys",
            ts: formatTimestamp(),
            message:
              this.peers.size > 0
                ? `Peer disconnected (${this.peers.size} linked)`
                : "Peer disconnected",
          });
          this.updateStatusUi();
        }
        break;
      }
      case "data": {
        this.peers.set(msg.peerId, Date.now());
        if (this.peers.size !== prevCount) {
          this.updateStatusUi();
        }
        const bytes = toUint8Array(msg.bytes);
        if (!bytes || bytes.length === 0) return;
        this.injectRx(bytes, "peer");
        break;
      }
    }
  }

  private pruneStalePeers(): void {
    if (this.peers.size === 0) return;
    const now = Date.now();
    let removed = false;
    for (const [id, lastSeen] of this.peers) {
      if (now - lastSeen > PEER_TTL_MS) {
        this.peers.delete(id);
        removed = true;
      }
    }
    if (removed) {
      this.updateStatusUi();
    }
  }

  // ── WebSerial hardware serial bridge ───────────────────────────────────

  private readSerialConfig(): {
    baudRate: number;
    stopBits: SerialStopBits;
    parity: SerialParity;
  } {
    const parsedBaud = Number.parseInt(this.serialBaudEl.value, 10);
    const baudRate = Number.isFinite(parsedBaud) && parsedBaud > 0 ? parsedBaud : 9600;
    const stopBits: SerialStopBits = this.serialStopBitsEl.value === "1" ? 1 : 2;
    const rawParity = this.serialParityEl.value;
    const parity: SerialParity =
      rawParity === "even" || rawParity === "odd" ? rawParity : "none";
    return { baudRate, stopBits, parity };
  }

  private async connectSerial(): Promise<void> {
    const serialApi = (navigator as NavigatorWithSerial).serial;
    if (!serialApi || typeof serialApi.requestPort !== "function") {
      this.updateSerialUi();
      return;
    }

    const { baudRate, stopBits, parity } = this.readSerialConfig();
    this.serialBusy = true;
    this.updateSerialUi();

    let port: SerialPortLike;
    try {
      port = await serialApi.requestPort();
    } catch (err) {
      this.serialBusy = false;
      this.updateSerialUi();
      if (err instanceof DOMException && err.name === "NotFoundError") {
        return;
      }
      this.pushLog({
        kind: "sys",
        ts: formatTimestamp(),
        message: `WebSerial port selection failed: ${err instanceof Error ? err.message : String(err)}`,
      });
      return;
    }

    try {
      await port.open({
        baudRate,
        dataBits: 8,
        stopBits,
        parity,
      });

      if (this.signal.aborted) {
        await port.close().catch(() => {});
        return;
      }

      this.serialPort = port;
      this.serialClosing = false;
      this.serialConnected = true;
      this.serialFramingLabel = formatFraming(baudRate, parity, stopBits);
      this.serialPortTag = formatPortInfoTag(port.getInfo?.());
      this.serialWriteChain = Promise.resolve();

      if (port.writable) {
        this.serialWriter = port.writable.getWriter();
      }

      const onDisconnect = () => {
        if (this.serialPort === port && !this.serialClosing) {
          this.pushLog({
            kind: "sys",
            ts: formatTimestamp(),
            message: "Hardware serial device disconnected",
          });
          void this.disconnectSerial(true);
        }
      };
      this.serialDisconnectHandler = onDisconnect;
      port.addEventListener?.("disconnect", onDisconnect);

      this.pushLog({
        kind: "sys",
        ts: formatTimestamp(),
        message: `WebSerial connected · ${this.serialFramingLabel}${this.serialPortTag}`,
      });

      this.serialReadLoopPromise = this.runSerialReadLoop(port);
    } catch (err) {
      this.serialConnected = false;
      this.serialPort = null;
      this.serialWriter = null;
      await port.close().catch(() => {});
      this.pushLog({
        kind: "sys",
        ts: formatTimestamp(),
        message: `Failed to open serial port: ${err instanceof Error ? err.message : String(err)}`,
      });
    } finally {
      this.serialBusy = false;
      this.updateSerialUi();
    }
  }

  private async runSerialReadLoop(port: SerialPortLike): Promise<void> {
    try {
      while (this.serialPort === port && !this.serialClosing && port.readable) {
        const reader = port.readable.getReader();
        this.serialReader = reader;
        let streamDone = false;
        try {
          while (this.serialPort === port && !this.serialClosing) {
            const { value, done } = await reader.read();
            if (done) {
              streamDone = true;
              break;
            }
            if (value && value.length > 0) {
              this.injectRx(new Uint8Array(value), "serial");
            }
          }
        } finally {
          try {
            reader.releaseLock();
          } catch {
            // Lock may already be released on fatal stream error.
          }
          if (this.serialReader === reader) {
            this.serialReader = null;
          }
        }
        if (streamDone || !port.readable || this.serialClosing) break;
      }
    } catch (err) {
      if (!this.serialClosing && this.serialPort === port) {
        this.pushLog({
          kind: "sys",
          ts: formatTimestamp(),
          message: `WebSerial read error: ${err instanceof Error ? err.message : String(err)}`,
        });
        void this.disconnectSerial(true);
      }
    }
  }

  private enqueueSerialWrite(bytes: Uint8Array): void {
    const port = this.serialPort;
    const writer = this.serialWriter;
    if (!port || !writer || !this.serialConnected || this.serialClosing) return;

    this.serialWriteChain = this.serialWriteChain
      .then(async () => {
        if (this.serialPort !== port || this.serialWriter !== writer || this.serialClosing) {
          return;
        }
        await writer.write(bytes);
      })
      .catch((err) => {
        if (!this.serialClosing && this.serialPort === port) {
          this.pushLog({
            kind: "sys",
            ts: formatTimestamp(),
            message: `WebSerial write error: ${err instanceof Error ? err.message : String(err)}`,
          });
          void this.disconnectSerial(true);
        }
      });
  }

  private async disconnectSerial(silent = false): Promise<void> {
    const port = this.serialPort;
    if (!port && !this.serialConnected) {
      this.updateSerialUi();
      return;
    }
    if (this.serialClosing) return;

    this.serialClosing = true;
    this.serialBusy = true;
    this.serialConnected = false;
    this.updateSerialUi();

    if (port && this.serialDisconnectHandler) {
      port.removeEventListener?.("disconnect", this.serialDisconnectHandler);
      this.serialDisconnectHandler = null;
    }

    // Cancel active reader and wait for the read loop to release its stream lock.
    const reader = this.serialReader;
    if (reader) {
      await reader.cancel().catch(() => {});
    }
    if (this.serialReadLoopPromise) {
      await this.serialReadLoopPromise.catch(() => {});
      this.serialReadLoopPromise = null;
    }
    this.serialReader = null;

    // Wait for any in-flight write, then release writer lock before closing port.
    await this.serialWriteChain.catch(() => {});
    const writer = this.serialWriter;
    this.serialWriter = null;
    if (writer) {
      try {
        writer.releaseLock();
      } catch {
        // Ignore if stream is already errored or unlocked.
      }
    }

    this.serialPort = null;
    if (port) {
      await port.close().catch(() => {});
    }

    this.serialFramingLabel = "";
    this.serialPortTag = "";
    this.serialClosing = false;
    this.serialBusy = false;

    if (!silent) {
      this.pushLog({
        kind: "sys",
        ts: formatTimestamp(),
        message: "WebSerial disconnected",
      });
    }
    this.updateSerialUi();
  }

  // ── Manual RX injection & UI state ─────────────────────────────────────

  private handleManualSend(): void {
    const mode = this.sendModeEl.value as SendMode;
    const raw = this.sendInputEl.value;
    let bytes: Uint8Array;

    if (mode === "hex") {
      const parsed = parseHexBytes(raw);
      if (!parsed.ok) {
        this.sendErrorEl.textContent = parsed.error;
        return;
      }
      bytes = parsed.bytes;
    } else {
      const eol = this.sendEolEl.value as LineEnding;
      bytes = encodeAscii(raw, eol);
      if (bytes.length === 0) {
        this.sendErrorEl.textContent = "Enter text or choose a line ending to send.";
        return;
      }
    }

    this.sendErrorEl.textContent = "";
    this.injectRx(bytes, "manual");
    this.sendInputEl.value = "";
  }

  private updateSendModeUi(): void {
    const isHex = this.sendModeEl.value === "hex";
    this.sendEolEl.disabled = isHex;
    this.sendInputEl.placeholder = isHex
      ? "Hex bytes, e.g. 5A A5 0D 0A or 0x16 0x06"
      : "Type ASCII text to inject into SCIF0 RX...";
  }

  private updateModeUi(): void {
    const isTabs = this.mode === "tabs";
    for (const btn of this.modeTabButtons) {
      const active = btn.dataset.slinkMode === this.mode;
      btn.classList.toggle("active", active);
      btn.setAttribute("aria-selected", String(active));
    }
    this.tabsPanelEl.classList.toggle("hidden", !isTabs);
    this.serialPanelEl.classList.toggle("hidden", isTabs);
    this.footerHintEl.textContent = isTabs
      ? "Open another tab on the same channel to link two calculators over the virtual 3-pin cable."
      : "Connect a USB-to-Serial (3-pin) adapter at 9600 8N2 to bridge SCIF0 to physical hardware.";
  }

  private updateStatusUi(): void {
    const tabLinked = this.channel !== null && this.peers.size > 0;
    this.tabsBadgeDotEl.classList.toggle("hidden", !tabLinked);

    if (this.channel === null) {
      this.statusDotEl.className = "slink-dot";
      this.statusTextEl.textContent = "Cable disconnected";
      this.toggleCableBtn.textContent = "Connect Cable";
      this.toggleCableBtn.className = "slink-btn slink-btn-primary";
      return;
    }

    const count = this.peers.size;
    if (count === 0) {
      this.statusDotEl.className = "slink-dot waiting";
      this.statusTextEl.textContent = "No peer — open another tab on the same channel";
    } else if (count === 1) {
      this.statusDotEl.className = "slink-dot linked";
      this.statusTextEl.textContent = "1 peer linked";
    } else {
      this.statusDotEl.className = "slink-dot linked";
      this.statusTextEl.textContent = `${count} peers linked`;
    }

    this.toggleCableBtn.textContent = "Disconnect Cable";
    this.toggleCableBtn.className = "slink-btn slink-btn-connected";
  }

  private updateSerialUi(): void {
    const supported = isWebSerialSupported();
    this.serialBadgeDotEl.classList.toggle("hidden", !this.serialConnected);

    const lockConfig = !supported || this.serialConnected || this.serialBusy;
    this.serialBaudEl.disabled = lockConfig;
    this.serialStopBitsEl.disabled = lockConfig;
    this.serialParityEl.disabled = lockConfig;
    this.serialToggleBtn.disabled = !supported || this.serialBusy;

    if (this.serialConnected) {
      this.serialStatusDotEl.className = "slink-dot linked";
      this.serialStatusTextEl.textContent = `Port open${this.serialPortTag}`;
      this.serialBadgeEl.textContent = this.serialFramingLabel;
      this.serialBadgeEl.classList.remove("hidden");
      this.serialToggleBtn.textContent = "Disconnect";
      this.serialToggleBtn.className = "slink-btn slink-btn-connected";
      return;
    }

    if (this.serialBusy) {
      this.serialStatusDotEl.className = "slink-dot waiting";
      this.serialStatusTextEl.textContent = this.serialClosing ? "Disconnecting…" : "Connecting…";
      this.serialBadgeEl.classList.add("hidden");
      this.serialToggleBtn.textContent = this.serialClosing ? "Disconnecting…" : "Connecting…";
      this.serialToggleBtn.className = "slink-btn";
      return;
    }

    this.serialStatusDotEl.className = "slink-dot";
    this.serialStatusTextEl.textContent = supported
      ? "Serial port disconnected"
      : "WebSerial unavailable";
    this.serialBadgeEl.classList.add("hidden");
    this.serialToggleBtn.textContent = "Connect Serial Port…";
    this.serialToggleBtn.className = "slink-btn slink-btn-primary";
  }

  private updateCountersUi(): void {
    this.txPillEl.textContent = `TX ${formatByteCount(this.txBytes)}`;
    this.rxPillEl.textContent = `RX ${formatByteCount(this.rxBytes)}`;
  }

  private pushLog(entry: LogEntry): void {
    this.entries.push(entry);
    if (this.entries.length > MAX_LOG_ENTRIES) {
      this.entries.splice(0, this.entries.length - MAX_LOG_ENTRIES);
      this.needsFullRender = true;
    }
    if (this.dialog.open) {
      this.updateCountersUi();
      this.syncLogDom();
    }
  }

  private syncLogDom(): void {
    if (this.entries.length === 0) {
      this.logEl.innerHTML = `<div class="slink-empty">No SCIF0 serial traffic yet.</div>`;
      this.renderedCount = 0;
      this.needsFullRender = false;
      return;
    }

    if (this.needsFullRender || this.renderedCount === 0) {
      const frag = document.createDocumentFragment();
      for (const entry of this.entries) {
        frag.appendChild(buildEntryElement(entry));
      }
      this.logEl.replaceChildren(frag);
      this.renderedCount = this.entries.length;
      this.needsFullRender = false;
    } else if (this.renderedCount < this.entries.length) {
      const frag = document.createDocumentFragment();
      for (let i = this.renderedCount; i < this.entries.length; i++) {
        frag.appendChild(buildEntryElement(this.entries[i]!));
      }
      this.logEl.appendChild(frag);
      this.renderedCount = this.entries.length;
    }

    if (this.autoScrollEl.checked) {
      this.logEl.scrollTop = this.logEl.scrollHeight;
    }
  }
}
