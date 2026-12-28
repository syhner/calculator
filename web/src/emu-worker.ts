/**
 * Dedicated module Web Worker owning the SH7305 WASM `Emulator` instance,
 * the execution loop, the rolling Time-Travel / Rewind savestate ring buffer,
 * and off-thread GIF89a encoding.
 */

import initWasm, {
  Emulator,
  g1m_build_program,
  g1m_extract_program,
  g1m_list_programs_json,
  g1m_replace_program,
  rom_dumper_flash_size,
  rom_dumper_load_addr,
  rom_dumper_stub,
} from "./wasm/calculator_wasm";
import { encodeGif, type CapturedGifFrame } from "./gif";
import {
  MacroRunner,
  type MacroPlaybackStatus,
  type RecordedKeyEvent,
  type ScheduledMacroEvent,
} from "./macro-engine";
import { DisplayChangeTracker, RewindBuffer } from "./rewind";
import type {
  EmuFrameEvent,
  RewindActionResult,
  SpeedMode,
  WorkerIncomingMessage,
  WorkerOutgoingMessage,
  WorkerRpcRequest,
} from "./emu-client";

interface WorkerScope {
  onmessage: ((ev: MessageEvent<WorkerIncomingMessage>) => void) | null;
  postMessage(message: WorkerOutgoingMessage, transfer?: Transferable[]): void;
}

const workerSelf = globalThis as unknown as WorkerScope;

const TARGET_FRAME_MS = 1000 / 60;
const MAX_DT_MS = 50;
const MAX_SPEED_BUDGET_MS = 12;
const MAX_SPEED_FRAME_INTERVAL_MS = 16;
const DEFAULT_REWIND_CAPACITY = 60;
const DEFAULT_REWIND_INTERVAL_MS = 1000;
const MIN_REWIND_INTERVAL_MS = 50;
// Extra frames posted after LCD stops changing so 4-frame grayscale history settles to crisp
const GRAYSCALE_SETTLE_FRAMES = 4;

const rewindBuffer = new RewindBuffer(DEFAULT_REWIND_CAPACITY);
const displayTracker = new DisplayChangeTracker();
const heldKeys = new Set<number>();

let emu: Emulator | null = null;
let paused = false;
let speedMode: SpeedMode = 1;
let debugRunActive = false;
let rewindEnabled = true;
let rewindIntervalMs = DEFAULT_REWIND_INTERVAL_MS;
let macroRunner: MacroRunner | null = null;
let lastPostedMacroStep = -1;
let lastPostedMacroIter = -1;
let macroRecording = false;
let recordedMacroEvents: RecordedKeyEvent[] = [];

let loopTimer: ReturnType<typeof setTimeout> | null = null;
let lastTickMs = 0;
let lastFramePostMs = 0;
let lastAutoRewindMs = 0;
let settleFrames = 0;

let pendingLcdDirty = false;
let pendingFlashDirty = false;
let pendingScifTx: Uint8Array = new Uint8Array(0);

let lastPostedLcdOn = false;
let lastPostedBacklightOn = false;
let lastPostedContrast = -1;
let lastPostedUsbVbus = false;
let lastPostedRewindCount = -1;
let lastPostedPaused = false;
let lastPostedSpeedMode: SpeedMode = 1;

function requireEmu(): Emulator {
  if (!emu) {
    throw new Error("Emulator not initialized");
  }
  return emu;
}

function asNum(v: unknown): number {
  return Number(v);
}

function asStr(v: unknown): string {
  return String(v);
}

function asBool(v: unknown): boolean {
  return Boolean(v);
}

function asBytes(v: unknown): Uint8Array | number[] {
  if (v instanceof Uint8Array) return v;
  if (Array.isArray(v)) return v as number[];
  if (v instanceof ArrayBuffer) return new Uint8Array(v);
  if (ArrayBuffer.isView(v)) {
    return new Uint8Array(v.buffer, v.byteOffset, v.byteLength);
  }
  throw new Error("Expected byte array argument");
}

function asSpeedMode(v: unknown): SpeedMode {
  if (v === 1 || v === 2 || v === 4 || v === "max") {
    return v;
  }
  throw new Error(`Invalid speed mode: ${String(v)}`);
}

