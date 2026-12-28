/**
 * Typed main-thread async RPC client for the dedicated emulator Web Worker.
 *
 * Caches the latest `EmuFrameEvent` synchronously for lightweight UI queries,
 * sends keypad presses via fire-and-forget messages, and exposes async wrappers
 * matching every `Emulator` WASM method, static WASM helper, Rewind control,
 * and off-thread GIF encoding.
 */

import type { CapturedGifFrame } from "./gif";
import type {
  MacroPlaybackStatus,
  RecordedKeyEvent,
  ScheduledMacroEvent,
} from "./macro-engine";
import type { RewindEntryMeta, RewindStatus } from "./rewind";

export type { RewindEntryMeta, RewindStatus } from "./rewind";

export type SpeedMode = 1 | 2 | 4 | "max";

export interface EmuFrameEvent {
  readonly framebuffer: Uint8Array;
  readonly lcdDirty: boolean;
  readonly lcdOn: boolean;
  readonly backlightOn: boolean;
  readonly lcdContrast: number;
  readonly cycles: number;
  readonly cpuHz: number;
  readonly paused: boolean;
  readonly speedMode: SpeedMode;
  readonly usingTestRom: boolean;
  readonly hleMode: boolean;
  readonly usbVbus: boolean;
  readonly flashDirty: boolean;
  readonly stopReason: string;
  readonly scifTx: Uint8Array;
  readonly rewindCount: number;
  readonly rewindCapacity: number;
  readonly forced: boolean;
}

export interface RewindActionResult {
  readonly restored: boolean;
  readonly entry: RewindEntryMeta | null;
  readonly status: RewindStatus;
}

export interface WorkerRpcRequest {
  readonly id: number;
  readonly method: string;
  readonly args: readonly unknown[];
}

export type WorkerIncomingMessage =
  | WorkerRpcRequest
  | { readonly type: "key"; readonly row: number; readonly col: number; readonly pressed: boolean }
  | { readonly type: "clearKeys" };

export type WorkerOutgoingMessage =
  | { readonly type: "reply"; readonly id: number; readonly ok: true; readonly result: unknown }
  | { readonly type: "reply"; readonly id: number; readonly ok: false; readonly error: string }
  | { readonly type: "frame"; readonly frame: EmuFrameEvent }
  | { readonly type: "macroStatus"; readonly status: MacroPlaybackStatus };

interface PendingRpc {
  resolve: (value: unknown) => void;
  reject: (reason: Error) => void;
}

export class EmuClient {
  private readonly worker: Worker;
  private readonly pending = new Map<number, PendingRpc>();
  private readonly frameListeners = new Set<(frame: EmuFrameEvent) => void>();
  private readonly macroStatusListeners = new Set<(status: MacroPlaybackStatus) => void>();
  private nextRpcId = 1;
  private _lastFrame: EmuFrameEvent | null = null;
  private disposed = false;

  private constructor(worker: Worker) {
    this.worker = worker;

    this.worker.onmessage = (ev: MessageEvent<WorkerOutgoingMessage>) => {
      const msg = ev.data;
      if (!msg || typeof msg !== "object") return;

      if (msg.type === "frame") {
        this._lastFrame = msg.frame;
        for (const listener of this.frameListeners) {
          listener(msg.frame);
        }
        return;
      }

      if (msg.type === "macroStatus") {
        for (const listener of this.macroStatusListeners) {
          listener(msg.status);
        }
        return;
      }

      if (msg.type === "reply") {
        const entry = this.pending.get(msg.id);
        if (!entry) return;
        this.pending.delete(msg.id);
        if (msg.ok) {
          entry.resolve(msg.result);
        } else {
          entry.reject(new Error(msg.error));
        }
      }
    };

    this.worker.onerror = (ev: ErrorEvent) => {
      const err = new Error(ev.message || "Emulator worker error");
      for (const entry of this.pending.values()) {
        entry.reject(err);
      }
      this.pending.clear();
    };

    this.worker.onmessageerror = () => {
      const err = new Error("Emulator worker message deserialization failed");
      for (const entry of this.pending.values()) {
        entry.reject(err);
      }
      this.pending.clear();
    };
  }

