import initWasm, {
  Emulator,
  rom_dumper_flash_size,
  rom_dumper_load_addr,
  rom_dumper_stub,
} from "./wasm/calculator_wasm";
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
import {
  hexUpper,
  isWebUsbSupported,
  requestCasioDevice,
  streamRomFromStub,
  uploadRomDumperStub,
  waitForAutoReconnect,
  type CalcDeviceInfo,
  type DumpProgress,
  type DumpResult,
} from "./usb-dump";

// Cap per-frame delta so backgrounded tabs don't cause giant catch-up bursts
const MAX_FRAME_DT_MS = 50;

/** Scales the calculator shell proportionally to fill the available vertical workspace. */
function fitCalculator() {
  const workspace = document.querySelector<HTMLElement>(".workspace");
  const stage = document.querySelector<HTMLElement>(".calc-stage");
  const shell = document.getElementById("calc-shell");
  if (!workspace || !stage || !shell) return;

  const naturalW = shell.offsetWidth;
  const naturalH = shell.offsetHeight;
  if (naturalW === 0 || naturalH === 0) return;

  const wsStyle = getComputedStyle(workspace);
  const padX = Number.parseFloat(wsStyle.paddingLeft) + Number.parseFloat(wsStyle.paddingRight);
  const padY = Number.parseFloat(wsStyle.paddingTop) + Number.parseFloat(wsStyle.paddingBottom);
  const gap = Number.parseFloat(wsStyle.columnGap || wsStyle.gap) || 0;

  const dbg = document.getElementById("debugger-panel");
  const dbgOpen = dbg !== null && !dbg.classList.contains("hidden");
  const dbgW = dbgOpen && workspace.clientWidth > 720 ? dbg.offsetWidth + gap : 0;

  const availW = Math.max(120, workspace.clientWidth - padX - dbgW);
  const availH = Math.max(120, workspace.clientHeight - padY);

  const scale = Math.min(availH / naturalH, availW / naturalW);
  shell.style.transform = `scale(${scale})`;
  stage.style.width = `${Math.round(naturalW * scale)}px`;
  stage.style.height = `${Math.round(naturalH * scale)}px`;
}