function asGifFrames(v: unknown): readonly CapturedGifFrame[] {
  if (!Array.isArray(v)) {
    throw new Error("Expected array of CapturedGifFrame");
  }
  return v as readonly CapturedGifFrame[];
}

function formatError(err: unknown): string {
  if (err instanceof Error) return err.message;
  return String(err);
}

function isOwnedBuffer(view: ArrayBufferView): boolean {
  return (
    view.buffer instanceof ArrayBuffer &&
    view.byteLength > 0 &&
    view.byteOffset === 0 &&
    view.byteLength === view.buffer.byteLength
  );
}

function extractResultTransferables(value: unknown): Transferable[] {
  if (
    (value instanceof Uint8Array || value instanceof Uint32Array) &&
    isOwnedBuffer(value) &&
    value.buffer instanceof ArrayBuffer
  ) {
    return [value.buffer];
  }
  return [];
}

function appendBytes(a: Uint8Array, b: Uint8Array): Uint8Array {
  if (a.byteLength === 0) return b;
  if (b.byteLength === 0) return a;
  const merged = new Uint8Array(a.byteLength + b.byteLength);
  merged.set(a, 0);
  merged.set(b, a.byteLength);
  return merged;
}

function drainPendingScifTx(instance: Emulator): Uint8Array {
  const fresh = instance.scif_drain_tx();
  const combined = appendBytes(pendingScifTx, fresh);
  pendingScifTx = new Uint8Array(0);
  return combined;
}

function collectPendingSignals(instance: Emulator): boolean {
  const lcdDirty = instance.take_lcd_dirty();
  if (lcdDirty) {
    pendingLcdDirty = true;
    settleFrames = GRAYSCALE_SETTLE_FRAMES;
  }
  if (instance.take_flash_dirty()) {
    pendingFlashDirty = true;
  }
  const tx = instance.scif_drain_tx();
  if (tx.byteLength > 0) {
    pendingScifTx = appendBytes(pendingScifTx, tx);
  }
  return lcdDirty;
}

function hasMetaChanged(instance: Emulator): boolean {
  return (
    instance.is_lcd_on() !== lastPostedLcdOn ||
    instance.is_backlight_on() !== lastPostedBacklightOn ||
    instance.lcd_contrast() !== lastPostedContrast ||
    instance.is_usb_vbus() !== lastPostedUsbVbus ||
    rewindBuffer.size() !== lastPostedRewindCount ||
    paused !== lastPostedPaused ||
    speedMode !== lastPostedSpeedMode
  );
}

function postFrame(forced: boolean, stopReason = ""): void {
  const instance = requireEmu();
  collectPendingSignals(instance);

  const lcdDirty = pendingLcdDirty;
  const flashDirty = pendingFlashDirty;
  const scifTx = pendingScifTx;
  pendingLcdDirty = false;
  pendingFlashDirty = false;
  pendingScifTx = new Uint8Array(0);

  if (!lcdDirty && settleFrames > 0) {
    settleFrames--;
  }

  const fb = instance.framebuffer();
  const lcdOn = instance.is_lcd_on();
  const backlightOn = instance.is_backlight_on();
  const lcdContrast = instance.lcd_contrast();
  const usbVbus = instance.is_usb_vbus();
  const rewindCount = rewindBuffer.size();

  lastPostedLcdOn = lcdOn;
  lastPostedBacklightOn = backlightOn;
  lastPostedContrast = lcdContrast;
  lastPostedUsbVbus = usbVbus;
  lastPostedRewindCount = rewindCount;
  lastPostedPaused = paused;
  lastPostedSpeedMode = speedMode;
  lastFramePostMs = performance.now();

  const frame: EmuFrameEvent = {
    framebuffer: fb,
    lcdDirty,
    lcdOn,
    backlightOn,
    lcdContrast,
    cycles: instance.cycles(),
    cpuHz: instance.cpu_hz(),
    paused,
    speedMode,
    usingTestRom: instance.is_using_test_rom(),
    hleMode: instance.is_hle_mode(),
    usbVbus,
    flashDirty,
    stopReason,
    scifTx,
    rewindCount,
    rewindCapacity: rewindBuffer.capacity(),
    forced,
  };

  const transfer: Transferable[] = [];
  if (isOwnedBuffer(fb) && fb.buffer instanceof ArrayBuffer) {
    transfer.push(fb.buffer);
  }
  if (isOwnedBuffer(scifTx) && scifTx.buffer instanceof ArrayBuffer) {
    transfer.push(scifTx.buffer);
  }

  workerSelf.postMessage({ type: "frame", frame }, transfer);
}