  /**
   * Spawns the dedicated emulator Web Worker, initializes WASM inside it,
   * and resolves once the initial frame snapshot is cached.
   */
  static async create(): Promise<EmuClient> {
    const worker = new Worker(new URL("./emu-worker.ts", import.meta.url), {
      type: "module",
    });
    const client = new EmuClient(worker);
    try {
      await client.call<void>("init", []);
      return client;
    } catch (err) {
      client.dispose();
      throw err;
    }
  }

  get lastFrame(): EmuFrameEvent | null {
    return this._lastFrame;
  }

  isUsingTestRom(): boolean {
    return this._lastFrame?.usingTestRom ?? true;
  }

  isHleMode(): boolean {
    return this._lastFrame?.hleMode ?? false;
  }

  isLcdOn(): boolean {
    return this._lastFrame?.lcdOn ?? false;
  }

  isBacklightOn(): boolean {
    return this._lastFrame?.backlightOn ?? false;
  }

  lcdContrast(): number {
    return this._lastFrame?.lcdContrast ?? 16;
  }

  isPaused(): boolean {
    return this._lastFrame?.paused ?? false;
  }

  getSpeedMode(): SpeedMode {
    return this._lastFrame?.speedMode ?? 1;
  }

  isUsbVbus(): boolean {
    return this._lastFrame?.usbVbus ?? false;
  }

  getRewindCount(): number {
    return this._lastFrame?.rewindCount ?? 0;
  }

  getRewindCapacity(): number {
    return this._lastFrame?.rewindCapacity ?? 60;
  }

  onFrame(listener: (frame: EmuFrameEvent) => void): () => void {
    this.frameListeners.add(listener);
    return () => {
      this.frameListeners.delete(listener);
    };
  }

  onMacroStatus(listener: (status: MacroPlaybackStatus) => void): () => void {
    this.macroStatusListeners.add(listener);
    return () => {
      this.macroStatusListeners.delete(listener);
    };
  }

  macroStart(
    events: ScheduledMacroEvent[],
    totalSteps: number,
    loop: boolean,
    loopPauseCycles: number,
  ): Promise<void> {
    return this.call("macroStart", [events, totalSteps, loop, loopPauseCycles]);
  }

  macroStop(): Promise<void> {
    return this.call("macroStop", []);
  }

  macroRecordStart(): Promise<void> {
    return this.call("macroRecordStart", []);
  }

  macroRecordStop(): Promise<{ events: RecordedKeyEvent[]; cpuHz: number }> {
    return this.call("macroRecordStop", []);
  }

  // ---- Fire-and-forget hot input path ----

  setKey(row: number, col: number, pressed: boolean): void {
    if (this.disposed) return;
    const msg: WorkerIncomingMessage = { type: "key", row, col, pressed };
    this.worker.postMessage(msg);
  }

  clearKeys(): void {
    if (this.disposed) return;
    const msg: WorkerIncomingMessage = { type: "clearKeys" };
    this.worker.postMessage(msg);
  }

  // ---- Worker control & Rewind ----

  setPaused(paused: boolean): Promise<void> {
    return this.call("setPaused", [paused]);
  }

  setSpeedMode(mode: SpeedMode): Promise<void> {
    return this.call("setSpeedMode", [mode]);
  }

  setDebugRunActive(active: boolean): Promise<void> {
    return this.call("setDebugRunActive", [active]);
  }

  setRewindEnabled(enabled: boolean, intervalMs?: number): Promise<void> {
    return intervalMs === undefined
      ? this.call("setRewindEnabled", [enabled])
      : this.call("setRewindEnabled", [enabled, intervalMs]);
  }

  rewindBack(steps = 1): Promise<RewindActionResult> {
    return this.call("rewindBack", [steps]);
  }

  rewindJump(index: number): Promise<RewindActionResult> {
    return this.call("rewindJump", [index]);
  }

  rewindStatus(): Promise<RewindStatus> {
    return this.call("rewindStatus", []);
  }

  rewindClear(): Promise<RewindStatus> {
    return this.call("rewindClear", []);
  }

  rewindPush(label = "manual", force = true): Promise<RewindStatus> {
    return this.call("rewindPush", [label, force]);
  }

