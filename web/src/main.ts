import initWasm, { Emulator } from "./wasm/calculator_wasm";
import { ALL_KEYS, buildPcKeyMap, type CalcKey } from "./keypad";
import { LcdRenderer } from "./lcd";
import {
  clearAllSaved,
  clearSavedState,
  loadSavedRam,
  loadSavedRom,
  loadSavedState,
  replaceRom,
  saveSnapshot,
} from "./storage";

// Cap per-frame delta so backgrounded tabs don't cause giant catch-up bursts
const MAX_FRAME_DT_MS = 50;

async function main() {
  await initWasm();
  const emu = new Emulator();

  const canvas = document.getElementById("lcd-canvas") as HTMLCanvasElement;
  const lcdBezel = document.getElementById("lcd-bezel") as HTMLElement;
  const romInput = document.getElementById("rom-input") as HTMLInputElement;
  const romBadge = document.getElementById("rom-badge") as HTMLElement;
  const calcShell = document.getElementById("calc-shell") as HTMLElement;
  const dbgPanel = document.getElementById("debugger-panel") as HTMLElement;
  const dbgRegs = document.getElementById("dbg-regs") as HTMLElement;
  const dbgDisasm = document.getElementById("dbg-disasm") as HTMLElement;
  const dbgMem = document.getElementById("dbg-mem") as HTMLElement;
  const dbgMemAddr = document.getElementById("dbg-mem-addr") as HTMLInputElement;
  const dbgMmio = document.getElementById("dbg-mmio") as HTMLElement;
  const btnPause = document.getElementById("dbg-pause") as HTMLButtonElement;
  const btnBacklight = document.getElementById("btn-backlight") as HTMLButtonElement;

  const lcd = new LcdRenderer(canvas);
  let paused = false;
  let debugVisible = false;
  let manualBacklight = false;
  let lastHwBacklight = false;
  let lastEffectiveBacklight = false;
  let currentRomName = "rom.bin";

  const syncRtcFromHost = () => {
    const now = new Date();
    emu.set_rtc_datetime(
      now.getFullYear(),
      now.getMonth() + 1,
      now.getDate(),
      now.getDay(),
      now.getHours(),
      now.getMinutes(),
      now.getSeconds(),
    );
  };

  syncRtcFromHost();

  // Restore locally saved ROM (including modified NOR flash `fls0`) + full savestate if present
  try {
    const savedRom = await loadSavedRom();
    if (savedRom && savedRom.bytes.length > 0) {
      currentRomName = savedRom.name;
      emu.load_rom(savedRom.bytes);
      romBadge.textContent = savedRom.name;
      romBadge.classList.add("user-rom");
      const savedState = await loadSavedState();
      if (savedState && savedState.length > 0 && emu.import_state(savedState)) {
        syncRtcFromHost();
      } else {
        const savedRam = await loadSavedRam();
        if (savedRam && savedRam.length > 0) {
          emu.import_ram(savedRam);
        }
        syncRtcFromHost();
      }
    }
  } catch (err) {
    console.warn("IndexedDB restore skipped:", err);
  }

  // Bind pointer handlers to the pre-rendered keypad buttons
  const ac = new AbortController();
  const keyButtons = new Map<string, HTMLButtonElement>();
  for (const k of ALL_KEYS) {
    const btn = document.querySelector<HTMLButtonElement>(`[data-key-id="${k.id}"]`);
    if (!btn) continue;

    const press = (e: PointerEvent) => {
      e.preventDefault();
      btn.setPointerCapture(e.pointerId);
      btn.classList.add("pressed");
      emu.set_key(k.row, k.col, true);
    };
    const release = () => {
      btn.classList.remove("pressed");
      emu.set_key(k.row, k.col, false);
    };

    btn.addEventListener("pointerdown", press, { signal: ac.signal });
    btn.addEventListener("pointerup", release, { signal: ac.signal });
    btn.addEventListener("pointercancel", release, { signal: ac.signal });
    keyButtons.set(k.id, btn);
  }

  // Physical keyboard bindings
  const pcKeyMap = buildPcKeyMap();
  const activePcKeys = new Map<string, CalcKey>();

  window.addEventListener("keydown", (e) => {
    if (document.activeElement instanceof HTMLInputElement) return;
    const mapped = pcKeyMap.get(e.key);
    if (!mapped) return;
    e.preventDefault();
    if (e.repeat) return;
    activePcKeys.set(e.key, mapped);
    emu.set_key(mapped.row, mapped.col, true);
    keyButtons.get(mapped.id)?.classList.add("pressed");
  });

  window.addEventListener("keyup", (e) => {
    const mapped = activePcKeys.get(e.key);
    if (!mapped) return;
    activePcKeys.delete(e.key);
    emu.set_key(mapped.row, mapped.col, false);
    keyButtons.get(mapped.id)?.classList.remove("pressed");
  });

  window.addEventListener("blur", () => {
    emu.clear_keys();
    for (const btn of keyButtons.values()) btn.classList.remove("pressed");
    activePcKeys.clear();
  });

  // ROM loading (file picker & drag-and-drop)
  async function loadRomFile(file: File) {
    const bytes = new Uint8Array(await file.arrayBuffer());
    currentRomName = file.name;
    emu.load_rom(bytes);
    syncRtcFromHost();
    romBadge.textContent = file.name;
    romBadge.classList.add("user-rom");
    await runExclusiveStorageOp(() => replaceRom(file.name, bytes)).catch((err) =>
      console.warn(err),
    );
    refreshLcd(true);
    refreshDebugger();
  }

  romInput.addEventListener("change", () => {
    const file = romInput.files?.[0];
    if (file) void loadRomFile(file);
    romInput.value = "";
  });

  calcShell.addEventListener("dragover", (e) => {
    e.preventDefault();
    calcShell.classList.add("drop-target");
  });
  calcShell.addEventListener("dragleave", () => {
    calcShell.classList.remove("drop-target");
  });
  calcShell.addEventListener("drop", (e) => {
    e.preventDefault();
    calcShell.classList.remove("drop-target");
    const file = e.dataTransfer?.files?.[0];
    if (file) void loadRomFile(file);
  });

  // Topbar actions
  document.getElementById("btn-test-rom")!.addEventListener("click", () => {
    emu.load_test_rom();
    romBadge.textContent = "Test ROM";
    romBadge.classList.remove("user-rom");
    refreshLcd(true);
    refreshDebugger();
  });

  btnBacklight.addEventListener("click", () => {
    manualBacklight = !lastEffectiveBacklight;
    syncBacklight(true);
  });

  document.getElementById("btn-reset")!.addEventListener("click", () => {
    emu.reset();
    syncRtcFromHost();
    void runExclusiveStorageOp(() => clearSavedState()).catch(() => {});
    refreshLcd(true);
    refreshDebugger();
  });

  document.getElementById("btn-debug-toggle")!.addEventListener("click", (e) => {
    debugVisible = !debugVisible;
    dbgPanel.classList.toggle("hidden", !debugVisible);
    (e.currentTarget as HTMLButtonElement).classList.toggle("active", debugVisible);
    if (debugVisible) refreshDebugger();
  });

  // Debugger actions
  btnPause.addEventListener("click", () => {
    paused = !paused;
    btnPause.textContent = paused ? "Resume" : "Pause";
    refreshDebugger();
  });

  document.getElementById("dbg-step1")!.addEventListener("click", () => {
    paused = true;
    btnPause.textContent = "Resume";
    emu.step_instruction();
    refreshLcd(true);
    refreshDebugger();
  });

  document.getElementById("dbg-step100")!.addEventListener("click", () => {
    paused = true;
    btnPause.textContent = "Resume";
    emu.step_cycles(100);
    refreshLcd(true);
    refreshDebugger();
  });

  document.getElementById("dbg-save-ram")!.addEventListener("click", async () => {
    await persistMachineIfUserRom(true);
  });

  document.getElementById("dbg-clear-storage")!.addEventListener("click", async () => {
    emu.load_test_rom();
    syncRtcFromHost();
    romBadge.textContent = "Test ROM";
    romBadge.classList.remove("user-rom");
    refreshLcd(true);
    refreshDebugger();
    await runExclusiveStorageOp(() => clearAllSaved()).catch((err) => console.warn(err));
  });

  dbgMemAddr.addEventListener("change", () => refreshDebugger());

  // Serialize IndexedDB writes and pair savestate + dirty NOR flash (`fls0`) in one transaction.
  let storageEpoch = 0;
  let flashDirty = false;
  let storageTail: Promise<void> = Promise.resolve();
  let storageInFlight = false;
  let persistPending = false;

  const finishStorageTask = (done: Promise<void>) => {
    if (storageTail !== done) return;
    storageInFlight = false;
    if (persistPending) {
      persistPending = false;
      void persistMachineIfUserRom(false);
    }
  };

  const runExclusiveStorageOp = (op: () => Promise<void>): Promise<void> => {
    storageEpoch++;
    flashDirty = false;
    persistPending = false;
    storageInFlight = true;
    const run = storageTail.then(op, op);
    const done = run.finally(() => finishStorageTask(done));
    storageTail = done;
    return run;
  };

  const persistMachineIfUserRom = (forceFlash = false): Promise<void> => {
    if (emu.is_using_test_rom()) return Promise.resolve();
    if (forceFlash || emu.take_flash_dirty()) {
      flashDirty = true;
    }
    if (storageInFlight) {
      persistPending = true;
      return storageTail;
    }

    const epoch = storageEpoch;
    const includeFlash = flashDirty;
    const stateBytes = emu.export_state();
    const romSnapshot = includeFlash
      ? { name: currentRomName, bytes: emu.export_flash() }
      : undefined;
    flashDirty = false;
    storageInFlight = true;

    const run = saveSnapshot(stateBytes, romSnapshot).catch(() => {
      if (includeFlash && epoch === storageEpoch) {
        flashDirty = true;
      }
    });
    const done = run.finally(() => finishStorageTask(done));
    storageTail = done;
    return run;
  };
  window.addEventListener("pagehide", () => void persistMachineIfUserRom(false));
  window.addEventListener("beforeunload", () => void persistMachineIfUserRom(false));
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "hidden") void persistMachineIfUserRom(false);
  });
  const persistIntervalId = window.setInterval(() => void persistMachineIfUserRom(false), 10_000);

  // Prevent toolbar buttons from retaining focus and intercepting keyboard shortcuts
  for (const el of document.querySelectorAll<HTMLButtonElement>(".topbar button")) {
    el.addEventListener("click", () => el.blur());
  }

  function hex32(v: number): string {
    return (v >>> 0).toString(16).toUpperCase().padStart(8, "0");
  }

  function syncBacklight(forceRender = false) {
    const hwBacklight = emu.is_backlight_on();
    // If the OS toggled hardware backlight (e.g. SHIFT + OPTN), follow hardware state
    if (hwBacklight !== lastHwBacklight) {
      lastHwBacklight = hwBacklight;
      manualBacklight = false;
    }
    const effective = emu.is_lcd_on() && (hwBacklight || manualBacklight);
    if (effective !== lastEffectiveBacklight || forceRender) {
      lastEffectiveBacklight = effective;
      lcd.setBacklight(effective);
      lcdBezel.classList.toggle("backlit", effective);
      btnBacklight.classList.toggle("active", effective);
      refreshLcd(true);
    }
  }

  function refreshLcd(force = false) {
    if (!force && !emu.take_lcd_dirty()) return;
    const fb = emu.framebuffer();
    const bgCss = lcd.render(fb, emu.is_lcd_on(), emu.lcd_contrast());
    lcdBezel.style.setProperty("--lcd-bg", bgCss);
  }

  function refreshDebugger() {
    if (!debugVisible) return;
    const regs = emu.registers();
    const pc = emu.pc();
    const illegal = emu.last_illegal();

    const lines = [
      `PC  ${hex32(pc)}   SR  ${hex32(emu.sr())}   CLK ${(emu.cpu_hz() / 1_000_000).toFixed(2)}MHz`,
      `PR  ${hex32(emu.pr())}   VBR ${hex32(emu.vbr())}   GBR ${hex32(emu.gbr())}   CYC ${Math.floor(emu.cycles())}`,
    ];
    if (illegal) lines.push(`ILL ${illegal}`);
    for (let i = 0; i < 16; i += 4) {
      lines.push(
        `R${String(i).padStart(2, "0")} ${hex32(regs[i])}  ` +
          `R${String(i + 1).padStart(2, "0")} ${hex32(regs[i + 1])}  ` +
          `R${String(i + 2).padStart(2, "0")} ${hex32(regs[i + 2])}  ` +
          `R${String(i + 3).padStart(2, "0")} ${hex32(regs[i + 3])}`,
      );
    }
    dbgRegs.textContent = lines.join("\n");
    dbgDisasm.textContent = emu.disassemble(pc, 10);

    const memAddr = Number.parseInt(dbgMemAddr.value.replace(/^0x/i, ""), 16) || 0x8800_0000;
    const mem = emu.peek_memory(memAddr >>> 0, 64);
    const memLines: string[] = [];
    for (let off = 0; off < mem.length; off += 16) {
      const chunk = Array.from(mem.slice(off, off + 16))
        .map((b) => b.toString(16).toUpperCase().padStart(2, "0"))
        .join(" ");
      memLines.push(`${hex32((memAddr + off) >>> 0)}: ${chunk}`);
    }
    dbgMem.textContent = memLines.join("\n");
    dbgMmio.textContent = emu.mmio_log() || "(none)";
  }

  let frameCount = 0;
  let lastFrameTime = 0;
  let rafId = 0;
  function frame(now: number) {
    const dtMs =
      lastFrameTime === 0
        ? 16.667
        : Math.min(Math.max(now - lastFrameTime, 0), MAX_FRAME_DT_MS);
    lastFrameTime = now;

    if (!paused) {
      const cycles = Math.round((dtMs / 1000) * emu.cpu_hz());
      if (cycles > 0) {
        emu.step_cycles(cycles);
      }
      syncBacklight(false);
      refreshLcd(false);
    }
    if (debugVisible && frameCount % 6 === 0) {
      refreshDebugger();
    }
    frameCount++;
    rafId = requestAnimationFrame(frame);
  }

  // Prevent duplicate animation loops and key listeners during Vite HMR
  const hot = (import.meta as { hot?: { dispose: (cb: () => void) => void } }).hot;
  hot?.dispose(() => {
    cancelAnimationFrame(rafId);
    clearInterval(persistIntervalId);
    ac.abort();
  });

  syncBacklight(true);
  rafId = requestAnimationFrame(frame);
}

main().catch((err) => {
  console.error("Failed to start emulator:", err);
  const app = document.getElementById("app");
  if (app) {
    app.innerHTML = `<pre style="padding:24px;color:#f87171">Startup error: ${String(err)}</pre>`;
  }
});