function syncDisplayTracker(instance: Emulator): void {
  displayTracker.reset(instance.framebuffer());
}

function postMacroStatus(status: MacroPlaybackStatus): void {
  workerSelf.postMessage({ type: "macroStatus", status });
}

function stopActiveMacro(instance: Emulator | null, done = false): void {
  if (!macroRunner) return;
  const st = macroRunner.status();
  macroRunner = null;
  lastPostedMacroStep = -1;
  lastPostedMacroIter = -1;
  if (instance) {
    heldKeys.clear();
    instance.clear_keys();
  }
  postMacroStatus({
    playing: false,
    stepIndex: st.stepIndex,
    totalSteps: st.totalSteps,
    iteration: st.iteration,
    done,
  });
}

function stepWithMacro(instance: Emulator, budgetCycles: number): string {
  let stopReason = "";
  const runSlice = (cycles: number): number => {
    const before = instance.cycles();
    if (debugRunActive) {
      stopReason = instance.step_cycles_debug(cycles);
      if (stopReason) {
        paused = true;
      }
    } else {
      instance.step_cycles(cycles);
    }
    return Math.max(0, instance.cycles() - before);
  };

  if (!macroRunner) {
    runSlice(budgetCycles);
    return stopReason;
  }

  macroRunner.advance(
    budgetCycles,
    runSlice,
    (row, col, pressed) => handleSetKey(instance, row, col, pressed, false),
    () => {
      heldKeys.clear();
      instance.clear_keys();
    },
    () => paused || stopReason !== "",
  );

  if (macroRunner.isFinished()) {
    const st = macroRunner.status();
    macroRunner = null;
    lastPostedMacroStep = -1;
    lastPostedMacroIter = -1;
    postMacroStatus(st);
  } else {
    const st = macroRunner.status();
    if (st.stepIndex !== lastPostedMacroStep || st.iteration !== lastPostedMacroIter) {
      lastPostedMacroStep = st.stepIndex;
      lastPostedMacroIter = st.iteration;
      postMacroStatus(st);
    }
  }
  return stopReason;
}

function resetRewindAfterLoad(instance: Emulator): void {
  stopActiveMacro(instance, false);
  heldKeys.clear();
  rewindBuffer.clear();
  rewindBuffer.push(instance.export_state(), instance.cycles(), "init", Date.now(), true);
  lastAutoRewindMs = performance.now();
  syncDisplayTracker(instance);
}

function pushStepSnapshot(instance: Emulator): void {
  rewindBuffer.push(instance.export_state(), instance.cycles(), "step", Date.now(), false);
  lastAutoRewindMs = performance.now();
  syncDisplayTracker(instance);
}

function maybePushDisplayRewind(instance: Emulator, lcdDirty: boolean, now: number): void {
  if (!lcdDirty) return;
  const novel = displayTracker.observe(instance.framebuffer());
  if (!rewindEnabled || paused) return;
  if (!novel) return;
  if (now - lastAutoRewindMs < rewindIntervalMs) return;
  lastAutoRewindMs = now;
  rewindBuffer.push(instance.export_state(), instance.cycles(), "display", Date.now(), false);
}

function handleClearKeys(instance: Emulator): void {
  if (macroRecording && heldKeys.size > 0) {
    const now = performance.now();
    const cycles = instance.cycles();
    for (const keyCode of heldKeys) {
      recordedMacroEvents.push({
        row: (keyCode >> 8) & 0xff,
        col: keyCode & 0xff,
        pressed: false,
        timeMs: now,
        cycles,
      });
    }
  }
  heldKeys.clear();
  instance.clear_keys();
}

