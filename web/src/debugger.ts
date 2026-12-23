import type { EmuClient } from "./emu-client";
import { SymbolTable, parseSymbols } from "./symbols";
import "./debugger-ext.css";

type DbgTab = "cpu" | "mem" | "breaks" | "prof" | "hw" | "mmio";

interface ProfilerHotspot {
  pc: number;
  hits: number;
  cycles: number;
}

interface ProfilerSnapshot {
  enabled: boolean;
  total_instructions: number;
  total_cycles: number;
  sleep_cycles: number;
  icache_hits: number;
  icache_misses: number;
  ocache_hits: number;
  ocache_misses: number;
  hotspots: ProfilerHotspot[];
}

interface CpuSnapshot {
  pc: number;
  sr: number;
  pr: number;
  gbr: number;
  vbr: number;
  sgr: number;
  dbr: number;
  ssr: number;
  spc: number;
  mach: number;
  macl: number;
  mod: number;
  rs: number;
  re: number;
  sleeping: boolean;
  halted: boolean;
  in_delay_slot: boolean;
  delayed_target: number | null;
  cycles: number;
  cpu_hz: number;
  pphi_hz: number;
  expevt: number;
  intevt: number;
  tea: number;
  ccr: number;
  mmucr: number;
  last_illegal: string | null;
  stop_reason: string;
  syscall_name?: string | null;
  r: number[];
  r_bank: number[];
  dsp: {
    a0g: number;
    a0: number;
    a1g: number;
    a1: number;
    x0: number;
    x1: number;
    y0: number;
    y1: number;
    m0: number;
    m1: number;
    dsr: number;
  };
}

interface DisasmRow {
  addr: number;
  op1: number;
  op2: number | null;
  len: number;
  mapped: boolean;
  has_delay_slot: boolean;
  is_bp: boolean;
  text: string;
  comment: string;
}

interface MemorySnapshot {
  addr: number;
  paddr: number | null;
  cacheable: boolean;
  bytes: Array<number | null>;
}

interface BreaksSnapshot {
  breakpoints: number[];
  watchpoints: Array<{ addr: number; len: number; on_read: boolean; on_write: boolean }>;
  break_on_illegal: boolean;
  break_on_exception: boolean;
  break_on_interrupt: boolean;
  break_on_syscall: boolean;
  trace_enabled: boolean;
}

interface TraceRow {
  pc: number;
  op: number;
  next_pc: number;
  r0: number;
  kind: string;
  code: number;
  syscall_name?: string | null;
  text: string;
}

interface MmioRow {
  is_write: boolean;
  size: number;
  addr: number;
  value: number;
  pc: number;
  count: number;
}

interface HardwareSnapshot {
  cpg: { cpu_hz: number; pphi_hz: number; frqcr: number; mstpcr0: number; mstpcr2: number };
  intc: {
    imask: number;
    bl: boolean;
    intevt: number;
    expevt: number;
    intreq00: number;
    intmsk00: number;
    pending: Array<{ intevt: number; name: string; prio: number; masked: boolean }>;
  };
  tmu: {
    tstr: number;
    channels: Array<{
      id: number;
      running: boolean;
      tcnt: number;
      tcor: number;
      tcr: number;
      irq_en: boolean;
      unf: boolean;
    }>;
  };
  etmu: Array<{ id: number; running: boolean; tcnt: number; tcor: number; tcr: number }>;
  cmt: {
    cmstr: number;
    gated: boolean;
    channels: Array<{
      id: number;
      running: boolean;
      cmcnt: number;
      cmcor: number;
      cmcsr: number;
    }>;
  };
  lcd: {
    on: boolean;
    backlight: boolean;
    contrast: number;
    row: number;
    col: number;
    start_line: number;
    counter_mode: number;
    reg_sel: number;
  };
  keysc: {
    data: number[];
    kiuintreg: number;
    irq_pending: boolean;
  };
  mmu: {
    enabled: boolean;
    asid: number;
    single_vm: boolean;
    sqmd: boolean;
    urc: number;
    urb: number;
    ccr: number;
    utlb: Array<{
      idx: number;
      vpn: number;
      ppn: number;
      size_kb: number;
      asid: number;
      shared: boolean;
      dirty: boolean;
      pr: number;
      c: boolean;
      wt: boolean;
    }>;
  };
}

export interface DebuggerHooks {
  isPaused: () => boolean;
  setPaused: (paused: boolean) => void;
  refreshLcd: (force: boolean) => void;
  syncBacklight: (force: boolean) => void;
}

function hex(v: number, width = 8): string {
  return (v >>> 0).toString(16).toUpperCase().padStart(width, "0");
}

function parseHexAddr(raw: string): number | null {
  const cleaned = raw.trim().replace(/^0x/i, "").replace(/_/g, "");
  if (!/^[0-9a-fA-F]+$/.test(cleaned)) return null;
  const val = Number.parseInt(cleaned, 16);
  return Number.isNaN(val) ? null : val >>> 0;
}