  forceFrame(): Promise<void> {
    return this.call("forceFrame", []);
  }

  encodeGif(
    frames: readonly CapturedGifFrame[],
    endTimeMs: number,
    scale?: number,
  ): Promise<Uint8Array> {
    return scale === undefined
      ? this.call("encodeGif", [frames, endTimeMs])
      : this.call("encodeGif", [frames, endTimeMs, scale]);
  }

  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    const err = new Error("Emulator worker disposed");
    for (const entry of this.pending.values()) {
      entry.reject(err);
    }
    this.pending.clear();
    this.frameListeners.clear();
    this.macroStatusListeners.clear();
    this.worker.terminate();
  }

  // ---- Emulator lifecycle & memory ----

  load_rom(data: Uint8Array | number[]): Promise<void> {
    return this.call("load_rom", [data]);
  }

  load_test_rom(): Promise<void> {
    return this.call("load_test_rom", []);
  }

  load_g1a(data: Uint8Array | number[]): Promise<string> {
    return this.call("load_g1a", [data]);
  }

  reset(): Promise<void> {
    return this.call("reset", []);
  }

  export_state(): Promise<Uint8Array> {
    return this.call("export_state", []);
  }

  import_state(data: Uint8Array | number[]): Promise<boolean> {
    return this.call("import_state", [data]);
  }

  export_flash(): Promise<Uint8Array> {
    return this.call("export_flash", []);
  }

  export_ram(): Promise<Uint8Array> {
    return this.call("export_ram", []);
  }

  import_ram(data: Uint8Array | number[]): Promise<void> {
    return this.call("import_ram", [data]);
  }

  // ---- Storage flash (`fls0`) & add-in / G1M launchers ----

  fls0_list_json(): Promise<string> {
    return this.call("fls0_list_json", []);
  }

  fls0_write_file(name: string, data: Uint8Array | number[]): Promise<string> {
    return this.call("fls0_write_file", [name, data]);
  }

  fls0_read_file(name: string): Promise<Uint8Array> {
    return this.call("fls0_read_file", [name]);
  }

  fls0_delete_file(name: string): Promise<boolean> {
    return this.call("fls0_delete_file", [name]);
  }

  fls0_optimize(): Promise<void> {
    return this.call("fls0_optimize", []);
  }

  boot_to_idle(max_frames: number): Promise<boolean> {
    return this.call("boot_to_idle", [max_frames]);
  }

  launch_fls0_addin(name: string): Promise<void> {
    return this.call("launch_fls0_addin", [name]);
  }

  import_fls0_g1m(name: string, open_prgm: boolean): Promise<void> {
    return this.call("import_fls0_g1m", [name, open_prgm]);
  }

  // ---- Serial link (SCIF0), RTC, USB & Main Memory ----

  scif_drain_tx(): Promise<Uint8Array> {
    return this.call("scif_drain_tx", []);
  }

  scif_inject_rx(bytes: Uint8Array | number[]): Promise<void> {
    return this.call("scif_inject_rx", [bytes]);
  }

  set_rtc_datetime(
    year: number,
    month: number,
    day: number,
    weekday: number,
    hour: number,
    min: number,
    sec: number,
  ): Promise<void> {
    return this.call("set_rtc_datetime", [year, month, day, weekday, hour, min, sec]);
  }

  set_usb_vbus(connected: boolean): Promise<void> {
    return this.call("set_usb_vbus", [connected]);
  }

  is_usb_vbus(): Promise<boolean> {
    return this.call("is_usb_vbus", []);
  }

  usb_enumerate_json(): Promise<string> {
    return this.call("usb_enumerate_json", []);
  }

  usb_p7_device_info_json(): Promise<string> {
    return this.call("usb_p7_device_info_json", []);
  }

  usb_p7_send_file(
    storage: string,
    filename: string,
    data: Uint8Array | number[],
  ): Promise<string> {
    return this.call("usb_p7_send_file", [storage, filename, data]);
  }

  usb_msc_info_json(): Promise<string> {
    return this.call("usb_msc_info_json", []);
  }

  usb_msc_read_sectors(lba: number, count: number): Promise<Uint8Array> {
    return this.call("usb_msc_read_sectors", [lba, count]);
  }

  usb_msc_write_sectors(lba: number, data: Uint8Array | number[]): Promise<void> {
    return this.call("usb_msc_write_sectors", [lba, data]);
  }

  mainmem_list_json(): Promise<string> {
    return this.call("mainmem_list_json", []);
  }

  mainmem_export_item_g1m(dir: string, name: string): Promise<Uint8Array> {
    return this.call("mainmem_export_item_g1m", [dir, name]);
  }

  mainmem_export_all_g1m(): Promise<Uint8Array> {
    return this.call("mainmem_export_all_g1m", []);
  }

  // ---- Debugger & Profiler ----

  debug_cpu_json(): Promise<string> {
    return this.call("debug_cpu_json", []);
  }

  debug_disasm_json(center: number, before: number, after: number): Promise<string> {
    return this.call("debug_disasm_json", [center, before, after]);
  }

  debug_memory_json(addr: number, len: number): Promise<string> {
    return this.call("debug_memory_json", [addr, len]);
  }

  debug_hardware_json(): Promise<string> {
    return this.call("debug_hardware_json", []);
  }

  debug_breaks_json(): Promise<string> {
    return this.call("debug_breaks_json", []);
  }

  debug_trace_json(): Promise<string> {
    return this.call("debug_trace_json", []);
  }

  debug_mmio_json(): Promise<string> {
    return this.call("debug_mmio_json", []);
  }

  step_instruction_debug(): Promise<string> {
    return this.call("step_instruction_debug", []);
  }

  step_over(max_cycles: number): Promise<string> {
    return this.call("step_over", [max_cycles]);
  }

  step_out(max_cycles: number): Promise<string> {
    return this.call("step_out", [max_cycles]);
  }

  run_to(addr: number, max_cycles: number): Promise<string> {
    return this.call("run_to", [addr, max_cycles]);
  }

  step_frame(max_cycles: number): Promise<string> {
    return this.call("step_frame", [max_cycles]);
  }

  poke_memory(addr: number, value: number): Promise<boolean> {
    return this.call("poke_memory", [addr, value]);
  }

  set_register(name: string, value: number): Promise<boolean> {
    return this.call("set_register", [name, value]);
  }

  toggle_breakpoint(addr: number): Promise<boolean> {
    return this.call("toggle_breakpoint", [addr]);
  }

  add_breakpoint(addr: number): Promise<void> {
    return this.call("add_breakpoint", [addr]);
  }

  remove_breakpoint(addr: number): Promise<void> {
    return this.call("remove_breakpoint", [addr]);
  }

  clear_breakpoints(): Promise<void> {
    return this.call("clear_breakpoints", []);
  }

  add_watchpoint(
    addr: number,
    len: number,
    on_read: boolean,
    on_write: boolean,
  ): Promise<void> {
    return this.call("add_watchpoint", [addr, len, on_read, on_write]);
  }

  remove_watchpoint(index: number): Promise<void> {
    return this.call("remove_watchpoint", [index]);
  }

  clear_watchpoints(): Promise<void> {
    return this.call("clear_watchpoints", []);
  }

  set_break_flags(
    illegal: boolean,
    exception: boolean,
    interrupt: boolean,
    syscall: boolean,
  ): Promise<void> {
    return this.call("set_break_flags", [illegal, exception, interrupt, syscall]);
  }

  set_trace_enabled(enabled: boolean): Promise<void> {
    return this.call("set_trace_enabled", [enabled]);
  }

  clear_trace(): Promise<void> {
    return this.call("clear_trace", []);
  }

  clear_mmio_log(): Promise<void> {
    return this.call("clear_mmio_log", []);
  }

  set_profiler_enabled(enabled: boolean): Promise<void> {
    return this.call("set_profiler_enabled", [enabled]);
  }

  is_profiler_enabled(): Promise<boolean> {
    return this.call("is_profiler_enabled", []);
  }

  reset_profiler(): Promise<void> {
    return this.call("reset_profiler", []);
  }

  profiler_snapshot_json(top_n: number): Promise<string> {
    return this.call("profiler_snapshot_json", [top_n]);
  }

  // ---- Direct state / register / display queries ----

  framebuffer(): Promise<Uint8Array> {
    return this.call("framebuffer", []);
  }

  set_key(row: number, col: number, pressed: boolean): Promise<void> {
    return this.call("set_key", [row, col, pressed]);
  }

  clear_keys(): Promise<void> {
    return this.call("clear_keys", []);
  }

  cpu_hz(): Promise<number> {
    return this.call("cpu_hz", []);
  }

  cycles(): Promise<number> {
    return this.call("cycles", []);
  }

  disassemble(addr: number, count: number): Promise<string> {
    return this.call("disassemble", [addr, count]);
  }

  gbr(): Promise<number> {
    return this.call("gbr", []);
  }

  hle_unhandled_syscalls_json(): Promise<string> {
    return this.call("hle_unhandled_syscalls_json", []);
  }

  is_backlight_on(): Promise<boolean> {
    return this.call("is_backlight_on", []);
  }

  is_hle_mode(): Promise<boolean> {
    return this.call("is_hle_mode", []);
  }

  is_lcd_on(): Promise<boolean> {
    return this.call("is_lcd_on", []);
  }

  is_using_test_rom(): Promise<boolean> {
    return this.call("is_using_test_rom", []);
  }

  last_illegal(): Promise<string> {
    return this.call("last_illegal", []);
  }

  lcd_contrast(): Promise<number> {
    return this.call("lcd_contrast", []);
  }

  mmio_log(): Promise<string> {
    return this.call("mmio_log", []);
  }

  pc(): Promise<number> {
    return this.call("pc", []);
  }

  peek_memory(addr: number, len: number): Promise<Uint8Array> {
    return this.call("peek_memory", [addr, len]);
  }

  pr(): Promise<number> {
    return this.call("pr", []);
  }

  registers(): Promise<Uint32Array> {
    return this.call("registers", []);
  }

  sr(): Promise<number> {
    return this.call("sr", []);
  }

  step_cycles(cycles: number): Promise<number> {
    return this.call("step_cycles", [cycles]);
  }

  step_cycles_debug(cycles: number): Promise<string> {
    return this.call("step_cycles_debug", [cycles]);
  }

  step_instruction(): Promise<number> {
    return this.call("step_instruction", []);
  }

  take_flash_dirty(): Promise<boolean> {
    return this.call("take_flash_dirty", []);
  }

  take_lcd_dirty(): Promise<boolean> {
    return this.call("take_lcd_dirty", []);
  }

  vbr(): Promise<number> {
    return this.call("vbr", []);
  }

  // ---- Static WASM helpers ----

  rom_dumper_stub(): Promise<Uint8Array> {
    return this.call("rom_dumper_stub", []);
  }

  rom_dumper_load_addr(): Promise<number> {
    return this.call("rom_dumper_load_addr", []);
  }

  rom_dumper_flash_size(): Promise<number> {
    return this.call("rom_dumper_flash_size", []);
  }

  g1m_list_programs_json(g1m: Uint8Array | number[]): Promise<string> {
    return this.call("g1m_list_programs_json", [g1m]);
  }

  g1m_extract_program(g1m: Uint8Array | number[], prog_name: string): Promise<string> {
    return this.call("g1m_extract_program", [g1m, prog_name]);
  }

  g1m_build_program(prog_name: string, source: string): Promise<Uint8Array> {
    return this.call("g1m_build_program", [prog_name, source]);
  }

  g1m_replace_program(
    g1m: Uint8Array | number[],
    prog_name: string,
    source: string,
  ): Promise<Uint8Array> {
    return this.call("g1m_replace_program", [g1m, prog_name, source]);
  }

  private call<T>(method: string, args: readonly unknown[]): Promise<T> {
    if (this.disposed) {
      return Promise.reject(new Error("Emulator worker disposed"));
    }
    const id = this.nextRpcId++;
    return new Promise<T>((resolve, reject) => {
      this.pending.set(id, {
        resolve: (value: unknown) => resolve(value as T),
        reject,
      });
      const req: WorkerRpcRequest = { id, method, args };
      this.worker.postMessage(req);
    });
  }
}