function handleSetKey(
  instance: Emulator,
  row: number,
  col: number,
  pressed: boolean,
  recordable = true,
): void {
  if (recordable && macroRecording) {
    recordedMacroEvents.push({
      row,
      col,
      pressed,
      timeMs: performance.now(),
      cycles: instance.cycles(),
    });
  }
  const keyCode = ((row & 0xff) << 8) | (col & 0xff);
  const isKeyDown = pressed && !heldKeys.has(keyCode);
  if (isKeyDown && rewindEnabled) {
    rewindBuffer.push(instance.export_state(), instance.cycles(), "key", Date.now(), false);
    lastAutoRewindMs = performance.now();
    syncDisplayTracker(instance);
  }
  if (pressed) heldKeys.add(keyCode);
  else heldKeys.delete(keyCode);
  instance.set_key(row, col, pressed);
  if (isKeyDown && paused && hasMetaChanged(instance)) {
    postFrame(true);
  }
}

function stopLoop(): void {
  if (loopTimer !== null) {
    clearTimeout(loopTimer);
    loopTimer = null;
  }
}

function scheduleNextTick(delayMs: number): void {
  stopLoop();
  if (paused || !emu) return;
  loopTimer = setTimeout(runTick, delayMs);
}

function ensureLoopRunning(): void {
  if (paused || !emu || loopTimer !== null) return;
  lastTickMs = performance.now();
  scheduleNextTick(0);
}

function runTick(): void {
  loopTimer = null;
  if (paused || !emu) return;

  const instance = emu;
  const tickStart = performance.now();
  const dtMs =
    lastTickMs === 0 ? TARGET_FRAME_MS : Math.min(Math.max(tickStart - lastTickMs, 0), MAX_DT_MS);
  lastTickMs = tickStart;

  const keyHeld = heldKeys.size > 0;
  let stopReason = "";

  if (speedMode === "max" && (!keyHeld || macroRunner !== null)) {
    const deadline = tickStart + MAX_SPEED_BUDGET_MS;
    const chunkCycles = Math.max(10_000, Math.round(instance.cpu_hz() / 60));
    do {
      stopReason = stepWithMacro(instance, chunkCycles);
      if (stopReason) {
        break;
      }
    } while (!paused && performance.now() < deadline);

    const lcdDirty = collectPendingSignals(instance);
    const now = performance.now();
    maybePushDisplayRewind(instance, lcdDirty, now);

    const shouldPost =
      stopReason !== "" ||
      (now - lastFramePostMs >= MAX_SPEED_FRAME_INTERVAL_MS &&
        (pendingLcdDirty ||
          pendingFlashDirty ||
          pendingScifTx.byteLength > 0 ||
          settleFrames > 0 ||
          hasMetaChanged(instance)));

    if (shouldPost) {
      postFrame(false, stopReason);
    }

    if (!paused) {
      scheduleNextTick(0);
    }
    return;
  }

  const effectiveSpeed =
    speedMode === "max"
      ? 1
      : keyHeld && macroRunner === null && speedMode > 2
        ? 2
        : speedMode;
  const cycles = Math.max(1, Math.round(instance.cpu_hz() * (dtMs / 1000) * effectiveSpeed));

  stopReason = stepWithMacro(instance, cycles);

  const lcdDirty = collectPendingSignals(instance);
  const now = performance.now();
  maybePushDisplayRewind(instance, lcdDirty, now);

  if (
    pendingLcdDirty ||
    pendingFlashDirty ||
    pendingScifTx.byteLength > 0 ||
    stopReason !== "" ||
    settleFrames > 0 ||
    hasMetaChanged(instance)
  ) {
    postFrame(false, stopReason);
  }

  if (!paused) {
    const elapsed = performance.now() - tickStart;
    const delay = Math.max(1, Math.round(TARGET_FRAME_MS - elapsed));
    scheduleNextTick(delay);
  }
}