function escapeHtml(s: string): string {
  return s
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

function formatCompactCount(n: number): string {
  if (n >= 1_000_000_000) return `${(n / 1_000_000_000).toFixed(2)}G`;
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(2)}M`;
  if (n >= 10_000) return `${(n / 1_000).toFixed(1)}k`;
  return Math.floor(n).toLocaleString();
}

const STEP_MAX_CYCLES = 2_000_000;

export class DebuggerPanel {
  private readonly emu: EmuClient;
  private readonly root: HTMLElement;
  private readonly hooks: DebuggerHooks;
  private readonly signal: AbortSignal;
  private visible = false;
  private activeTab: DbgTab = "cpu";
  private stopBanner = "";

  // Async refresh coalescing & execution guard
  private refreshGen = 0;
  private refreshInFlight = false;
  private stepping = false;
  private rewindCount = -1;
  private lastDebugRunActive: boolean | null = null;

  // Loaded ELF / .map symbol table
  private symbols = new SymbolTable();
  private symFileName = "";
  private symError = "";

  // CPU & Disassembly view state
  private prevCpu: CpuSnapshot | null = null;
  private changedRegs = new Set<string>();
  private disasmFollowPc = true;
  private disasmAddr = 0xa000_0000;

  // Memory view state
  private memAddr = 0x8800_0000;
  private memLen = 128;

  // MMIO filter state
  private mmioFilter: "all" | "writes" | "reads" = "all";

  // DOM references
  private btnPause!: HTMLButtonElement;
  private btnStepBack!: HTMLButtonElement;
  private rewindCountEl!: HTMLElement;
  private statusPill!: HTMLElement;
  private statusMeta!: HTMLElement;
  private stopBannerEl!: HTMLElement;
  private stopBannerText!: HTMLElement;
  private symFileInput!: HTMLInputElement;
  private symClearBtn!: HTMLButtonElement;
  private symStatusEl!: HTMLElement;
  private symDatalistEl!: HTMLDataListElement;
  private tabButtons = new Map<DbgTab, HTMLButtonElement>();
  private tabPanes = new Map<DbgTab, HTMLElement>();
  private badgeBreaks!: HTMLElement;
  private badgeProf!: HTMLElement;
  private badgeMmio!: HTMLElement;

  // CPU tab elements
  private srFlagsEl!: HTMLElement;
  private btBarEl!: HTMLElement;
  private coreRegsEl!: HTMLElement;
  private gprRegsEl!: HTMLElement;
  private ctrlRegsEl!: HTMLElement;
  private bankRegsEl!: HTMLElement;
  private dspRegsEl!: HTMLElement;
  private illegalBannerEl!: HTMLElement;
  private disasmFollowEl!: HTMLInputElement;
  private disasmAddrInput!: HTMLInputElement;
  private disasmBodyEl!: HTMLElement;

  // Memory tab elements
  private memAddrInput!: HTMLInputElement;
  private memLenSelect!: HTMLSelectElement;
  private memMetaEl!: HTMLElement;
  private memBodyEl!: HTMLElement;

  // Breaks & trace tab elements
  private chkBreakIllegal!: HTMLInputElement;
  private chkBreakExc!: HTMLInputElement;
  private chkBreakIrq!: HTMLInputElement;
  private chkBreakSyscall!: HTMLInputElement;
  private bpAddrInput!: HTMLInputElement;
  private bpListEl!: HTMLElement;
  private wpAddrInput!: HTMLInputElement;
  private wpLenSelect!: HTMLSelectElement;
  private wpReadChk!: HTMLInputElement;
  private wpWriteChk!: HTMLInputElement;
  private wpListEl!: HTMLElement;
  private chkTraceEnabled!: HTMLInputElement;
  private traceBodyEl!: HTMLElement;

  // Profiler tab elements
  private profToggleBtn!: HTMLButtonElement;
  private profResetBtn!: HTMLButtonElement;
  private profStatusPill!: HTMLElement;
  private profMetricsEl!: HTMLElement;
  private profHotspotsEl!: HTMLElement;
  private profHeadEl!: HTMLElement;
  private profRowsEl!: HTMLElement;
  private profRowEls: Array<{
    row: HTMLButtonElement;
    pc: HTMLSpanElement;
    sym: HTMLSpanElement;
    hits: HTMLSpanElement;
    cycles: HTMLSpanElement;
    pctTxt: HTMLSpanElement;
    barFill: HTMLSpanElement;
  }> = [];

  // Hardware & MMIO elements
  private hwBodyEl!: HTMLElement;
  private mmioBodyEl!: HTMLElement;

  constructor(root: HTMLElement, emu: EmuClient, hooks: DebuggerHooks, signal: AbortSignal) {
    this.root = root;
    this.emu = emu;
    this.hooks = hooks;
    this.signal = signal;
    this.buildDom();
    this.bindEvents(signal);
    this.updateRewindCount(this.emu.getRewindCount());
    const unsubFrame = this.emu.onFrame((frame) => {
      this.updateRewindCount(frame.rewindCount);
    });
    signal.addEventListener("abort", unsubFrame, { once: true });
  }

  public isVisible(): boolean {
    return this.visible;
  }

  public setVisible(visible: boolean): void {
    this.visible = visible;
    this.root.classList.toggle("hidden", !visible);
    if (visible) {
      this.updateRewindCount(this.emu.getRewindCount());
      this.scheduleRefresh(true, false);
    } else {
      this.refreshGen++;
      this.refreshInFlight = false;
    }
  }

  public notifyStop(reason: string): void {
    if (!reason) return;
    this.stopBanner = reason;
    this.hooks.setPaused(true);
    this.hooks.syncBacklight(false);
    this.hooks.refreshLcd(true);
    this.updateRewindCount(this.emu.getRewindCount());
    this.refresh(true);
  }

  public clearStopBanner(): void {
    this.stopBanner = "";
  }

  public onMachineReset(): void {
    this.prevCpu = null;
    this.changedRegs.clear();
    this.stopBanner = "";
    this.disasmFollowPc = true;
    this.lastDebugRunActive = null;
    this.updateRewindCount(this.emu.getRewindCount());
    this.scheduleRefresh(true, false);
  }

  public updateRewindCount(count: number): void {
    const normalized = Math.max(0, Math.floor(count));
    if (normalized === this.rewindCount && this.btnStepBack.disabled === (normalized === 0)) {
      return;
    }
    this.rewindCount = normalized;
    this.btnStepBack.disabled = normalized === 0;
    this.btnStepBack.title =
      normalized === 0
        ? "Step back to previous checkpoint (0 available)"
        : `Step back to previous checkpoint (${normalized} available)`;
    this.rewindCountEl.textContent = String(normalized);
    this.rewindCountEl.classList.toggle("hidden", normalized === 0);
  }

  private buildDom() {
    this.root.innerHTML = `
      <div class="dbg-exec-bar">
        <div class="dbg-controls">
          <button id="dbg-pause" class="btn primary" type="button" title="Pause / Resume (F5)">Pause</button>
          <button id="dbg-step-back" class="btn dbg-step-back" type="button" title="Step back to previous checkpoint (0 available)" disabled>⏮ Back <span id="dbg-rewind-count" class="dbg-rewind-count hidden">0</span></button>
          <button id="dbg-step" class="btn" type="button" title="Step 1 instruction (F11)">Step</button>
          <button id="dbg-over" class="btn" type="button" title="Step over call (F10)">Over</button>
          <button id="dbg-out" class="btn" type="button" title="Step out to PR (Shift+F11)">Out</button>
          <button id="dbg-frame" class="btn" type="button" title="Run until next LCD update">Frame</button>
          <button id="dbg-step100" class="btn" type="button" title="Run 100 CPU cycles">+100c</button>
        </div>
        <div class="dbg-status-row">
          <span id="dbg-status-pill" class="dbg-pill running">RUNNING</span>
          <span id="dbg-status-meta" class="dbg-meta mono-inline"></span>
        </div>
        <div class="dbg-sym-bar">
          <div class="dbg-sym-controls">
            <button id="dbg-sym-load" class="btn sm" type="button" title="Load symbols from 32-bit SH ELF or GNU .map / nm file">Symbols (.elf/.map)</button>
            <input id="dbg-sym-input" type="file" accept=".elf,.map,.sym,.nm,.txt" class="hidden" />
            <button id="dbg-sym-clear" class="btn sm hidden" type="button" title="Clear loaded symbols">Clear</button>
          </div>
          <span id="dbg-sym-status" class="dbg-sym-status">No symbols</span>
          <datalist id="dbg-sym-datalist"></datalist>
        </div>
        <div id="dbg-stop-banner" class="dbg-stop-banner hidden">
          <span id="dbg-stop-text"></span>
          <button id="dbg-stop-dismiss" class="icon-btn" type="button" aria-label="Dismiss">×</button>
        </div>
      </div>

      <div class="dbg-tabs" role="tablist">
        <button class="dbg-tab active" data-tab="cpu" role="tab" aria-selected="true" type="button">CPU</button>
        <button class="dbg-tab" data-tab="mem" role="tab" aria-selected="false" type="button">Memory</button>
        <button class="dbg-tab" data-tab="breaks" role="tab" aria-selected="false" type="button">
          Breaks <span id="dbg-badge-breaks" class="dbg-tab-badge hidden">0</span>
        </button>
        <button class="dbg-tab" data-tab="prof" role="tab" aria-selected="false" type="button">
          Profiler <span id="dbg-badge-prof" class="dbg-tab-badge live hidden">ON</span>
        </button>
        <button class="dbg-tab" data-tab="hw" role="tab" aria-selected="false" type="button">Hardware</button>
        <button class="dbg-tab" data-tab="mmio" role="tab" aria-selected="false" type="button">
          MMIO <span id="dbg-badge-mmio" class="dbg-tab-badge hidden">0</span>
        </button>
      </div>

      <div class="dbg-body">
        <!-- CPU & Disassembly -->
        <div class="dbg-pane" data-pane="cpu">
          <div id="dbg-illegal-banner" class="dbg-warn-banner hidden"></div>
          <div id="dbg-sr-flags" class="dbg-flags"></div>
          <div id="dbg-bt-bar" class="dbg-bt-bar mono-inline hidden"></div>

          <div class="dbg-section">
            <div class="dbg-row">
              <h3>Registers</h3>
              <span class="dbg-hint">click name → mem · click val → edit</span>
            </div>
            <div id="dbg-core-regs" class="dbg-reg-grid core"></div>
            <div id="dbg-gpr-regs" class="dbg-reg-grid gpr"></div>
          </div>

          <details class="dbg-details">
            <summary>Control &amp; Exceptions (SSR, SPC, EXPEVT, INTEVT, MMU)</summary>
            <div id="dbg-ctrl-regs" class="dbg-reg-grid core"></div>
          </details>

          <details class="dbg-details">
            <summary>Banked Registers (R0_BANK–R7_BANK)</summary>
            <div id="dbg-bank-regs" class="dbg-reg-grid gpr"></div>
          </details>

          <details class="dbg-details">
            <summary>SH4AL-DSP Unit (A0/A1, X/Y/M, DSR, Repeat)</summary>
            <div id="dbg-dsp-regs" class="dbg-dsp-box"></div>
          </details>

          <div class="dbg-section">
            <div class="dbg-row">
              <h3>Disassembly</h3>
              <div class="dbg-inline-controls">
                <label class="dbg-chk"><input id="dbg-disasm-follow" type="checkbox" checked /> Follow PC</label>
                <input id="dbg-disasm-addr" class="dbg-input addr-sym" type="text" placeholder="Hex or symbol" list="dbg-sym-datalist" spellcheck="false" />
              </div>
            </div>
            <div id="dbg-disasm-body" class="dbg-disasm"></div>
          </div>
        </div>

        <!-- Memory -->
        <div class="dbg-pane hidden" data-pane="mem">
          <div class="dbg-section">
            <div class="dbg-row wrap">
              <div class="dbg-inline-controls">
                <input id="dbg-mem-addr" class="dbg-input addr-sym" type="text" value="88000000" list="dbg-sym-datalist" spellcheck="false" />
                <select id="dbg-mem-len" class="dbg-select">
                  <option value="64">64 B</option>
                  <option value="128" selected>128 B</option>
                  <option value="256">256 B</option>
                </select>
              </div>
              <div class="dbg-inline-controls">
                <button class="btn sm" data-mem-delta="-256" type="button">-256</button>
                <button class="btn sm" data-mem-delta="-64" type="button">-64</button>
                <button class="btn sm" data-mem-delta="64" type="button">+64</button>
                <button class="btn sm" data-mem-delta="256" type="button">+256</button>
              </div>
            </div>
            <div class="dbg-chips" id="dbg-mem-jumps">
              <button class="dbg-chip" data-jump="pc" type="button">PC</button>
              <button class="dbg-chip" data-jump="sp" type="button">SP</button>
              <button class="dbg-chip" data-jump="pr" type="button">PR</button>
              <button class="dbg-chip" data-jump="gbr" type="button">GBR</button>
              <button class="dbg-chip" data-jump="88000000" type="button">RAM</button>
              <button class="dbg-chip" data-jump="80000000" type="button">Flash</button>
              <button class="dbg-chip" data-jump="E5007000" type="button">XRAM</button>
              <button class="dbg-chip" data-jump="E5017000" type="button">YRAM</button>
            </div>
            <div id="dbg-mem-meta" class="dbg-mem-meta mono-inline"></div>
            <div id="dbg-mem-body" class="dbg-mem"></div>
            <div class="dbg-hint">Click any mapped RAM byte to edit (RAM / XRAM / YRAM / ILRAM / RSRAM).</div>
          </div>
        </div>

        <!-- Breaks & Trace -->
        <div class="dbg-pane hidden" data-pane="breaks">
          <div class="dbg-section">
            <h3>Break on Event</h3>
            <div class="dbg-chk-grid">
              <label class="dbg-chk"><input id="dbg-brk-illegal" type="checkbox" /> Illegal opcode</label>
              <label class="dbg-chk"><input id="dbg-brk-exc" type="checkbox" /> Exceptions</label>
              <label class="dbg-chk"><input id="dbg-brk-irq" type="checkbox" /> Interrupts</label>
              <label class="dbg-chk"><input id="dbg-brk-syscall" type="checkbox" /> Syscalls (0x80010070 / TRAPA)</label>
            </div>
          </div>

          <div class="dbg-section">
            <div class="dbg-row">
              <h3>Execution Breakpoints</h3>
              <button id="dbg-bp-clear" class="btn sm" type="button">Clear</button>
            </div>
            <form id="dbg-bp-form" class="dbg-inline-form">
              <input id="dbg-bp-addr" class="dbg-input addr-sym" type="text" placeholder="Hex or symbol" list="dbg-sym-datalist" spellcheck="false" />
              <button class="btn sm primary" type="submit">Add BP</button>
            </form>
            <div id="dbg-bp-list" class="dbg-list"></div>
          </div>

          <div class="dbg-section">
            <div class="dbg-row">
              <h3>Memory Watchpoints</h3>
              <button id="dbg-wp-clear" class="btn sm" type="button">Clear</button>
            </div>
            <form id="dbg-wp-form" class="dbg-inline-form">
              <input id="dbg-wp-addr" class="dbg-input addr-sym" type="text" placeholder="Hex or symbol" list="dbg-sym-datalist" spellcheck="false" />
              <select id="dbg-wp-len" class="dbg-select">
                <option value="1">1B</option>
                <option value="2">2B</option>
                <option value="4" selected>4B</option>
              </select>
              <label class="dbg-chk"><input id="dbg-wp-r" type="checkbox" /> R</label>
              <label class="dbg-chk"><input id="dbg-wp-w" type="checkbox" checked /> W</label>
              <button class="btn sm primary" type="submit">Add WP</button>
            </form>
            <div id="dbg-wp-list" class="dbg-list"></div>
          </div>

          <div class="dbg-section">
            <div class="dbg-row">
              <h3>Execution Trace (last 128)</h3>
              <div class="dbg-inline-controls">
                <label class="dbg-chk"><input id="dbg-trace-on" type="checkbox" /> Record</label>
                <button id="dbg-trace-clear" class="btn sm" type="button">Clear</button>
              </div>
            </div>
            <div id="dbg-trace-body" class="dbg-trace"></div>
          </div>
        </div>

        <!-- Cycle & Cache Profiler -->
        <div class="dbg-pane hidden" data-pane="prof">
          <div class="dbg-prof-toolbar">
            <div class="dbg-inline-controls">
              <button id="dbg-prof-toggle" class="btn sm primary" type="button">Start</button>
              <button id="dbg-prof-reset" class="btn sm" type="button">Reset</button>
            </div>
            <span id="dbg-prof-status" class="dbg-pill paused">IDLE</span>
          </div>
          <div id="dbg-prof-metrics" class="dbg-prof-metrics"></div>
          <div class="dbg-section">
            <div class="dbg-row">
              <h3>Top Hotspots (by cycles)</h3>
              <span class="dbg-hint">click row → jump disasm</span>
            </div>
            <div id="dbg-prof-hotspots" class="dbg-prof-table">
              <div id="dbg-prof-head" class="dbg-prof-head hidden">
                <span>Address</span>
                <span>Symbol</span>
                <span class="dbg-prof-num">Hits</span>
                <span class="dbg-prof-num">Cycles</span>
                <span class="dbg-prof-num">Share</span>
              </div>
              <div id="dbg-prof-rows" class="dbg-prof-rows"></div>
            </div>
          </div>
        </div>

        <!-- Hardware -->
        <div class="dbg-pane hidden" data-pane="hw">
          <div id="dbg-hw-body" class="dbg-hw"></div>
        </div>

        <!-- MMIO Log -->
        <div class="dbg-pane hidden" data-pane="mmio">
          <div class="dbg-row">
            <div class="dbg-chips" id="dbg-mmio-filters">
              <button class="dbg-chip active" data-mmio-filter="all" type="button">All</button>
              <button class="dbg-chip" data-mmio-filter="writes" type="button">Writes</button>
              <button class="dbg-chip" data-mmio-filter="reads" type="button">Reads</button>
            </div>
            <button id="dbg-mmio-clear" class="btn sm" type="button">Clear</button>
          </div>
          <div id="dbg-mmio-body" class="dbg-mmio-list"></div>
        </div>
      </div>
    `;

    const q = <T extends HTMLElement>(sel: string) => this.root.querySelector<T>(sel)!;
    this.btnPause = q("#dbg-pause");
    this.btnStepBack = q("#dbg-step-back");
    this.rewindCountEl = q("#dbg-rewind-count");
    this.statusPill = q("#dbg-status-pill");
    this.statusMeta = q("#dbg-status-meta");
    this.stopBannerEl = q("#dbg-stop-banner");
    this.stopBannerText = q("#dbg-stop-text");
    this.symFileInput = q("#dbg-sym-input");
    this.symClearBtn = q("#dbg-sym-clear");
    this.symStatusEl = q("#dbg-sym-status");
    this.symDatalistEl = q("#dbg-sym-datalist");
    this.badgeBreaks = q("#dbg-badge-breaks");
    this.badgeProf = q("#dbg-badge-prof");
    this.badgeMmio = q("#dbg-badge-mmio");

    for (const tab of ["cpu", "mem", "breaks", "prof", "hw", "mmio"] as const) {
      this.tabButtons.set(tab, q(`[data-tab="${tab}"]`));
      this.tabPanes.set(tab, q(`[data-pane="${tab}"]`));
    }

    this.srFlagsEl = q("#dbg-sr-flags");
    this.btBarEl = q("#dbg-bt-bar");
    this.coreRegsEl = q("#dbg-core-regs");
    this.gprRegsEl = q("#dbg-gpr-regs");
    this.ctrlRegsEl = q("#dbg-ctrl-regs");
    this.bankRegsEl = q("#dbg-bank-regs");
    this.dspRegsEl = q("#dbg-dsp-regs");
    this.illegalBannerEl = q("#dbg-illegal-banner");
    this.disasmFollowEl = q("#dbg-disasm-follow");
    this.disasmAddrInput = q("#dbg-disasm-addr");
    this.disasmBodyEl = q("#dbg-disasm-body");

    this.memAddrInput = q("#dbg-mem-addr");
    this.memLenSelect = q("#dbg-mem-len");
    this.memMetaEl = q("#dbg-mem-meta");
    this.memBodyEl = q("#dbg-mem-body");

    this.chkBreakIllegal = q("#dbg-brk-illegal");
    this.chkBreakExc = q("#dbg-brk-exc");
    this.chkBreakIrq = q("#dbg-brk-irq");
    this.chkBreakSyscall = q("#dbg-brk-syscall");
    this.bpAddrInput = q("#dbg-bp-addr");
    this.bpListEl = q("#dbg-bp-list");
    this.wpAddrInput = q("#dbg-wp-addr");
    this.wpLenSelect = q("#dbg-wp-len");
    this.wpReadChk = q("#dbg-wp-r");
    this.wpWriteChk = q("#dbg-wp-w");
    this.wpListEl = q("#dbg-wp-list");
    this.chkTraceEnabled = q("#dbg-trace-on");
    this.traceBodyEl = q("#dbg-trace-body");

    this.profToggleBtn = q("#dbg-prof-toggle");
    this.profResetBtn = q("#dbg-prof-reset");
    this.profStatusPill = q("#dbg-prof-status");
    this.profMetricsEl = q("#dbg-prof-metrics");
    this.profHotspotsEl = q("#dbg-prof-hotspots");
    this.profHeadEl = q("#dbg-prof-head");
    this.profRowsEl = q("#dbg-prof-rows");

    this.hwBodyEl = q("#dbg-hw-body");
    this.mmioBodyEl = q("#dbg-mmio-body");
  }

  private bindEvents(signal: AbortSignal) {
    const on = <K extends keyof HTMLElementEventMap>(
      el: HTMLElement,
      ev: K,
      fn: (e: HTMLElementEventMap[K]) => void,
    ) => el.addEventListener(ev, fn, { signal });

    // Tabs
    for (const [tab, btn] of this.tabButtons) {
      on(btn, "click", () => this.selectTab(tab));
    }

    // Execution controls
    on(this.btnPause, "click", () => this.togglePause());
    on(this.btnStepBack, "click", () => void this.doStepBack());
    on(this.root.querySelector("#dbg-step")!, "click", () => void this.doStepInto());
    on(this.root.querySelector("#dbg-over")!, "click", () => void this.doStepOver());
    on(this.root.querySelector("#dbg-out")!, "click", () => void this.doStepOut());
    on(this.root.querySelector("#dbg-frame")!, "click", () => void this.doStepFrame());
    on(this.root.querySelector("#dbg-step100")!, "click", () => void this.doStepCycles(100));
    on(this.root.querySelector("#dbg-stop-dismiss")!, "click", () => {
      this.stopBanner = "";
      this.stopBannerEl.classList.add("hidden");
    });

    // Symbols toolbar
    on(this.root.querySelector("#dbg-sym-load")!, "click", () => {
      this.symFileInput.click();
    });
    on(this.symFileInput, "change", () => {
      const file = this.symFileInput.files?.[0];
      this.symFileInput.value = "";
      if (file) void this.loadSymbolsFile(file);
    });
    on(this.symClearBtn, "click", () => {
      this.symbols = new SymbolTable();
      this.symFileName = "";
      this.symError = "";
      this.updateSymbolStatus();
      this.updateSymbolDatalist("");
      this.scheduleRefresh(true, false);
    });

    // Symbol autocomplete on address inputs
    for (const inputEl of [
      this.disasmAddrInput,
      this.memAddrInput,
      this.bpAddrInput,
      this.wpAddrInput,
    ]) {
      on(inputEl, "input", () => {
        if (!this.symbols.isEmpty) {
          this.updateSymbolDatalist(inputEl.value);
        }
      });
    }

    // Backtrace / PC+PR quick jump bar
    on(this.btBarEl, "click", (e) => {
      const jump = (e.target as HTMLElement).closest<HTMLElement>("[data-disasm-jump]");
      if (jump) this.jumpToDisasm(Number(jump.dataset.disasmJump) >>> 0);
    });

    // Keyboard shortcuts when debugger is visible (and no input focused)
    window.addEventListener(
      "keydown",
      (e) => {
        if (!this.visible) return;
        const active = document.activeElement;
        if (active instanceof HTMLInputElement || active instanceof HTMLSelectElement) return;
        if (e.key === "F5") {
          e.preventDefault();
          this.togglePause();
        } else if (e.key === "F10") {
          e.preventDefault();
          void this.doStepOver();
        } else if (e.key === "F11") {
          e.preventDefault();
          if (e.shiftKey) {
            void this.doStepOut();
          } else {
            void this.doStepInto();
          }
        }
      },
      { signal },
    );

    // Register click (edit value or jump memory to register value)
    const handleRegClick = (e: MouseEvent) => {
      const target = e.target as HTMLElement;
      const valBtn = target.closest<HTMLElement>("[data-reg-edit]");
      if (valBtn) {
        const reg = valBtn.dataset.regEdit!;
        const cur = valBtn.dataset.regVal ?? "00000000";
        const entered = window.prompt(`Set ${reg.toUpperCase()} (hex):`, cur);
        if (entered === null) return;
        const parsed = parseHexAddr(entered);
        if (parsed === null) return;
        void this.emu
          .set_register(reg, parsed)
          .then((ok) => {
            if (ok) this.refresh(true);
          })
          .catch((err) => this.logAsyncError("set_register", err));
        return;
      }
      const jumpBtn = target.closest<HTMLElement>("[data-reg-jump]");
      if (jumpBtn) {
        const addr = Number(jumpBtn.dataset.regJump) >>> 0;
        this.jumpToMemory(addr);
      }
    };
    on(this.coreRegsEl, "click", handleRegClick);
    on(this.gprRegsEl, "click", handleRegClick);
    on(this.ctrlRegsEl, "click", handleRegClick);
    on(this.bankRegsEl, "click", handleRegClick);

    // Disassembly controls
    on(this.disasmFollowEl, "change", () => {
      this.disasmFollowPc = this.disasmFollowEl.checked;
      this.scheduleRefresh(true, false);
    });
    on(this.disasmAddrInput, "change", () => {
      const parsed = this.resolveAddrInput(this.disasmAddrInput.value);
      if (parsed === null) return;
      this.disasmAddr = parsed & ~1;
      this.disasmAddrInput.value = hex(this.disasmAddr);
      this.disasmFollowPc = false;
      this.disasmFollowEl.checked = false;
      this.scheduleRefresh(true, false);
    });
    on(this.disasmBodyEl, "click", (e) => {
      const target = e.target as HTMLElement;
      const runBtn = target.closest<HTMLElement>("[data-run-to]");
      if (runBtn) {
        const addr = Number(runBtn.dataset.runTo) >>> 0;
        void this.doRunTo(addr);
        return;
      }
      const bpBtn = target.closest<HTMLElement>("[data-bp-toggle]");
      if (bpBtn) {
        const addr = Number(bpBtn.dataset.bpToggle) >>> 0;
        void this.emu
          .toggle_breakpoint(addr)
          .then(() => this.scheduleRefresh(true, false))
          .catch((err) => this.logAsyncError("toggle_breakpoint", err));
      }
    });

    // Memory controls
    on(this.memAddrInput, "change", () => {
      const parsed = this.resolveAddrInput(this.memAddrInput.value);
      if (parsed !== null) {
        this.memAddr = parsed;
        this.memAddrInput.value = hex(this.memAddr);
        this.scheduleRefresh(true, false);
      }
    });
    on(this.memLenSelect, "change", () => {
      this.memLen = Number.parseInt(this.memLenSelect.value, 10) || 128;
      this.scheduleRefresh(true, false);
    });
    for (const btn of this.root.querySelectorAll<HTMLButtonElement>("[data-mem-delta]")) {
      on(btn, "click", () => {
        const delta = Number.parseInt(btn.dataset.memDelta!, 10);
        this.memAddr = (this.memAddr + delta) >>> 0;
        this.memAddrInput.value = hex(this.memAddr);
        this.scheduleRefresh(true, false);
      });
    }
    on(this.root.querySelector("#dbg-mem-jumps")!, "click", (e) => {
      const btn = (e.target as HTMLElement).closest<HTMLButtonElement>("[data-jump]");
      if (!btn) return;
      const key = btn.dataset.jump!;
      void (async () => {
        let addr = this.memAddr;
        if (key === "pc") addr = (await this.emu.pc()) >>> 0;
        else if (key === "sp") addr = (await this.emu.registers())[15] >>> 0;
        else if (key === "pr") addr = (await this.emu.pr()) >>> 0;
        else if (key === "gbr") addr = (await this.emu.gbr()) >>> 0;
        else {
          const parsed = parseHexAddr(key);
          if (parsed !== null) addr = parsed;
        }
        if (this.signal.aborted) return;
        this.memAddr = addr;
        this.memAddrInput.value = hex(addr);
        this.scheduleRefresh(true, false);
      })().catch((err) => this.logAsyncError("mem jump", err));
    });
    on(this.memBodyEl, "click", (e) => {
      const cell = (e.target as HTMLElement).closest<HTMLElement>("[data-mem-byte]");
      if (!cell) return;
      const addr = Number(cell.dataset.memByte) >>> 0;
      const cur = cell.textContent?.trim() ?? "00";
      const entered = window.prompt(`Write byte @ 0x${hex(addr)} (hex 00..FF):`, cur);
      if (entered === null) return;
      const parsed = parseHexAddr(entered);
      if (parsed === null || parsed > 0xff) return;
      void this.emu
        .poke_memory(addr, parsed)
        .then((ok) => {
          if (!ok) {
            this.stopBanner = `0x${hex(addr)} is read-only (Flash/MMIO/unmapped)`;
          }
          this.scheduleRefresh(true, false);
        })
        .catch((err) => this.logAsyncError("poke_memory", err));
    });

    // Break-on-event flags
    const syncBreakFlags = () => {
      void this.emu
        .set_break_flags(
          this.chkBreakIllegal.checked,
          this.chkBreakExc.checked,
          this.chkBreakIrq.checked,
          this.chkBreakSyscall.checked,
        )
        .then(() => this.refreshBadges())
        .catch((err) => this.logAsyncError("set_break_flags", err));
    };
    on(this.chkBreakIllegal, "change", syncBreakFlags);
    on(this.chkBreakExc, "change", syncBreakFlags);
    on(this.chkBreakIrq, "change", syncBreakFlags);
    on(this.chkBreakSyscall, "change", syncBreakFlags);

    // Breakpoint add/clear/list
    on(this.root.querySelector("#dbg-bp-form")!, "submit", (e) => {
      e.preventDefault();
      const addr = this.resolveAddrInput(this.bpAddrInput.value);
      if (addr === null) return;
      this.bpAddrInput.value = "";
      void this.emu
        .add_breakpoint(addr)
        .then(() => this.scheduleRefresh(true, false))
        .catch((err) => this.logAsyncError("add_breakpoint", err));
    });
    on(this.root.querySelector("#dbg-bp-clear")!, "click", () => {
      void this.emu
        .clear_breakpoints()
        .then(() => this.scheduleRefresh(true, false))
        .catch((err) => this.logAsyncError("clear_breakpoints", err));
    });
    on(this.bpListEl, "click", (e) => {
      const target = e.target as HTMLElement;
      const del = target.closest<HTMLElement>("[data-bp-del]");
      if (del) {
        void this.emu
          .remove_breakpoint(Number(del.dataset.bpDel) >>> 0)
          .then(() => this.scheduleRefresh(true, false))
          .catch((err) => this.logAsyncError("remove_breakpoint", err));
        return;
      }
      const jump = target.closest<HTMLElement>("[data-disasm-jump]");
      if (jump) {
        this.jumpToDisasm(Number(jump.dataset.disasmJump) >>> 0);
      }
    });

    // Watchpoint add/clear/list
    on(this.root.querySelector("#dbg-wp-form")!, "submit", (e) => {
      e.preventDefault();
      const addr = this.resolveAddrInput(this.wpAddrInput.value);
      if (addr === null) return;
      const len = Number.parseInt(this.wpLenSelect.value, 10) || 4;
      const onRead = this.wpReadChk.checked;
      const onWrite = this.wpWriteChk.checked;
      this.wpAddrInput.value = "";
      void this.emu
        .add_watchpoint(addr, len, onRead, onWrite)
        .then(() => this.scheduleRefresh(true, false))
        .catch((err) => this.logAsyncError("add_watchpoint", err));
    });
    on(this.root.querySelector("#dbg-wp-clear")!, "click", () => {
      void this.emu
        .clear_watchpoints()
        .then(() => this.scheduleRefresh(true, false))
        .catch((err) => this.logAsyncError("clear_watchpoints", err));
    });
    on(this.wpListEl, "click", (e) => {
      const target = e.target as HTMLElement;
      const del = target.closest<HTMLElement>("[data-wp-del]");
      if (del) {
        void this.emu
          .remove_watchpoint(Number(del.dataset.wpDel))
          .then(() => this.scheduleRefresh(true, false))
          .catch((err) => this.logAsyncError("remove_watchpoint", err));
        return;
      }
      const jump = target.closest<HTMLElement>("[data-mem-jump]");
      if (jump) {
        this.jumpToMemory(Number(jump.dataset.memJump) >>> 0);
      }
    });

    // Trace controls
    on(this.chkTraceEnabled, "change", () => {
      void this.emu
        .set_trace_enabled(this.chkTraceEnabled.checked)
        .then(() => this.scheduleRefresh(true, false))
        .catch((err) => this.logAsyncError("set_trace_enabled", err));
    });
    on(this.root.querySelector("#dbg-trace-clear")!, "click", () => {
      void this.emu
        .clear_trace()
        .then(() => this.scheduleRefresh(true, false))
        .catch((err) => this.logAsyncError("clear_trace", err));
    });
    on(this.traceBodyEl, "click", (e) => {
      const jump = (e.target as HTMLElement).closest<HTMLElement>("[data-disasm-jump]");
      if (jump) this.jumpToDisasm(Number(jump.dataset.disasmJump) >>> 0);
    });

    // Profiler controls
    on(this.profToggleBtn, "click", () => {
      void (async () => {
        const next = !(await this.emu.is_profiler_enabled());
        await this.emu.set_profiler_enabled(next);
        this.scheduleRefresh(true, false);
      })().catch((err) => this.logAsyncError("toggle_profiler", err));
    });
    on(this.profResetBtn, "click", () => {
      void this.emu
        .reset_profiler()
        .then(() => this.scheduleRefresh(true, false))
        .catch((err) => this.logAsyncError("reset_profiler", err));
    });
    on(this.profHotspotsEl, "click", (e) => {
      const row = (e.target as HTMLElement).closest<HTMLElement>("[data-disasm-jump]");
      if (row) this.jumpToDisasm(Number(row.dataset.disasmJump) >>> 0);
    });

    // MMIO filter & clear
    on(this.root.querySelector("#dbg-mmio-filters")!, "click", (e) => {
      const btn = (e.target as HTMLElement).closest<HTMLButtonElement>("[data-mmio-filter]");
      if (!btn) return;
      this.mmioFilter = btn.dataset.mmioFilter as "all" | "writes" | "reads";
      for (const b of this.root.querySelectorAll<HTMLButtonElement>("[data-mmio-filter]")) {
        b.classList.toggle("active", b === btn);
      }
      this.scheduleRefresh(true, false);
    });
    on(this.root.querySelector("#dbg-mmio-clear")!, "click", () => {
      void this.emu
        .clear_mmio_log()
        .then(() => this.scheduleRefresh(true, false))
        .catch((err) => this.logAsyncError("clear_mmio_log", err));
    });
    on(this.mmioBodyEl, "click", (e) => {
      const jump = (e.target as HTMLElement).closest<HTMLElement>("[data-disasm-jump]");
      if (jump) this.jumpToDisasm(Number(jump.dataset.disasmJump) >>> 0);
    });
  }

  private async loadSymbolsFile(file: File) {
    try {
      const bytes = new Uint8Array(await file.arrayBuffer());
      const { table } = parseSymbols(bytes);
      this.symbols = table;
      this.symFileName = file.name;
      this.symError = table.isEmpty ? "No symbols found" : "";
    } catch (err) {
      this.symbols = new SymbolTable();
      this.symFileName = "";
      this.symError = err instanceof Error ? err.message : String(err);
    }
    this.updateSymbolStatus();
    this.updateSymbolDatalist("");
    this.scheduleRefresh(true, false);
  }

  private updateSymbolStatus() {
    if (this.symError) {
      this.symStatusEl.textContent = this.symError;
      this.symStatusEl.className = "dbg-sym-status error";
      this.symClearBtn.classList.add("hidden");
    } else if (!this.symbols.isEmpty) {
      this.symStatusEl.textContent = `${this.symbols.size.toLocaleString()} syms · ${this.symFileName}`;
      this.symStatusEl.className = "dbg-sym-status loaded";
      this.symClearBtn.classList.remove("hidden");
    } else {
      this.symStatusEl.textContent = "No symbols";
      this.symStatusEl.className = "dbg-sym-status";
      this.symClearBtn.classList.add("hidden");
    }
  }

  private updateSymbolDatalist(query: string) {
    if (this.symbols.isEmpty) {
      this.symDatalistEl.innerHTML = "";
      return;
    }
    const matches = this.symbols.search(query, 25);
    this.symDatalistEl.innerHTML = matches
      .map((s) => `<option value="${escapeHtml(s.name)}">0x${hex(s.addr)}</option>`)
      .join("");
  }

  private resolveAddrInput(raw: string): number | null {
    const trimmed = raw.trim();
    if (!trimmed) return null;
    const plusIdx = trimmed.indexOf("+");
    if (plusIdx > 0) {
      const base = this.resolveAddrInput(trimmed.slice(0, plusIdx));
      if (base === null) return null;
      const offStr = trimmed.slice(plusIdx + 1).trim();
      const off = /^0x/i.test(offStr)
        ? parseHexAddr(offStr)
        : /^\d+$/.test(offStr)
          ? Number.parseInt(offStr, 10) >>> 0
          : parseHexAddr(offStr);
      if (off === null) return null;
      return (base + off) >>> 0;
    }
    if (/^0x/i.test(trimmed)) {
      return parseHexAddr(trimmed);
    }
    if (!this.symbols.isEmpty) {
      const symAddr = this.symbols.lookupByName(trimmed);
      if (symAddr !== null) return symAddr;
    }
    return parseHexAddr(trimmed);
  }

  private resolveTargetSymbol(text: string, comment: string): string | null {
    if (this.symbols.isEmpty) return null;
    const branchMatch = /^(?:bra|bsr|bt|bf|bt\/s|bf\/s|ldrs|ldre)\s+0x([0-9a-fA-F]{8})$/.exec(
      text.trim(),
    );
    if (branchMatch) {
      const target = Number.parseInt(branchMatch[1], 16) >>> 0;
      return this.symbols.formatAddr(target);
    }
    const litMatch = /^(?:=|-> )0x([0-9a-fA-F]{8})/.exec(comment.trim());
    if (litMatch) {
      const target = Number.parseInt(litMatch[1], 16) >>> 0;
      return this.symbols.formatAddr(target);
    }
    return null;
  }

  private selectTab(tab: DbgTab) {
    this.activeTab = tab;
    for (const [k, btn] of this.tabButtons) {
      const active = k === tab;
      btn.classList.toggle("active", active);
      btn.setAttribute("aria-selected", String(active));
    }
    for (const [k, pane] of this.tabPanes) {
      pane.classList.toggle("hidden", k !== tab);
    }
    this.scheduleRefresh(true, false);
  }

  private jumpToDisasm(addr: number) {
    this.disasmFollowPc = false;
    this.disasmFollowEl.checked = false;
    this.disasmAddr = addr & ~1;
    this.disasmAddrInput.value = hex(this.disasmAddr);
    this.selectTab("cpu");
  }

  private jumpToMemory(addr: number) {
    this.memAddr = addr >>> 0;
    this.memAddrInput.value = hex(this.memAddr);
    this.selectTab("mem");
  }

  private logAsyncError(context: string, err: unknown) {
    if (!this.signal.aborted) {
      console.warn(`Debugger ${context} failed:`, err);
    }
  }

  private togglePause() {
    const nextPaused = !this.hooks.isPaused();
    this.hooks.setPaused(nextPaused);
    if (!nextPaused) {
      this.stopBanner = "";
    }
    this.scheduleRefresh(true, false);
  }

  private finishStep(reason: string) {
    this.hooks.setPaused(true);
    this.stopBanner = reason;
    this.updateRewindCount(this.emu.getRewindCount());
    this.hooks.syncBacklight(false);
    this.hooks.refreshLcd(true);
    this.refresh(true);
  }

  private async runStepAction(label: string, fn: () => Promise<string>): Promise<void> {
    if (this.stepping) return;
    this.stepping = true;
    try {
      this.hooks.setPaused(true);
      const reason = await fn();
      if (this.signal.aborted) return;
      this.finishStep(reason);
    } catch (err) {
      this.logAsyncError(label, err);
    } finally {
      this.stepping = false;
    }
  }

  private async doStepBack(): Promise<void> {
    if (this.stepping) return;
    this.stepping = true;
    try {
      this.hooks.setPaused(true);
      const res = await this.emu.rewindBack(1);
      if (this.signal.aborted) return;
      this.updateRewindCount(res.status.count);
      if (res.restored && res.entry) {
        this.stopBanner = `Rewound to cycle ${Math.floor(res.entry.cycles).toLocaleString()} (${res.entry.label})`;
        this.hooks.syncBacklight(true);
        this.hooks.refreshLcd(true);
        this.refresh(true);
      } else {
        this.btnStepBack.disabled = true;
        this.stopBanner = "No earlier rewind checkpoints available";
        this.stopBannerText.textContent = this.stopBanner;
        this.stopBannerEl.classList.remove("hidden");
        this.scheduleRefresh(true, false);
      }
    } catch (err) {
      this.logAsyncError("step_back", err);
    } finally {
      this.stepping = false;
    }
  }

  private doStepInto(): Promise<void> {
    return this.runStepAction("step_instruction_debug", () => this.emu.step_instruction_debug());
  }

  private doStepOver(): Promise<void> {
    return this.runStepAction("step_over", () => this.emu.step_over(STEP_MAX_CYCLES));
  }

  private doStepOut(): Promise<void> {
    return this.runStepAction("step_out", () => this.emu.step_out(STEP_MAX_CYCLES));
  }

  private doRunTo(addr: number): Promise<void> {
    return this.runStepAction("run_to", () => this.emu.run_to(addr, STEP_MAX_CYCLES));
  }

  private doStepFrame(): Promise<void> {
    return this.runStepAction("step_frame", async () => {
      const cpuHz = await this.emu.cpu_hz();
      const budget = Math.max(100_000, Math.round(cpuHz / 15));
      return this.emu.step_frame(budget);
    });
  }

  private doStepCycles(cycles: number): Promise<void> {
    return this.runStepAction("step_cycles_debug", () => this.emu.step_cycles_debug(cycles));
  }

  private syncWorkerDebugRun(breaks: BreaksSnapshot): void {
    const hasHooks =
      breaks.breakpoints.length > 0 ||
      breaks.watchpoints.length > 0 ||
      breaks.break_on_illegal ||
      breaks.break_on_exception ||
      breaks.break_on_interrupt ||
      breaks.break_on_syscall ||
      breaks.trace_enabled;
    if (hasHooks !== this.lastDebugRunActive) {
      this.lastDebugRunActive = hasHooks;
      void this.emu.setDebugRunActive(hasHooks).catch((err) => this.logAsyncError("setDebugRunActive", err));
    }
  }

  private applyBadges(breaks: BreaksSnapshot, mmioCount: number, profEnabled: boolean): void {
    const totalBreaks =
      breaks.breakpoints.length +
      breaks.watchpoints.length +
      Number(breaks.break_on_illegal) +
      Number(breaks.break_on_exception) +
      Number(breaks.break_on_interrupt) +
      Number(breaks.break_on_syscall);
    this.badgeBreaks.textContent = String(totalBreaks);
    this.badgeBreaks.classList.toggle("hidden", totalBreaks === 0);

    this.badgeMmio.textContent = String(mmioCount);
    this.badgeMmio.classList.toggle("hidden", mmioCount === 0);

    this.badgeProf.classList.toggle("hidden", !profEnabled);
    this.syncWorkerDebugRun(breaks);
  }

  private async refreshBadges(): Promise<void> {
    const [breaksJson, mmioJson, profEnabled] = await Promise.all([
      this.emu.debug_breaks_json(),
      this.emu.debug_mmio_json(),
      this.emu.is_profiler_enabled(),
    ]);
    if (this.signal.aborted) return;
    const breaks = JSON.parse(breaksJson) as BreaksSnapshot;
    const mmio = JSON.parse(mmioJson) as MmioRow[];
    this.applyBadges(breaks, mmio.length, profEnabled);
  }

  public refresh(force = false): void {
    this.scheduleRefresh(force, force);
  }

  private scheduleRefresh(force: boolean, trackDiff: boolean): void {
    if (!this.visible || this.signal.aborted) return;
    if (this.refreshInFlight && !force) return;
    const gen = ++this.refreshGen;
    this.refreshInFlight = true;
    void this.runRefresh(gen, trackDiff);
  }

  private async runRefresh(gen: number, trackDiff: boolean): Promise<void> {
    try {
      const tab = this.activeTab;
      const followPc = this.disasmFollowPc;
      const disasmAddr = this.disasmAddr;
      const memAddr = this.memAddr;
      const memLen = this.memLen;

      let cpuJson: string;
      let breaksJson: string;
      let mmioJson: string;
      let profEnabled: boolean;
      let disasmJson: string | null = null;
      let memJson: string | null = null;
      let traceJson: string | null = null;
      let profSnap: ProfilerSnapshot | null = null;
      let hwJson: string | null = null;

      switch (tab) {
        case "cpu": {
          if (!followPc) {
            [cpuJson, breaksJson, mmioJson, profEnabled, disasmJson] = await Promise.all([
              this.emu.debug_cpu_json(),
              this.emu.debug_breaks_json(),
              this.emu.debug_mmio_json(),
              this.emu.is_profiler_enabled(),
              this.emu.debug_disasm_json(disasmAddr, 0, 18),
            ]);
          } else {
            [cpuJson, breaksJson, mmioJson, profEnabled] = await Promise.all([
              this.emu.debug_cpu_json(),
              this.emu.debug_breaks_json(),
              this.emu.debug_mmio_json(),
              this.emu.is_profiler_enabled(),
            ]);
          }
          break;
        }
        case "mem": {
          [cpuJson, breaksJson, mmioJson, profEnabled, memJson] = await Promise.all([
            this.emu.debug_cpu_json(),
            this.emu.debug_breaks_json(),
            this.emu.debug_mmio_json(),
            this.emu.is_profiler_enabled(),
            this.emu.debug_memory_json(memAddr, memLen),
          ]);
          break;
        }
        case "breaks": {
          [cpuJson, breaksJson, mmioJson, profEnabled, traceJson] = await Promise.all([
            this.emu.debug_cpu_json(),
            this.emu.debug_breaks_json(),
            this.emu.debug_mmio_json(),
            this.emu.is_profiler_enabled(),
            this.emu.debug_trace_json(),
          ]);
          break;
        }
        case "prof": {
          let profJson: string;
          [cpuJson, breaksJson, mmioJson, profJson] = await Promise.all([
            this.emu.debug_cpu_json(),
            this.emu.debug_breaks_json(),
            this.emu.debug_mmio_json(),
            this.emu.profiler_snapshot_json(30),
          ]);
          profSnap = JSON.parse(profJson) as ProfilerSnapshot;
          profEnabled = profSnap.enabled;
          break;
        }
        case "hw": {
          [cpuJson, breaksJson, mmioJson, profEnabled, hwJson] = await Promise.all([
            this.emu.debug_cpu_json(),
            this.emu.debug_breaks_json(),
            this.emu.debug_mmio_json(),
            this.emu.is_profiler_enabled(),
            this.emu.debug_hardware_json(),
          ]);
          break;
        }
        case "mmio": {
          [cpuJson, breaksJson, mmioJson, profEnabled] = await Promise.all([
            this.emu.debug_cpu_json(),
            this.emu.debug_breaks_json(),
            this.emu.debug_mmio_json(),
            this.emu.is_profiler_enabled(),
          ]);
          break;
        }
      }

      if (!this.visible || this.signal.aborted || gen !== this.refreshGen) return;

      const cpu = JSON.parse(cpuJson) as CpuSnapshot;
      if (tab === "cpu" && disasmJson === null) {
        disasmJson = await this.emu.debug_disasm_json(cpu.pc >>> 0, 5, 14);
        if (!this.visible || this.signal.aborted || gen !== this.refreshGen) return;
      }

      const breaks = JSON.parse(breaksJson) as BreaksSnapshot;
      const mmio = JSON.parse(mmioJson) as MmioRow[];
      const paused = this.hooks.isPaused();

      // Update execution bar
      this.btnPause.textContent = paused ? "Resume" : "Pause";
      this.btnPause.classList.toggle("primary", paused);

      if (cpu.halted) {
        this.statusPill.textContent = "HALTED";
        this.statusPill.className = "dbg-pill danger";
      } else if (cpu.in_delay_slot && cpu.delayed_target !== null) {
        this.statusPill.textContent = `DELAY → 0x${hex(cpu.delayed_target)}`;
        this.statusPill.className = "dbg-pill warn";
      } else if (cpu.sleeping) {
        this.statusPill.textContent = paused ? "PAUSED · SLEEP" : "SLEEP";
        this.statusPill.className = "dbg-pill warn";
      } else if (paused) {
        this.statusPill.textContent = cpu.syscall_name ? `PAUSED · ${cpu.syscall_name}` : "PAUSED";
        this.statusPill.className = "dbg-pill paused";
      } else {
        this.statusPill.textContent = "RUNNING";
        this.statusPill.className = "dbg-pill running";
      }
      this.statusMeta.textContent = `${(cpu.cpu_hz / 1_000_000).toFixed(2)} MHz · ${Math.floor(cpu.cycles).toLocaleString()} cyc`;

      if (this.stopBanner) {
        this.stopBannerText.textContent = this.stopBanner;
        this.stopBannerEl.classList.remove("hidden");
      } else {
        this.stopBannerEl.classList.add("hidden");
      }

      if (trackDiff && this.prevCpu) {
        this.changedRegs.clear();
        const prev = this.prevCpu;
        for (const k of [
          "pc",
          "sr",
          "pr",
          "gbr",
          "vbr",
          "mach",
          "macl",
          "ssr",
          "spc",
          "sgr",
          "dbr",
        ] as const) {
          if (prev[k] !== cpu[k]) this.changedRegs.add(k);
        }
        for (let i = 0; i < 16; i++) {
          if (prev.r[i] !== cpu.r[i]) this.changedRegs.add(`r${i}`);
        }
        for (let i = 0; i < 8; i++) {
          if (prev.r_bank[i] !== cpu.r_bank[i]) this.changedRegs.add(`r${i}_bank`);
        }
      } else if (!paused) {
        this.changedRegs.clear();
      }
      this.prevCpu = cpu;

      this.applyBadges(breaks, mmio.length, profEnabled);

      switch (tab) {
        case "cpu":
          this.renderCpuTab(cpu, JSON.parse(disasmJson!) as DisasmRow[]);
          break;
        case "mem":
          this.renderMemoryTab(JSON.parse(memJson!) as MemorySnapshot);
          break;
        case "breaks":
          this.renderBreaksTab(breaks, JSON.parse(traceJson!) as TraceRow[]);
          break;
        case "prof":
          this.renderProfilerTab(profSnap!);
          break;
        case "hw":
          this.renderHardwareTab(JSON.parse(hwJson!) as HardwareSnapshot);
          break;
        case "mmio":
          this.renderMmioTab(mmio);
          break;
      }
    } catch (err) {
      this.logAsyncError("refresh", err);
    } finally {
      if (gen === this.refreshGen) {
        this.refreshInFlight = false;
      }
    }
  }

  private renderRegCell(label: string, regKey: string, val: number, jumpable = true): string {
    const changed = this.changedRegs.has(regKey) ? " changed" : "";
    const h = hex(val);
    const nameHtml = jumpable
      ? `<button class="dbg-reg-name" data-reg-jump="${val >>> 0}" title="Inspect 0x${h} in Memory" type="button">${label}</button>`
      : `<span class="dbg-reg-name static">${label}</span>`;
    return `<div class="dbg-reg${changed}">${nameHtml}<button class="dbg-reg-val" data-reg-edit="${regKey}" data-reg-val="${h}" title="Click to edit ${label}" type="button">${h}</button></div>`;
  }

  private renderCpuTab(cpu: CpuSnapshot, lines: DisasmRow[]) {
    if (cpu.last_illegal) {
      this.illegalBannerEl.textContent = `Last illegal opcode: ${cpu.last_illegal}`;
      this.illegalBannerEl.classList.remove("hidden");
    } else {
      this.illegalBannerEl.classList.add("hidden");
    }

    // Decoded SR flags
    const sr = cpu.sr >>> 0;
    const imask = (sr >>> 4) & 0xf;
    const rc = (sr >>> 16) & 0xfff;
    const flags: Array<[string, boolean]> = [
      ["MD", (sr & (1 << 30)) !== 0],
      ["RB", (sr & (1 << 29)) !== 0],
      ["BL", (sr & (1 << 28)) !== 0],
      ["DSP", (sr & (1 << 12)) !== 0],
      ["DMY", (sr & (1 << 11)) !== 0],
      ["DMX", (sr & (1 << 10)) !== 0],
      ["M", (sr & (1 << 9)) !== 0],
      ["Q", (sr & (1 << 8)) !== 0],
      ["S", (sr & (1 << 1)) !== 0],
      ["T", (sr & 1) !== 0],
    ];
    this.srFlagsEl.innerHTML =
      flags
        .map(([name, on]) => `<span class="dbg-flag${on ? " on" : ""}">${name}</span>`)
        .join("") +
      `<span class="dbg-flag info">IMASK=${imask.toString(16).toUpperCase()}</span>` +
      (rc > 0 ? `<span class="dbg-flag on">RC=${rc}</span>` : "");

    // Backtrace / current location bar when symbols are loaded
    if (!this.symbols.isEmpty) {
      const pcSym = this.symbols.formatAddr(cpu.pc);
      const prSym = this.symbols.formatAddr(cpu.pr);
      const spcSym = cpu.spc ? this.symbols.formatAddr(cpu.spc) : null;
      const parts: string[] = [
        `<span>PC <button class="dbg-link-addr" data-disasm-jump="${cpu.pc >>> 0}" type="button">${escapeHtml(pcSym ?? `0x${hex(cpu.pc)}`)}</button></span>`,
        `<span>PR <button class="dbg-link-addr" data-disasm-jump="${cpu.pr >>> 0}" type="button">${escapeHtml(prSym ?? `0x${hex(cpu.pr)}`)}</button></span>`,
      ];
      if (spcSym) {
        parts.push(
          `<span>SPC <button class="dbg-link-addr" data-disasm-jump="${cpu.spc >>> 0}" type="button">${escapeHtml(spcSym)}</button></span>`,
        );
      }
      this.btBarEl.innerHTML = parts.join("");
      this.btBarEl.classList.remove("hidden");
    } else {
      this.btBarEl.classList.add("hidden");
    }

    // Core registers
    this.coreRegsEl.innerHTML = [
      this.renderRegCell("PC", "pc", cpu.pc),
      this.renderRegCell("SR", "sr", cpu.sr, false),
      this.renderRegCell("PR", "pr", cpu.pr),
      this.renderRegCell("GBR", "gbr", cpu.gbr),
      this.renderRegCell("VBR", "vbr", cpu.vbr),
      this.renderRegCell("MACH", "mach", cpu.mach, false),
      this.renderRegCell("MACL", "macl", cpu.macl, false),
    ].join("");

    // GPR R0..R15
    this.gprRegsEl.innerHTML = cpu.r
      .map((v, i) => this.renderRegCell(i === 15 ? "SP" : `R${i}`, `r${i}`, v))
      .join("");

    // Control & Exception registers
    this.ctrlRegsEl.innerHTML = [
      this.renderRegCell("SPC", "spc", cpu.spc),
      this.renderRegCell("SSR", "ssr", cpu.ssr, false),
      this.renderRegCell("SGR", "sgr", cpu.sgr),
      this.renderRegCell("DBR", "dbr", cpu.dbr),
      `<div class="dbg-reg"><span class="dbg-reg-name static">EXPEVT</span><span class="dbg-reg-val static">${hex(cpu.expevt, 4)}</span></div>`,
      `<div class="dbg-reg"><span class="dbg-reg-name static">INTEVT</span><span class="dbg-reg-val static">${hex(cpu.intevt, 4)}</span></div>`,
      `<div class="dbg-reg"><button class="dbg-reg-name" data-reg-jump="${cpu.tea >>> 0}" type="button">TEA</button><span class="dbg-reg-val static">${hex(cpu.tea)}</span></div>`,
      `<div class="dbg-reg"><span class="dbg-reg-name static">CCR</span><span class="dbg-reg-val static">${hex(cpu.ccr, 4)}</span></div>`,
      `<div class="dbg-reg"><span class="dbg-reg-name static">MMUCR</span><span class="dbg-reg-val static">${hex(cpu.mmucr)}</span></div>`,
    ].join("");

    // Banked R0..R7
    this.bankRegsEl.innerHTML = cpu.r_bank
      .map((v, i) => this.renderRegCell(`R${i}B`, `r${i}_bank`, v))
      .join("");

    // DSP unit
    const d = cpu.dsp;
    const dsrFlags = [
      (d.dsr & 0x80) !== 0 ? "GT" : "",
      (d.dsr & 0x40) !== 0 ? "Z" : "",
      (d.dsr & 0x20) !== 0 ? "N" : "",
      (d.dsr & 0x10) !== 0 ? "V" : "",
      (d.dsr & 0x01) !== 0 ? "DC" : "",
    ]
      .filter(Boolean)
      .join(" ");
    const cs = (d.dsr >>> 1) & 7;
    this.dspRegsEl.innerHTML = `
      <div class="dbg-kv-grid mono-inline">
        <span>A0  ${hex(d.a0g, 2)}:${hex(d.a0)}</span>
        <span>A1  ${hex(d.a1g, 2)}:${hex(d.a1)}</span>
        <span>X0  ${hex(d.x0)}</span>
        <span>X1  ${hex(d.x1)}</span>
        <span>Y0  ${hex(d.y0)}</span>
        <span>Y1  ${hex(d.y1)}</span>
        <span>M0  ${hex(d.m0)}</span>
        <span>M1  ${hex(d.m1)}</span>
        <span>MOD ${hex(cpu.mod)}</span>
        <span>DSR ${hex(d.dsr, 2)} (CS=${cs} ${dsrFlags || "-"})</span>
        <span>RS  ${hex(cpu.rs)}</span>
        <span>RE  ${hex(cpu.re)}</span>
      </div>
    `;

    // Disassembly
    const center = this.disasmFollowPc ? cpu.pc >>> 0 : this.disasmAddr;
    if (this.disasmFollowPc && document.activeElement !== this.disasmAddrInput) {
      this.disasmAddrInput.value = hex(center);
    }

    let prevHadDelaySlot = false;
    this.disasmBodyEl.innerHTML = lines
      .map((line, idx) => {
        const isPc = line.addr === cpu.pc >>> 0;
        const isDelaySlot = prevHadDelaySlot || (isPc && cpu.in_delay_slot);
        prevHadDelaySlot = line.has_delay_slot;
        const rawHex =
          line.op2 !== null ? `${hex(line.op1, 4)} ${hex(line.op2, 4)}` : `${hex(line.op1, 4)}     `;
        const rowClass = [
          "dbg-dline",
          isPc ? "is-pc" : "",
          line.is_bp ? "is-bp" : "",
          !line.mapped ? "unmapped" : "",
        ]
          .filter(Boolean)
          .join(" ");
        const slotTag = isDelaySlot ? `<span class="dbg-slot-tag" title="Branch delay slot">slot</span>` : "";
        const commentHtml = line.comment
          ? `<span class="dbg-dcomment">; ${escapeHtml(line.comment)}</span>`
          : "";
        const targetSym = this.resolveTargetSymbol(line.text, line.comment);
        const targetSymHtml = targetSym
          ? `<span class="dbg-sym-target">&lt;${escapeHtml(targetSym)}&gt;</span>`
          : "";

        let labelHtml = "";
        if (!this.symbols.isEmpty) {
          const exact = this.symbols.resolveExact(line.addr);
          if (exact) {
            labelHtml = `<div class="dbg-sym-header"><span class="dbg-sym-label">${escapeHtml(exact.name)}:</span><span class="dbg-sym-addr">0x${hex(line.addr)}</span></div>`;
          } else if (idx === 0) {
            const near = this.symbols.resolveNearest(line.addr);
            if (near && near.offset > 0) {
              labelHtml = `<div class="dbg-sym-context">&lt;${escapeHtml(near.name)}+0x${near.offset.toString(16).toUpperCase()}&gt;</div>`;
            }
          }
        }

        return `${labelHtml}
          <div class="${rowClass}">
            <button class="dbg-bp-dot${line.is_bp ? " active" : ""}" data-bp-toggle="${line.addr}" title="Toggle breakpoint at 0x${hex(line.addr)}" type="button">${line.is_bp ? "●" : isPc ? "▶" : "·"}</button>
            <span class="dbg-daddr">${hex(line.addr)}</span>
            <span class="dbg-dhex">${rawHex}</span>
            <span class="dbg-dtext">${slotTag}${escapeHtml(line.text)} ${commentHtml}${targetSymHtml}</span>
            <button class="dbg-runto" data-run-to="${line.addr}" title="Run to 0x${hex(line.addr)}" type="button">⇥</button>
          </div>
        `;
      })
      .join("");
  }

  private renderMemoryTab(snap: MemorySnapshot) {
    const paText =
      snap.paddr === null
        ? `<span class="dbg-tag danger">UNMAPPED (TLB miss)</span>`
        : `PA 0x${hex(snap.paddr)} <span class="dbg-tag">${snap.cacheable ? "CACHED" : "UNCACHED"}</span>`;
    this.memMetaEl.innerHTML = `VA 0x${hex(snap.addr)} → ${paText}`;

    const rows: string[] = [];
    for (let off = 0; off < snap.bytes.length; off += 8) {
      const rowAddr = (snap.addr + off) >>> 0;
      const slice = snap.bytes.slice(off, off + 8);
      const hexCells = slice
        .map((b, i) => {
          const byteAddr = (rowAddr + i) >>> 0;
          if (b === null) {
            return `<span class="dbg-mbyte unmapped">--</span>`;
          }
          const zero = b === 0 ? " zero" : "";
          return `<button class="dbg-mbyte${zero}" data-mem-byte="${byteAddr}" title="0x${hex(byteAddr)} = ${b} (click to edit)" type="button">${hex(b, 2)}</button>`;
        })
        .join("");
      const ascii = slice
        .map((b) => (b !== null && b >= 0x20 && b <= 0x7e ? escapeHtml(String.fromCharCode(b)) : "."))
        .join("");
      rows.push(
        `<div class="dbg-mrow"><span class="dbg-maddr">${hex(rowAddr)}</span><span class="dbg-mhex">${hexCells}</span><span class="dbg-mascii">${ascii}</span></div>`,
      );
    }
    this.memBodyEl.innerHTML = rows.join("");
  }

  private renderBreaksTab(brk: BreaksSnapshot, trace: TraceRow[]) {
    this.chkBreakIllegal.checked = brk.break_on_illegal;
    this.chkBreakExc.checked = brk.break_on_exception;
    this.chkBreakIrq.checked = brk.break_on_interrupt;
    this.chkBreakSyscall.checked = brk.break_on_syscall;
    this.chkTraceEnabled.checked = brk.trace_enabled;

    this.bpListEl.innerHTML =
      brk.breakpoints.length === 0
        ? `<div class="dbg-empty">No breakpoints (click any disassembly line gutter to add)</div>`
        : brk.breakpoints
            .map((addr) => {
              const sym = !this.symbols.isEmpty ? this.symbols.formatAddr(addr) : null;
              const symHtml = sym ? `<span class="dbg-sym-inline">${escapeHtml(sym)}</span>` : "";
              return `
            <div class="dbg-list-item mono-inline">
              <button class="dbg-link-addr" data-disasm-jump="${addr}" type="button">0x${hex(addr)}${symHtml}</button>
              <button class="icon-btn" data-bp-del="${addr}" title="Remove breakpoint" type="button">×</button>
            </div>
          `;
            })
            .join("");

    this.wpListEl.innerHTML =
      brk.watchpoints.length === 0
        ? `<div class="dbg-empty">No watchpoints</div>`
        : brk.watchpoints
            .map((wp, idx) => {
              const rw = `${wp.on_read ? "R" : ""}${wp.on_write ? "W" : ""}`;
              const sym = !this.symbols.isEmpty ? this.symbols.formatAddr(wp.addr) : null;
              const symHtml = sym ? `<span class="dbg-sym-inline">${escapeHtml(sym)}</span>` : "";
              return `
                <div class="dbg-list-item mono-inline">
                  <button class="dbg-link-addr" data-mem-jump="${wp.addr}" type="button">0x${hex(wp.addr)} (${wp.len}B · ${rw})${symHtml}</button>
                  <button class="icon-btn" data-wp-del="${idx}" title="Remove watchpoint" type="button">×</button>
                </div>
              `;
            })
            .join("");

    if (trace.length === 0) {
      this.traceBodyEl.innerHTML = `<div class="dbg-empty">${
        brk.trace_enabled ? "Trace empty — step or run to capture" : "Enable Record to capture the last 128 instructions"
      }</div>`;
    } else {
      this.traceBodyEl.innerHTML = trace
        .slice()
        .reverse()
        .map((t) => {
          const pcSym = !this.symbols.isEmpty ? this.symbols.formatAddr(t.pc) : null;
          const pcSymHtml = pcSym
            ? `<span class="dbg-sym-inline" title="0x${hex(t.pc)}">${escapeHtml(pcSym)}</span>`
            : "";
          let badgeDetail = "";
          if (t.kind === "call" && t.code) {
            const targetSym = !this.symbols.isEmpty ? this.symbols.formatAddr(t.code) : null;
            badgeDetail = targetSym ? ` ${escapeHtml(targetSym)}` : ` 0x${hex(t.code)}`;
          } else if (t.kind === "syscall" && t.syscall_name) {
            badgeDetail = ` 0x${hex(t.code, 4)} ${escapeHtml(t.syscall_name)}`;
          } else if (t.code) {
            badgeDetail = ` 0x${hex(t.code, t.kind === "syscall" ? 4 : 3)}`;
          }
          const badge =
            t.kind !== "step"
              ? `<span class="dbg-tag ${t.kind === "exception" ? "danger" : "accent"}">${t.kind}${badgeDetail}</span>`
              : "";
          return `
            <div class="dbg-tline mono-inline">
              <button class="dbg-link-addr" data-disasm-jump="${t.pc}" type="button">${hex(t.pc)}</button>
              <span class="dbg-dtext">${pcSymHtml}${pcSymHtml ? " " : ""}${escapeHtml(t.text)} ${badge}</span>
            </div>
          `;
        })
        .join("");
    }
  }

  private setProfEmpty(message: string) {
    this.profHeadEl.classList.add("hidden");
    this.profRowEls.length = 0;
    const existing = this.profRowsEl.firstElementChild;
    if (
      this.profRowsEl.childElementCount === 1 &&
      existing?.classList.contains("dbg-empty") &&
      existing.textContent === message
    ) {
      return;
    }
    this.profRowsEl.innerHTML = `<div class="dbg-empty">${escapeHtml(message)}</div>`;
  }

  private createProfRow() {
    const row = document.createElement("button");
    row.className = "dbg-prof-row";
    row.type = "button";
    row.innerHTML = `
      <span class="dbg-prof-pc"></span>
      <span class="dbg-prof-sym"></span>
      <span class="dbg-prof-num"></span>
      <span class="dbg-prof-num"></span>
      <span class="dbg-prof-pct">
        <span class="dbg-prof-pct-txt"></span>
        <span class="dbg-prof-bar-wrap"><span class="dbg-prof-bar-fill"></span></span>
      </span>
    `;
    const nums = row.querySelectorAll<HTMLSpanElement>(".dbg-prof-num");
    return {
      row,
      pc: row.querySelector<HTMLSpanElement>(".dbg-prof-pc")!,
      sym: row.querySelector<HTMLSpanElement>(".dbg-prof-sym")!,
      hits: nums[0],
      cycles: nums[1],
      pctTxt: row.querySelector<HTMLSpanElement>(".dbg-prof-pct-txt")!,
      barFill: row.querySelector<HTMLSpanElement>(".dbg-prof-bar-fill")!,
    };
  }

  private renderProfilerTab(snap: ProfilerSnapshot) {
    this.profToggleBtn.disabled = false;
    this.profResetBtn.disabled = false;
    this.profToggleBtn.textContent = snap.enabled ? "Stop" : "Start";
    this.profToggleBtn.classList.toggle("primary", !snap.enabled);
    this.profToggleBtn.classList.toggle("danger", snap.enabled);
    this.profStatusPill.textContent = snap.enabled ? "RECORDING" : "IDLE";
    this.profStatusPill.className = snap.enabled ? "dbg-pill running" : "dbg-pill paused";

    const activeCycles = Math.max(0, snap.total_cycles - snap.sleep_cycles);
    const cpi = snap.total_instructions > 0 ? (activeCycles / snap.total_instructions).toFixed(2) : "—";
    const sleepPct =
      snap.total_cycles > 0 ? `${((snap.sleep_cycles / snap.total_cycles) * 100).toFixed(1)}%` : "—";
    const icTotal = snap.icache_hits + snap.icache_misses;
    const icPct = icTotal > 0 ? `${((snap.icache_hits / icTotal) * 100).toFixed(1)}%` : "—";
    const ocTotal = snap.ocache_hits + snap.ocache_misses;
    const ocPct = ocTotal > 0 ? `${((snap.ocache_hits / ocTotal) * 100).toFixed(1)}%` : "—";

    this.profMetricsEl.innerHTML = `
      <div class="dbg-prof-card" title="${Math.floor(snap.total_cycles).toLocaleString()} total cycles (${Math.floor(activeCycles).toLocaleString()} active)">
        <span class="dbg-prof-label">Total Cycles</span>
        <span class="dbg-prof-val">${formatCompactCount(snap.total_cycles)}</span>
        <span class="dbg-prof-sub">${formatCompactCount(activeCycles)} active</span>
      </div>
      <div class="dbg-prof-card" title="${Math.floor(snap.total_instructions).toLocaleString()} instructions">
        <span class="dbg-prof-label">Instructions</span>
        <span class="dbg-prof-val">${formatCompactCount(snap.total_instructions)}</span>
        <span class="dbg-prof-sub">${snap.hotspots.length} top PCs</span>
      </div>
      <div class="dbg-prof-card" title="Active cycles per instruction (excluding SLEEP)">
        <span class="dbg-prof-label">CPI</span>
        <span class="dbg-prof-val">${cpi}</span>
        <span class="dbg-prof-sub">active / inst</span>
      </div>
      <div class="dbg-prof-card" title="${Math.floor(snap.sleep_cycles).toLocaleString()} cycles spent in SLEEP">
        <span class="dbg-prof-label">Sleep %</span>
        <span class="dbg-prof-val">${sleepPct}</span>
        <span class="dbg-prof-sub">${formatCompactCount(snap.sleep_cycles)} cyc</span>
      </div>
      <div class="dbg-prof-card" title="I-Cache: ${snap.icache_hits.toLocaleString()} hits / ${snap.icache_misses.toLocaleString()} misses">
        <span class="dbg-prof-label">I-Cache Hit %</span>
        <span class="dbg-prof-val">${icPct}</span>
        <span class="dbg-prof-sub">${formatCompactCount(snap.icache_hits)} / ${formatCompactCount(icTotal)}</span>
      </div>
      <div class="dbg-prof-card" title="O-Cache: ${snap.ocache_hits.toLocaleString()} hits / ${snap.ocache_misses.toLocaleString()} misses">
        <span class="dbg-prof-label">O-Cache Hit %</span>
        <span class="dbg-prof-val">${ocPct}</span>
        <span class="dbg-prof-sub">${formatCompactCount(snap.ocache_hits)} / ${formatCompactCount(ocTotal)}</span>
      </div>
    `;

    if (snap.hotspots.length === 0) {
      this.setProfEmpty(
        snap.enabled
          ? "Recording — run or step to collect PC cycle hotspots"
          : "Click Start to profile CPU cycles, hotspots, and cache hit rates",
      );
      return;
    }

    this.profHeadEl.classList.remove("hidden");
    if (this.profRowEls.length === 0) {
      this.profRowsEl.textContent = "";
    }
    while (this.profRowEls.length < snap.hotspots.length) {
      const entry = this.createProfRow();
      this.profRowEls.push(entry);
      this.profRowsEl.appendChild(entry.row);
    }
    while (this.profRowEls.length > snap.hotspots.length) {
      this.profRowEls.pop()!.row.remove();
    }

    const denom = activeCycles > 0 ? activeCycles : Math.max(1, snap.total_cycles);
    for (let i = 0; i < snap.hotspots.length; i++) {
      const h = snap.hotspots[i];
      const el = this.profRowEls[i];
      const pct = Math.min(100, (h.cycles / denom) * 100);
      const pctStr = `${pct.toFixed(1)}%`;
      const sym = !this.symbols.isEmpty ? this.symbols.formatAddr(h.pc) : null;
      const pcHex = hex(h.pc);
      el.row.dataset.disasmJump = String(h.pc >>> 0);
      el.row.title = `Jump disassembly to 0x${pcHex}${sym ? ` (${sym})` : ""}`;
      el.pc.textContent = pcHex;
      el.sym.textContent = sym ?? "—";
      el.sym.classList.toggle("none", !sym);
      el.hits.textContent = formatCompactCount(h.hits);
      el.cycles.textContent = formatCompactCount(h.cycles);
      el.pctTxt.textContent = pctStr;
      el.barFill.style.width = pctStr;
    }
  }

  private renderHardwareTab(hw: HardwareSnapshot) {

    const pendingHtml =
      hw.intc.pending.length === 0
        ? `<div class="dbg-empty">No pending interrupts</div>`
        : hw.intc.pending
            .map((p) => {
              const active = !p.masked && p.prio > hw.intc.imask && !hw.intc.bl;
              const status = p.masked
                ? `<span class="dbg-tag">MASKED</span>`
                : p.prio <= hw.intc.imask
                  ? `<span class="dbg-tag">PRIO≤IMASK</span>`
                  : hw.intc.bl
                    ? `<span class="dbg-tag warn">BL=1</span>`
                    : `<span class="dbg-tag ok">READY</span>`;
              return `<div class="dbg-hw-row mono-inline"><span>0x${hex(p.intevt, 3)} ${escapeHtml(p.name)}</span><span>P=${p.prio} ${status}${active ? "" : ""}</span></div>`;
            })
            .join("");

    const tmuRows = hw.tmu.channels
      .map(
        (c) =>
          `<div class="dbg-hw-row mono-inline${c.running ? " lit" : ""}"><span>TMU${c.id} ${c.running ? "RUN" : "OFF"}</span><span>CNT=${hex(c.tcnt)} COR=${hex(c.tcor)} ${c.unf ? "UNF" : ""}${c.irq_en ? " IE" : ""}</span></div>`,
      )
      .join("");

    const etmuActive = hw.etmu.filter((c) => c.running || (c.tcr & 3) !== 0);
    const etmuRows =
      etmuActive.length === 0
        ? `<div class="dbg-empty">All 6 ETMU channels idle</div>`
        : etmuActive
            .map(
              (c) =>
                `<div class="dbg-hw-row mono-inline${c.running ? " lit" : ""}"><span>ETMU${c.id} ${c.running ? "RUN" : "OFF"}</span><span>CNT=${hex(c.tcnt)} COR=${hex(c.tcor)} TCR=${hex(c.tcr, 2)}</span></div>`,
            )
            .join("");

    const cmtActive = hw.cmt.channels.filter((c) => c.running || c.cmcnt !== 0);
    const cmtRows =
      cmtActive.length === 0
        ? `<div class="dbg-empty">All 6 CMT channels idle${hw.cmt.gated ? " (clock gated)" : ""}</div>`
        : cmtActive
            .map(
              (c) =>
                `<div class="dbg-hw-row mono-inline${c.running && !hw.cmt.gated ? " lit" : ""}"><span>CMT${c.id} ${c.running ? "RUN" : "OFF"}</span><span>CNT=${hex(c.cmcnt)} COR=${hex(c.cmcor)} CSR=${hex(c.cmcsr, 4)}</span></div>`,
            )
            .join("");

    const pressedCoords: string[] = [];
    for (let word = 0; word < 6; word++) {
      const w = hw.keysc.data[word] ?? 0;
      if (w === 0) continue;
      for (let bit = 0; bit < 16; bit++) {
        if ((w & (1 << bit)) !== 0) {
          const row = word * 2 + (bit >= 8 ? 1 : 0);
          const col = bit & 7;
          pressedCoords.push(`(${row},${col})`);
        }
      }
    }

    const utlbRows =
      hw.mmu.utlb.length === 0
        ? `<div class="dbg-empty">No valid UTLB entries</div>`
        : hw.mmu.utlb
            .map((e) => {
              const prLabel = ["KR", "KRW", "UR", "URW"][e.pr & 3];
              const flags = [
                e.shared ? "SH" : `A${e.asid}`,
                prLabel,
                e.c ? (e.wt ? "WT" : "CB") : "NC",
                e.dirty ? "D" : "",
              ]
                .filter(Boolean)
                .join(" ");
              return `<div class="dbg-hw-row mono-inline"><span>#${String(e.idx).padStart(2, "0")} ${hex(e.vpn)}→${hex(e.ppn)}</span><span>${e.size_kb}K ${flags}</span></div>`;
            })
            .join("");

    const oce = (hw.mmu.ccr & 1) !== 0;
    const ice = (hw.mmu.ccr & (1 << 8)) !== 0;

    this.hwBodyEl.innerHTML = `
      <div class="dbg-section">
        <h3>INTC · Interrupts</h3>
        <div class="dbg-kv-grid mono-inline">
          <span>IMASK=${hw.intc.imask} BL=${hw.intc.bl ? 1 : 0}</span>
          <span>INTEVT=0x${hex(hw.intc.intevt, 3)}</span>
          <span>EXPEVT=0x${hex(hw.intc.expevt, 3)}</span>
          <span>REQ/MSK=${hex(hw.intc.intreq00, 2)}/${hex(hw.intc.intmsk00, 2)}</span>
        </div>
        <div class="dbg-hw-box">${pendingHtml}</div>
      </div>

      <div class="dbg-section">
        <h3>CPG &amp; Timers</h3>
        <div class="dbg-kv-grid mono-inline">
          <span>Iφ ${(hw.cpg.cpu_hz / 1_000_000).toFixed(2)} MHz</span>
          <span>Pφ ${(hw.cpg.pphi_hz / 1_000_000).toFixed(2)} MHz</span>
          <span>FRQCR ${hex(hw.cpg.frqcr)}</span>
          <span>MSTP0/2 ${hex(hw.cpg.mstpcr0)}/${hex(hw.cpg.mstpcr2)}</span>
        </div>
        <div class="dbg-hw-box">${tmuRows}${etmuRows}${cmtRows}</div>
      </div>

      <div class="dbg-section">
        <h3>LCD &amp; KEYSC</h3>
        <div class="dbg-kv-grid mono-inline">
          <span>LCD ${hw.lcd.on ? "ON" : "OFF"} · BL ${hw.lcd.backlight ? "ON" : "OFF"}</span>
          <span>Contrast ${hw.lcd.contrast} · Z=${hw.lcd.start_line}</span>
          <span>Cursor (${hw.lcd.row}, ${hw.lcd.col}) · R${hw.lcd.reg_sel}</span>
          <span>KIUINT ${hex(hw.keysc.kiuintreg, 4)}${hw.keysc.irq_pending ? " IRQ" : ""}</span>
        </div>
        <div class="dbg-hw-box mono-inline">
          <div class="dbg-hw-row"><span>Pressed</span><span>${pressedCoords.length ? pressedCoords.join(" ") : "(none)"}</span></div>
          <div class="dbg-hw-row"><span>KIUDATA</span><span>${hw.keysc.data.map((w) => hex(w, 4)).join(" ")}</span></div>
        </div>
      </div>

      <div class="dbg-section">
        <h3>MMU &amp; Cache (${hw.mmu.utlb.length} valid UTLB)</h3>
        <div class="dbg-kv-grid mono-inline">
          <span>MMU ${hw.mmu.enabled ? "ON" : "OFF"} · ASID=${hw.mmu.asid}</span>
          <span>URC=${hw.mmu.urc} URB=${hw.mmu.urb}${hw.mmu.single_vm ? " SV" : ""}</span>
          <span>OCache ${oce ? "ON" : "OFF"} · ICache ${ice ? "ON" : "OFF"}</span>
          <span>CCR=0x${hex(hw.mmu.ccr, 4)}</span>
        </div>
        <div class="dbg-hw-box">${utlbRows}</div>
      </div>
    `;
  }

  private renderMmioTab(all: MmioRow[]) {
    const rows = all.filter((r) => {
      if (this.mmioFilter === "writes") return r.is_write;
      if (this.mmioFilter === "reads") return !r.is_write;
      return true;
    });

    if (rows.length === 0) {
      this.mmioBodyEl.innerHTML = `<div class="dbg-empty">(no unhandled MMIO accesses)</div>`;
      return;
    }

    this.mmioBodyEl.innerHTML = rows
      .slice()
      .reverse()
      .map((r) => {
        const rw = r.is_write ? "W" : "R";
        const val = hex(r.value, r.size * 2);
        const cnt = r.count > 1 ? `<span class="dbg-tag">×${r.count}</span>` : "";
        const pcSym = !this.symbols.isEmpty ? this.symbols.formatAddr(r.pc) : null;
        return `
          <div class="dbg-mmio-row mono-inline">
            <span class="dbg-tag ${r.is_write ? "warn" : "accent"}">${rw}${r.size * 8}</span>
            <span class="dbg-maddr">0x${hex(r.addr)}</span>
            <span class="dbg-mmio-val">= 0x${val}</span>
            <button class="dbg-link-addr" data-disasm-jump="${r.pc}" title="View PC in Disassembly${pcSym ? ` (${escapeHtml(pcSym)})` : ""}" type="button">@${hex(r.pc)}${pcSym ? ` ${escapeHtml(pcSym)}` : ""}</button>
            ${cnt}
          </div>
        `;
      })
      .join("");
  }
}
