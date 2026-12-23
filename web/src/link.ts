/**
 * Virtual 3-Pin Serial Link (SCIF0) across browser tabs via BroadcastChannel,
 * plus live Hex/ASCII serial console and manual RX injection.
 */

import type { Emulator } from "./wasm/calculator_wasm";
import "./link.css";

type ScifEmulator = Emulator & {
  scif_drain_tx?: () => Uint8Array;
  scif_inject_rx?: (bytes: Uint8Array) => void;
};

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

function formatByteCount(n: number): string {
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

function parseHexBytes(raw: string): { ok: true; bytes: Uint8Array } | { ok: false; error: string } {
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

function encodeAscii(text: string, eol: LineEnding): Uint8Array {
  const suffix = eol === "cr" ? "\r" : eol === "lf" ? "\n" : eol === "crlf" ? "\r\n" : "";
  return new TextEncoder().encode(text + suffix);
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

  for (let offset = 0; offset < entry.bytes.length; offset += BYTES_PER_ROW) {
    const slice = entry.bytes.subarray(offset, offset + BYTES_PER_ROW);
    const hexParts: string[] = [];
    let ascii = "";
    for (let i = 0; i < slice.length; i++) {
      const b = slice[i]!;
      hexParts.push(b.toString(16).toUpperCase().padStart(2, "0"));
      ascii += b >= 0x20 && b <= 0x7e ? String.fromCharCode(b) : ".";
    }

    const line = document.createElement("div");
    line.className = "slink-dump-row";

    const hexEl = document.createElement("span");
    hexEl.className = "slink-hex";
    hexEl.textContent = hexParts.join(" ").padEnd(BYTES_PER_ROW * 3 - 1, " ");

    const asciiEl = document.createElement("span");
    asciiEl.className = "slink-ascii";
    asciiEl.textContent = ascii;

    line.append(hexEl, asciiEl);
    dump.append(line);
  }

  row.append(head, dump);
  return row;
}

export class SerialLinkModal {
  private readonly dialog: HTMLDialogElement;
  private readonly emu: ScifEmulator;
  private readonly peerId = makePeerId();

  private channel: BroadcastChannel | null = null;
  private channelName = DEFAULT_CHANNEL;
  private peers = new Map<string, number>();
  private heartbeatTimer: number | null = null;

  private entries: LogEntry[] = [];
  private renderedCount = 0;
  private needsFullRender = true;
  private txBytes = 0;
  private rxBytes = 0;

  // DOM elements
  private txPillEl!: HTMLElement;
  private rxPillEl!: HTMLElement;
  private statusDotEl!: HTMLElement;
  private statusTextEl!: HTMLElement;
  private channelInputEl!: HTMLInputElement;
  private toggleCableBtn!: HTMLButtonElement;
  private unsupportedBannerEl!: HTMLElement;
  private autoScrollEl!: HTMLInputElement;
  private logEl!: HTMLElement;
  private sendModeEl!: HTMLSelectElement;
  private sendEolEl!: HTMLSelectElement;
  private sendInputEl!: HTMLInputElement;
  private sendErrorEl!: HTMLElement;

  constructor(dialog: HTMLDialogElement, emu: Emulator, signal: AbortSignal) {
    this.dialog = dialog;
    this.emu = emu as ScifEmulator;

    this.dialog.classList.add("modal", "slink-dialog");
    this.buildDom();
    this.bindEvents(signal);
    this.updateStatusUi();
    this.updateCountersUi();
    this.updateSendModeUi();
  }

  open(): void {
    this.pruneStalePeers();
    this.updateStatusUi();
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

  /** Returns true when the virtual 3-pin cable is active and at least one peer tab is linked. */
  isLinked(): boolean {
    return this.channel !== null && this.peers.size > 0;
  }

  /** Drains SCIF0 TX bytes from the emulator, logs them, and relays them to linked peers. */
  tick(): void {
    const drained = this.emu.scif_drain_tx?.();
    if (!drained || drained.length === 0) return;

    // Copy out of WASM linear memory view before logging or posting.
    const bytes = new Uint8Array(drained);
    this.txBytes += bytes.length;

    const relayed = this.channel !== null;
    if (this.channel !== null) {
      try {
        const msg: LinkMessage = { type: "data", peerId: this.peerId, bytes };
        this.channel.postMessage(msg);
      } catch {
        // Ignore transient channel post errors if tab is closing.
      }
    }

    this.pushLog({
      kind: "data",
      ts: formatTimestamp(),
      dir: "tx",
      source: relayed ? (this.peers.size > 0 ? "peer" : "channel") : "local",
      bytes,
    });
  }

  private buildDom(): void {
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

        <div class="slink-cable-card">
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
        <span class="slink-footer-hint">
          Open another tab on the same channel to link two calculators over the virtual 3-pin cable.
        </span>
        <div class="modal-footer-actions">
          <button class="slink-btn" type="button" data-slink="done">Done</button>
        </div>
      </div>
    `;

    this.txPillEl = this.dialog.querySelector('[data-slink="tx-pill"]')!;
    this.rxPillEl = this.dialog.querySelector('[data-slink="rx-pill"]')!;
    this.statusDotEl = this.dialog.querySelector('[data-slink="status-dot"]')!;
    this.statusTextEl = this.dialog.querySelector('[data-slink="status-text"]')!;
    this.channelInputEl = this.dialog.querySelector('[data-slink="channel-input"]')!;
    this.toggleCableBtn = this.dialog.querySelector('[data-slink="toggle-cable"]')!;
    this.unsupportedBannerEl = this.dialog.querySelector('[data-slink="unsupported-banner"]')!;
    this.autoScrollEl = this.dialog.querySelector('[data-slink="autoscroll"]')!;
    this.logEl = this.dialog.querySelector('[data-slink="log"]')!;
    this.sendModeEl = this.dialog.querySelector('[data-slink="send-mode"]')!;
    this.sendEolEl = this.dialog.querySelector('[data-slink="send-eol"]')!;
    this.sendInputEl = this.dialog.querySelector('[data-slink="send-input"]')!;
    this.sendErrorEl = this.dialog.querySelector('[data-slink="send-error"]')!;

    if (typeof this.emu.scif_drain_tx !== "function" || typeof this.emu.scif_inject_rx !== "function") {
      this.unsupportedBannerEl.textContent =
        "SCIF0 serial bridge is not available in the current WASM build yet. Rebuild WASM to enable TX/RX.";
      this.unsupportedBannerEl.classList.remove("hidden");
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

    const teardown = () => this.disconnectCable(true);
    window.addEventListener("pagehide", teardown, { signal });
    window.addEventListener("beforeunload", teardown, { signal });
    signal.addEventListener("abort", teardown, { once: true });
  }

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

        this.emu.scif_inject_rx?.(bytes);
        this.rxBytes += bytes.length;
        this.pushLog({
          kind: "data",
          ts: formatTimestamp(),
          dir: "rx",
          source: "peer",
          bytes,
        });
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
    this.emu.scif_inject_rx?.(bytes);
    this.rxBytes += bytes.length;
    this.pushLog({
      kind: "data",
      ts: formatTimestamp(),
      dir: "rx",
      source: "manual",
      bytes,
    });
    this.sendInputEl.value = "";
  }

  private updateSendModeUi(): void {
    const isHex = this.sendModeEl.value === "hex";
    this.sendEolEl.disabled = isHex;
    this.sendInputEl.placeholder = isHex
      ? "Hex bytes, e.g. 5A A5 0D 0A or 0x16 0x06"
      : "Type ASCII text to inject into SCIF0 RX...";
  }

  private updateStatusUi(): void {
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