async function dispatchRpc(method: string, args: readonly unknown[]): Promise<unknown> {
  if (method === "init") {
    await initWasm();
    if (!emu) {
      emu = new Emulator();
      resetRewindAfterLoad(emu);
    }
    postFrame(true);
    ensureLoopRunning();
    return undefined;
  }

  // Off-thread GIF encoding and static WASM helpers (valid once WASM is initialized)
  switch (method) {
    case "encodeGif": {
      const frames = asGifFrames(args[0]);
      const endTimeMs = asNum(args[1]);
      return args.length >= 3 && args[2] !== undefined
        ? encodeGif(frames, endTimeMs, asNum(args[2]))
        : encodeGif(frames, endTimeMs);
    }
    case "rom_dumper_stub":
      return rom_dumper_stub();
    case "rom_dumper_load_addr":
      return rom_dumper_load_addr();
    case "rom_dumper_flash_size":
      return rom_dumper_flash_size();
    case "g1m_list_programs_json":
      return g1m_list_programs_json(asBytes(args[0]));
    case "g1m_extract_program":
      return g1m_extract_program(asBytes(args[0]), asStr(args[1]));
    case "g1m_build_program":
      return g1m_build_program(asStr(args[0]), asStr(args[1]));
    case "g1m_replace_program":
      return g1m_replace_program(asBytes(args[0]), asStr(args[1]), asStr(args[2]));
    default:
      break;
  }

  const instance = requireEmu();

  switch (method) {
    // ---- Worker control & Rewind ----
    case "setPaused": {
      const next = asBool(args[0]);
      paused = next;
      if (paused) {
        stopLoop();
      } else {
        lastTickMs = performance.now();
        ensureLoopRunning();
      }
      postFrame(true);
      return undefined;
    }
    case "setSpeedMode": {
      speedMode = asSpeedMode(args[0]);
      postFrame(true);
      return undefined;
    }
    case "setDebugRunActive": {
      debugRunActive = asBool(args[0]);
      return undefined;
    }
    case "setRewindEnabled": {
      const wasEnabled = rewindEnabled;
      rewindEnabled = asBool(args[0]);
      if (args.length >= 2 && args[1] !== undefined) {
        rewindIntervalMs = Math.max(MIN_REWIND_INTERVAL_MS, Math.floor(asNum(args[1])));
      }
      if (!wasEnabled && rewindEnabled) {
        lastAutoRewindMs = performance.now();
        syncDisplayTracker(instance);
      }
      return undefined;
    }
    case "rewindBack": {
      const steps = args.length >= 1 && args[0] !== undefined ? asNum(args[0]) : 1;
      if (rewindBuffer.size() === 0) {
        const res: RewindActionResult = {
          restored: false,
          entry: null,
          status: rewindBuffer.status(),
        };
        return res;
      }
      const latest = rewindBuffer.peekLatest();
      const extraSkip =
        latest !== null && latest.cycles === instance.cycles() && rewindBuffer.size() > 1 ? 1 : 0;
      const entry = rewindBuffer.rewindBy(Math.max(1, Math.floor(steps)) + extraSkip);
      const restored = entry !== null && instance.import_state(entry.state);
      lastAutoRewindMs = performance.now();
      syncDisplayTracker(instance);
      if (restored) {
        postFrame(true);
      }
      const res: RewindActionResult = {
        restored,
        entry:
          restored && entry
            ? {
                id: entry.id,
                index: rewindBuffer.size(),
                cycles: entry.cycles,
                timestampMs: entry.timestampMs,
                label: entry.label,
                bytes: entry.state.byteLength,
              }
            : null,
        status: rewindBuffer.status(),
      };
      return res;
    }
    case "rewindJump": {
      const index = asNum(args[0]);
      const entry = rewindBuffer.jumpTo(index);
      if (!entry) {
        const res: RewindActionResult = {
          restored: false,
          entry: null,
          status: rewindBuffer.status(),
        };
        return res;
      }
      const restored = instance.import_state(entry.state);
      lastAutoRewindMs = performance.now();
      syncDisplayTracker(instance);
      if (restored) {
        postFrame(true);
      }
      const res: RewindActionResult = {
        restored,
        entry: restored
          ? {
              id: entry.id,
              index,
              cycles: entry.cycles,
              timestampMs: entry.timestampMs,
              label: entry.label,
              bytes: entry.state.byteLength,
            }
          : null,
        status: rewindBuffer.status(),
      };
      return res;
    }
    case "rewindStatus":
      return rewindBuffer.status();
    case "rewindClear": {
      rewindBuffer.clear();
      lastAutoRewindMs = performance.now();
      syncDisplayTracker(instance);
      postFrame(true);
      return rewindBuffer.status();
    }
    case "rewindPush": {
      const label = args.length >= 1 && args[0] !== undefined ? asStr(args[0]) : "manual";
      const force = args.length >= 2 && args[1] !== undefined ? asBool(args[1]) : true;
      rewindBuffer.push(instance.export_state(), instance.cycles(), label, Date.now(), force);
      lastAutoRewindMs = performance.now();
      syncDisplayTracker(instance);
      postFrame(true);
      return rewindBuffer.status();
    }
    case "forceFrame": {
      postFrame(true);
      return undefined;
    }
    case "macroStart": {
      const events = args[0] as ScheduledMacroEvent[];
      const totalSteps = asNum(args[1]);
      const loop = asBool(args[2]);
      const loopPauseCycles = asNum(args[3]);
      macroRecording = false;
      recordedMacroEvents = [];
      macroRunner = new MacroRunner(events, totalSteps, loop, loopPauseCycles);
      lastPostedMacroStep = -1;
      lastPostedMacroIter = -1;
      if (paused) {
        paused = false;
        lastTickMs = performance.now();
        ensureLoopRunning();
      }
      postMacroStatus(macroRunner.status());
      return undefined;
    }
    case "macroStop": {
      stopActiveMacro(instance, false);
      return undefined;
    }
    case "macroRecordStart": {
      stopActiveMacro(instance, false);
      recordedMacroEvents = [];
      macroRecording = true;
      return undefined;
    }
    case "macroRecordStop": {
      macroRecording = false;
      const events = recordedMacroEvents;
      recordedMacroEvents = [];
      return { events, cpuHz: instance.cpu_hz() };
    }

    // ---- Emulator lifecycle & memory ----
    case "load_rom": {
      instance.load_rom(asBytes(args[0]));
      resetRewindAfterLoad(instance);
      postFrame(true);
      return undefined;
    }
    case "load_test_rom": {
      instance.load_test_rom();
      resetRewindAfterLoad(instance);
      postFrame(true);
      return undefined;
    }
    case "load_g1a": {
      const metaJson = instance.load_g1a(asBytes(args[0]));
      resetRewindAfterLoad(instance);
      postFrame(true);
      return metaJson;
    }
    case "reset": {
      instance.reset();
      resetRewindAfterLoad(instance);
      postFrame(true);
      return undefined;
    }
    case "export_state":
      return instance.export_state();
    case "import_state": {
      const ok = instance.import_state(asBytes(args[0]));
      if (ok) {
        lastAutoRewindMs = performance.now();
        syncDisplayTracker(instance);
        postFrame(true);
      }
      return ok;
    }
    case "export_flash":
      return instance.export_flash();
    case "export_ram":
      return instance.export_ram();
    case "import_ram": {
      instance.import_ram(asBytes(args[0]));
      postFrame(true);
      return undefined;
    }

    // ---- Storage flash (`fls0`) & add-in / G1M launchers ----
    case "fls0_list_json":
      return instance.fls0_list_json();
    case "fls0_write_file":
      return instance.fls0_write_file(asStr(args[0]), asBytes(args[1]));
    case "fls0_read_file":
      return instance.fls0_read_file(asStr(args[0]));
    case "fls0_delete_file":
      return instance.fls0_delete_file(asStr(args[0]));
    case "fls0_optimize": {
      instance.fls0_optimize();
      return undefined;
    }
    case "boot_to_idle": {
      const ok = instance.boot_to_idle(asNum(args[0]));
      postFrame(true);
      return ok;
    }
    case "launch_fls0_addin": {
      instance.launch_fls0_addin(asStr(args[0]));
      postFrame(true);
      return undefined;
    }
    case "import_fls0_g1m": {
      instance.import_fls0_g1m(asStr(args[0]), asBool(args[1]));
      postFrame(true);
      return undefined;
    }

    // ---- Serial link (SCIF0), RTC, USB & Main Memory ----
    case "scif_drain_tx":
      return drainPendingScifTx(instance);
    case "scif_inject_rx": {
      instance.scif_inject_rx(asBytes(args[0]));
      return undefined;
    }
    case "set_rtc_datetime": {
      instance.set_rtc_datetime(
        asNum(args[0]),
        asNum(args[1]),
        asNum(args[2]),
        asNum(args[3]),
        asNum(args[4]),
        asNum(args[5]),
        asNum(args[6]),
      );
      return undefined;
    }
    case "set_usb_vbus": {
      instance.set_usb_vbus(asBool(args[0]));
      postFrame(true);
      return undefined;
    }
    case "is_usb_vbus":
      return instance.is_usb_vbus();
    case "usb_enumerate_json":
      return instance.usb_enumerate_json();
    case "usb_p7_device_info_json":
      return instance.usb_p7_device_info_json();
    case "usb_p7_send_file": {
      const res = instance.usb_p7_send_file(asStr(args[0]), asStr(args[1]), asBytes(args[2]));
      postFrame(true);
      return res;
    }
    case "usb_msc_info_json":
      return instance.usb_msc_info_json();
    case "usb_msc_read_sectors":
      return instance.usb_msc_read_sectors(asNum(args[0]), asNum(args[1]));
    case "usb_msc_write_sectors": {
      instance.usb_msc_write_sectors(asNum(args[0]), asBytes(args[1]));
      postFrame(true);
      return undefined;
    }
    case "mainmem_list_json":
      return instance.mainmem_list_json();
    case "mainmem_export_item_g1m":
      return instance.mainmem_export_item_g1m(asStr(args[0]), asStr(args[1]));
    case "mainmem_export_all_g1m":
      return instance.mainmem_export_all_g1m();

    // ---- Debugger & Profiler ----
    case "debug_cpu_json":
      return instance.debug_cpu_json();
    case "debug_disasm_json":
      return instance.debug_disasm_json(asNum(args[0]), asNum(args[1]), asNum(args[2]));
    case "debug_memory_json":
      return instance.debug_memory_json(asNum(args[0]), asNum(args[1]));
    case "debug_hardware_json":
      return instance.debug_hardware_json();
    case "debug_breaks_json":
      return instance.debug_breaks_json();
    case "debug_trace_json":
      return instance.debug_trace_json();
    case "debug_mmio_json":
      return instance.debug_mmio_json();
    case "step_instruction_debug": {
      pushStepSnapshot(instance);
      const reason = instance.step_instruction_debug();
      postFrame(true);
      return reason;
    }
    case "step_over": {
      pushStepSnapshot(instance);
      const reason = instance.step_over(asNum(args[0]));
      postFrame(true);
      return reason;
    }
    case "step_out": {
      pushStepSnapshot(instance);
      const reason = instance.step_out(asNum(args[0]));
      postFrame(true);
      return reason;
    }
    case "run_to": {
      pushStepSnapshot(instance);
      const reason = instance.run_to(asNum(args[0]), asNum(args[1]));
      postFrame(true);
      return reason;
    }
    case "step_frame": {
      pushStepSnapshot(instance);
      const reason = instance.step_frame(asNum(args[0]));
      postFrame(true);
      return reason;
    }
    case "poke_memory": {
      const ok = instance.poke_memory(asNum(args[0]), asNum(args[1]));
      if (ok) {
        postFrame(true);
      }
      return ok;
    }
    case "set_register": {
      const ok = instance.set_register(asStr(args[0]), asNum(args[1]));
      if (ok) {
        postFrame(true);
      }
      return ok;
    }
    case "toggle_breakpoint": {
      const added = instance.toggle_breakpoint(asNum(args[0]));
      if (added) {
        debugRunActive = true;
      }
      return added;
    }
    case "add_breakpoint": {
      instance.add_breakpoint(asNum(args[0]));
      debugRunActive = true;
      return undefined;
    }
    case "remove_breakpoint": {
      instance.remove_breakpoint(asNum(args[0]));
      return undefined;
    }
    case "clear_breakpoints": {
      instance.clear_breakpoints();
      return undefined;
    }
    case "add_watchpoint": {
      instance.add_watchpoint(asNum(args[0]), asNum(args[1]), asBool(args[2]), asBool(args[3]));
      debugRunActive = true;
      return undefined;
    }
    case "remove_watchpoint": {
      instance.remove_watchpoint(asNum(args[0]));
      return undefined;
    }
    case "clear_watchpoints": {
      instance.clear_watchpoints();
      return undefined;
    }
    case "set_break_flags": {
      const illegal = asBool(args[0]);
      const exception = asBool(args[1]);
      const interrupt = asBool(args[2]);
      const syscall = asBool(args[3]);
      instance.set_break_flags(illegal, exception, interrupt, syscall);
      if (illegal || exception || interrupt || syscall) {
        debugRunActive = true;
      }
      return undefined;
    }
    case "set_trace_enabled": {
      const enabled = asBool(args[0]);
      instance.set_trace_enabled(enabled);
      if (enabled) {
        debugRunActive = true;
      }
      return undefined;
    }
    case "clear_trace": {
      instance.clear_trace();
      return undefined;
    }
    case "clear_mmio_log": {
      instance.clear_mmio_log();
      return undefined;
    }
    case "set_profiler_enabled": {
      instance.set_profiler_enabled(asBool(args[0]));
      return undefined;
    }
    case "is_profiler_enabled":
      return instance.is_profiler_enabled();
    case "reset_profiler": {
      instance.reset_profiler();
      return undefined;
    }
    case "profiler_snapshot_json":
      return instance.profiler_snapshot_json(asNum(args[0]));

    // ---- Direct state / register / display queries ----
    case "framebuffer":
      return instance.framebuffer();
    case "set_key": {
      handleSetKey(instance, asNum(args[0]), asNum(args[1]), asBool(args[2]));
      return undefined;
    }
    case "clear_keys": {
      handleClearKeys(instance);
      return undefined;
    }
    case "cpu_hz":
      return instance.cpu_hz();
    case "cycles":
      return instance.cycles();
    case "disassemble":
      return instance.disassemble(asNum(args[0]), asNum(args[1]));
    case "gbr":
      return instance.gbr();
    case "hle_unhandled_syscalls_json":
      return instance.hle_unhandled_syscalls_json();
    case "is_backlight_on":
      return instance.is_backlight_on();
    case "is_hle_mode":
      return instance.is_hle_mode();
    case "is_lcd_on":
      return instance.is_lcd_on();
    case "is_using_test_rom":
      return instance.is_using_test_rom();
    case "last_illegal":
      return instance.last_illegal();
    case "lcd_contrast":
      return instance.lcd_contrast();
    case "mmio_log":
      return instance.mmio_log();
    case "pc":
      return instance.pc();
    case "peek_memory":
      return instance.peek_memory(asNum(args[0]), asNum(args[1]));
    case "pr":
      return instance.pr();
    case "registers":
      return instance.registers();
    case "sr":
      return instance.sr();
    case "step_cycles": {
      const ran = instance.step_cycles(asNum(args[0]));
      postFrame(true);
      return ran;
    }
    case "step_cycles_debug": {
      const reason = instance.step_cycles_debug(asNum(args[0]));
      postFrame(true);
      return reason;
    }
    case "step_instruction": {
      const ran = instance.step_instruction();
      postFrame(true);
      return ran;
    }
    case "take_flash_dirty": {
      const dirty = pendingFlashDirty || instance.take_flash_dirty();
      pendingFlashDirty = false;
      return dirty;
    }
    case "take_lcd_dirty": {
      const dirty = pendingLcdDirty || instance.take_lcd_dirty();
      pendingLcdDirty = false;
      return dirty;
    }
    case "vbr":
      return instance.vbr();
    default:
      throw new Error(`Unknown worker RPC method: ${method}`);
  }
}

async function handleRpc(req: WorkerRpcRequest): Promise<void> {
  try {
    const result = await dispatchRpc(req.method, req.args);
    const transfer = extractResultTransferables(result);
    workerSelf.postMessage({ type: "reply", id: req.id, ok: true, result }, transfer);
  } catch (err) {
    workerSelf.postMessage({
      type: "reply",
      id: req.id,
      ok: false,
      error: formatError(err),
    });
  }
}

workerSelf.onmessage = (ev: MessageEvent<WorkerIncomingMessage>) => {
  const msg = ev.data;
  if (!msg || typeof msg !== "object") return;

  if ("type" in msg) {
    if (!emu) return;
    if (msg.type === "key") {
      handleSetKey(emu, msg.row, msg.col, msg.pressed);
    } else if (msg.type === "clearKeys") {
      handleClearKeys(emu);
    }
    return;
  }

  void handleRpc(msg);
};