fitCalculator();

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
  const usbModal = document.getElementById("usb-modal") as HTMLDialogElement;

  const lcd = new LcdRenderer(canvas);
  let paused = false;
  let debugVisible = false;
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
    if (usbModal.open || document.activeElement instanceof HTMLInputElement) return;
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

  // ROM loading (file picker, drag-and-drop, and USB extraction)
  async function loadRomBytes(name: string, bytes: Uint8Array) {
    currentRomName = name;
    emu.load_rom(bytes);
    syncRtcFromHost();
    romBadge.textContent = name;
    romBadge.classList.add("user-rom");
    await runExclusiveStorageOp(() => replaceRom(name, bytes)).catch((err) =>
      console.warn(err),
    );
    refreshLcd(true);
    refreshDebugger();
  }

  async function loadRomFile(file: File) {
    const bytes = new Uint8Array(await file.arrayBuffer());
    await loadRomBytes(file.name, bytes);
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

  // Topbar actions: Load ROM dropdown (Upload file / Test ROM) & Download ROM
  const loadRomMenu = document.getElementById("load-rom-menu") as HTMLElement;
  const btnLoadRom = document.getElementById("btn-load-rom") as HTMLButtonElement;
  const loadRomDropdown = document.getElementById("load-rom-dropdown") as HTMLElement;

  const setLoadRomMenuOpen = (open: boolean) => {
    loadRomDropdown.classList.toggle("hidden", !open);
    btnLoadRom.setAttribute("aria-expanded", String(open));
  };

  btnLoadRom.addEventListener("click", (e) => {
    e.stopPropagation();
    setLoadRomMenuOpen(loadRomDropdown.classList.contains("hidden"));
  });

  document.addEventListener(
    "click",
    (e) => {
      if (!loadRomMenu.contains(e.target as Node)) {
        setLoadRomMenuOpen(false);
      }
    },
    { signal: ac.signal },
  );

  document.addEventListener(
    "keydown",
    (e) => {
      if (e.key === "Escape") setLoadRomMenuOpen(false);
    },
    { signal: ac.signal },
  );

  document.getElementById("btn-upload-rom")!.addEventListener("click", () => {
    setLoadRomMenuOpen(false);
    romInput.click();
  });

  document.getElementById("btn-test-rom")!.addEventListener("click", () => {
    setLoadRomMenuOpen(false);
    emu.load_test_rom();
    syncRtcFromHost();
    romBadge.textContent = "Test ROM";
    romBadge.classList.remove("user-rom");
    refreshLcd(true);
    refreshDebugger();
  });

  document.getElementById("btn-download-rom")!.addEventListener("click", () => {
    const bytes = emu.export_flash();
    const filename = emu.is_using_test_rom() ? "test-rom.rom" : currentRomName;
    const blob = new Blob([bytes as BlobPart], { type: "application/octet-stream" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = filename;
    document.body.appendChild(a);
    a.click();
    a.remove();
    window.setTimeout(() => URL.revokeObjectURL(url), 1000);
  });

  // USB ROM Extractor modal
  const usbUnsupported = document.getElementById("usb-unsupported") as HTMLElement;
  const usbProgressWrap = document.getElementById("usb-progress-wrap") as HTMLElement;
  const usbStatus = document.getElementById("usb-status") as HTMLElement;
  const usbDevicePill = document.getElementById("usb-device-pill") as HTMLElement;
  const usbBar = usbProgressWrap.querySelector<HTMLElement>(".usb-bar")!;
  const usbBarFill = document.getElementById("usb-bar-fill") as HTMLElement;
  const usbMetrics = document.getElementById("usb-metrics") as HTMLElement;
  const usbError = document.getElementById("usb-error") as HTMLElement;
  const usbSuccess = document.getElementById("usb-success") as HTMLElement;
  const btnUsbStart = document.getElementById("usb-start") as HTMLButtonElement;
  const btnUsbReconnect = document.getElementById("usb-reconnect") as HTMLButtonElement;
  const btnUsbResume = document.getElementById("usb-resume") as HTMLButtonElement;
  const btnUsbCancel = document.getElementById("usb-cancel") as HTMLButtonElement;
  const btnUsbDone = document.getElementById("usb-done") as HTMLButtonElement;
  const btnUsbClose = document.getElementById("usb-close") as HTMLButtonElement;

  let usbAbort: AbortController | null = null;
  let usbPendingInfo: CalcDeviceInfo | undefined;

  function formatBytes(n: number): string {
    if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(2)} MiB`;
    if (n >= 1024) return `${(n / 1024).toFixed(1)} KiB`;
    return `${n} B`;
  }

  function formatUsbError(err: unknown): string {
    const msg = err instanceof Error ? err.message : String(err);
    if (/No device selected/i.test(msg)) {
      return "No calculator selected. Connect via USB, open LINK → F2 (RECV), and try again.";
    }
    if (/Access denied|Unable to claim interface|SecurityError/i.test(msg)) {
      return `${msg}. Close any other calculator tools (FA-124 / Cahute). On Linux, add a udev rule for 07cf:6101; on Windows, bind WinUSB via Zadig.`;
    }
    return msg;
  }

  function setUsbUiState(
    mode: "idle" | "busy" | "reconnect" | "done" | "error",
    errorText?: string,
  ) {
    const supported = isWebUsbSupported();
    usbUnsupported.classList.toggle("hidden", supported);
    btnUsbStart.disabled = !supported;
    btnUsbResume.disabled = !supported;

    btnUsbStart.classList.toggle("hidden", mode !== "idle" && mode !== "error");
    btnUsbResume.classList.toggle("hidden", mode !== "idle" && mode !== "error");
    btnUsbCancel.classList.toggle("hidden", mode !== "busy" && mode !== "reconnect");
    btnUsbReconnect.classList.toggle("hidden", mode !== "reconnect");
    btnUsbDone.classList.toggle("hidden", mode !== "done");

    if (mode === "idle") {
      usbProgressWrap.classList.add("hidden");
      usbError.classList.add("hidden");
      usbSuccess.classList.add("hidden");
      usbDevicePill.classList.add("hidden");
      usbBarFill.style.width = "0%";
      usbBar.setAttribute("aria-valuenow", "0");
      usbMetrics.textContent = "";
    } else if (mode === "busy" || mode === "reconnect") {
      usbProgressWrap.classList.remove("hidden");
      usbError.classList.add("hidden");
      usbSuccess.classList.add("hidden");
    } else if (mode === "error") {
      usbError.textContent = errorText ?? "USB ROM extraction failed.";
      usbError.classList.remove("hidden");
      usbSuccess.classList.add("hidden");
    } else if (mode === "done") {
      usbProgressWrap.classList.remove("hidden");
      usbError.classList.add("hidden");
      usbSuccess.classList.remove("hidden");
    }
  }

  function updateUsbProgress(p: DumpProgress) {
    usbStatus.textContent = p.message;
    if (p.deviceInfo) {
      const label = p.deviceInfo.osVersion
        ? `${p.deviceInfo.model} · OS ${p.deviceInfo.osVersion}`
        : p.deviceInfo.model;
      usbDevicePill.textContent = label;
      usbDevicePill.classList.remove("hidden");
    }
    const pct = p.bytesTotal > 0 ? Math.min(100, Math.round((p.bytesDone / p.bytesTotal) * 100)) : 0;
    usbBarFill.style.width = `${pct}%`;
    usbBar.setAttribute("aria-valuenow", String(pct));

    if (p.phase === "streaming" && p.bytesTotal > 0) {
      const speed = p.bytesPerSec > 0 ? ` · ${formatBytes(p.bytesPerSec)}/s` : "";
      usbMetrics.textContent = `${formatBytes(p.bytesDone)} / ${formatBytes(p.bytesTotal)} (${pct}%)${speed}`;
    } else if (p.phase === "uploading" && p.bytesTotal > 0) {
      usbMetrics.textContent = `RAM stub ${formatBytes(p.bytesDone)} / ${formatBytes(p.bytesTotal)}`;
    } else if (p.phase === "done") {
      usbMetrics.textContent = `${formatBytes(p.bytesTotal)} (100%)`;
    } else {
      usbMetrics.textContent = "";
    }
  }

  async function finishDumpStream(result: DumpResult) {
    await loadRomBytes(result.filename, result.bytes);
    usbSuccess.textContent = `Loaded ${result.filename} (${formatBytes(result.bytes.length)}, CRC32 ${hexUpper(result.crc32, 8)}) into the emulator and saved locally.`;
    setUsbUiState("done");
  }

  async function runStreamStage(device: Parameters<typeof streamRomFromStub>[0]) {
    usbAbort = new AbortController();
    setUsbUiState("busy");
    try {
      const result = await streamRomFromStub(
        device,
        rom_dumper_flash_size(),
        updateUsbProgress,
        usbPendingInfo,
        usbAbort.signal,
      );
      await finishDumpStream(result);
    } catch (err) {
      if (usbAbort.signal.aborted) {
        setUsbUiState("idle");
      } else {
        setUsbUiState("error", formatUsbError(err));
      }
    } finally {
      usbAbort = null;
    }
  }

  document.getElementById("btn-usb-dump")!.addEventListener("click", () => {
    setLoadRomMenuOpen(false);
    usbPendingInfo = undefined;
    setUsbUiState("idle");
    usbModal.showModal();
  });

  btnUsbStart.addEventListener("click", async () => {
    usbPendingInfo = undefined;
    let device;
    try {
      device = await requestCasioDevice();
    } catch (err) {
      setUsbUiState("error", formatUsbError(err));
      return;
    }

    const abort = new AbortController();
    usbAbort = abort;
    setUsbUiState("busy");

    try {
      const stub = rom_dumper_stub();
      const loadAddr = rom_dumper_load_addr();
      const info = await uploadRomDumperStub(
        device,
        stub,
        loadAddr,
        updateUsbProgress,
        abort.signal,
      );
      usbPendingInfo = info;

      updateUsbProgress({
        phase: "reconnecting",
        message: "RAM dumper started on calculator. Waiting for USB reconnect…",
        bytesDone: 0,
        bytesTotal: rom_dumper_flash_size(),
        bytesPerSec: 0,
        deviceInfo: info,
      });

      const reconnected = await waitForAutoReconnect(device, 3500, abort.signal);
      let streamed = false;
      if (reconnected) {
        try {
          const result = await streamRomFromStub(
            reconnected,
            rom_dumper_flash_size(),
            updateUsbProgress,
            info,
            abort.signal,
          );
          await finishDumpStream(result);
          streamed = true;
        } catch (reconnectErr) {
          if (abort.signal.aborted) throw reconnectErr;
          console.warn("Auto-reconnect stream attempt fell back to manual picker:", reconnectErr);
        }
      }
      if (!streamed) {
        updateUsbProgress({
          phase: "awaiting_reconnect",
          message:
            "Calculator is running SH7305 ROM DUMP. Click Reconnect & Stream ROM to grant access to the re-enumerated USB device.",
          bytesDone: 0,
          bytesTotal: rom_dumper_flash_size(),
          bytesPerSec: 0,
          deviceInfo: info,
        });
        setUsbUiState("reconnect");
      }
    } catch (err) {
      if (abort.signal.aborted) {
        setUsbUiState("idle");
      } else {
        setUsbUiState("error", formatUsbError(err));
      }
    } finally {
      if (usbAbort === abort) usbAbort = null;
    }
  });

  const handleManualStreamClick = async (keepReconnectMode: boolean) => {
    let device;
    try {
      device = await requestCasioDevice();
    } catch (err) {
      if (keepReconnectMode) {
        usbError.textContent = formatUsbError(err);
        usbError.classList.remove("hidden");
        setUsbUiState("reconnect");
        usbError.classList.remove("hidden");
      } else {
        setUsbUiState("error", formatUsbError(err));
      }
      return;
    }
    await runStreamStage(device);
  };

  btnUsbReconnect.addEventListener("click", () => void handleManualStreamClick(true));
  btnUsbResume.addEventListener("click", () => void handleManualStreamClick(false));

  btnUsbCancel.addEventListener("click", () => {
    usbAbort?.abort();
    usbAbort = null;
    setUsbUiState("idle");
  });

  const closeUsbModal = () => {
    if (usbAbort) {
      usbAbort.abort();
      usbAbort = null;
    }
    usbModal.close();
  };

  btnUsbClose.addEventListener("click", closeUsbModal);
  btnUsbDone.addEventListener("click", closeUsbModal);
  usbModal.addEventListener("cancel", () => {
    if (usbAbort) {
      usbAbort.abort();
      usbAbort = null;
    }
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
    fitCalculator();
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
    const effective = emu.is_lcd_on() && emu.is_backlight_on();
    if (effective !== lastEffectiveBacklight || forceRender) {
      lastEffectiveBacklight = effective;
      lcd.setBacklight(effective);
      lcdBezel.classList.toggle("backlit", effective);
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

  const workspace = document.querySelector<HTMLElement>(".workspace");
  const resizeObserver = new ResizeObserver(() => fitCalculator());
  if (workspace) resizeObserver.observe(workspace);
  void document.fonts?.ready.then(() => fitCalculator());
  fitCalculator();

  // Prevent duplicate animation loops and key listeners during Vite HMR
  const hot = (import.meta as { hot?: { dispose: (cb: () => void) => void } }).hot;
  hot?.dispose(() => {
    cancelAnimationFrame(rafId);
    clearInterval(persistIntervalId);
    resizeObserver.disconnect();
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
