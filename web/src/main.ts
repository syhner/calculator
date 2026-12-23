import initWasm, {
  Emulator,
  rom_dumper_flash_size,
  rom_dumper_load_addr,
  rom_dumper_stub,
} from "./wasm/calculator_wasm";
import { ALL_KEYS, buildPcKeyMap, type CalcKey } from "./keypad";
import { DebuggerPanel } from "./debugger";
import { FilesModal, isRomFile } from "./files";
import { GifRecorder } from "./gif";
import { LcdRenderer } from "./lcd";
import { SerialLinkModal } from "./link";
import { onAppInstalled, onInstallAvailable, promptInstall, registerPwa } from "./pwa";
import { ShortcutsModal } from "./shortcuts";
import { SlotsModal } from "./slots";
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
// Wall-clock budget per animation frame in Max speed mode so the UI stays responsive
const MAX_SPEED_BUDGET_MS = 12;

type SpeedMode = 1 | 2 | 4 | "max";

function formatFileTimestamp(d = new Date()): string {
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}${pad(d.getMonth() + 1)}${pad(d.getDate())}-${pad(d.getHours())}${pad(d.getMinutes())}${pad(d.getSeconds())}`;
}

function formatRecordingDuration(ms: number): string {
  const totalSec = Math.max(0, Math.floor(ms / 1000));
  const min = Math.floor(totalSec / 60);
  const sec = totalSec % 60;
  return `${min}:${String(sec).padStart(2, "0")}`;
}

function downloadBlob(blob: Blob, filename: string): void {
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  a.remove();
  window.setTimeout(() => URL.revokeObjectURL(url), 1000);
}

declare global {
  interface Window {
    __fitCalculator?: () => void;
  }
}

/** Scales the calculator shell proportionally to fill the available vertical workspace. */
function fitCalculator() {
  window.__fitCalculator?.();
}

fitCalculator();
registerPwa();

async function main() {
  await initWasm();
  const emu = new Emulator();

  const canvas = document.getElementById("lcd-canvas") as HTMLCanvasElement;
  const lcdBezel = document.getElementById("lcd-bezel") as HTMLElement;
  const romInput = document.getElementById("rom-input") as HTMLInputElement;
  const g1aInput = document.getElementById("g1a-input") as HTMLInputElement;
  const romBadge = document.getElementById("rom-badge") as HTMLElement;
  const calcShell = document.getElementById("calc-shell") as HTMLElement;
  const dbgPanelEl = document.getElementById("debugger-panel") as HTMLElement;
  const usbModal = document.getElementById("usb-modal") as HTMLDialogElement;
  const filesModalEl = document.getElementById("files-modal") as HTMLDialogElement;
  const slotsModalEl = document.getElementById("slots-modal") as HTMLDialogElement;
  const shortcutsModalEl = document.getElementById("shortcuts-modal") as HTMLDialogElement;
  const linkModalEl = document.getElementById("link-modal") as HTMLDialogElement;
  const toastEl = document.getElementById("toast") as HTMLElement;

  let toastTimer = 0;
  function showToast(message: string, variant: "ok" | "error" = "ok") {
    toastEl.textContent = message;
    toastEl.classList.remove("hidden", "ok", "error");
    toastEl.classList.add(variant);
    window.clearTimeout(toastTimer);
    toastTimer = window.setTimeout(() => {
      toastEl.classList.add("hidden");
    }, 4500);
  }

  const lcd = new LcdRenderer(canvas);
  let paused = false;
  let speedMode: SpeedMode = 1;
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
  const dbgPanel = new DebuggerPanel(
    dbgPanelEl,
    emu,
    {
      isPaused: () => paused,
      setPaused: (v) => {
        paused = v;
      },
      refreshLcd: (force) => refreshLcd(force),
      syncBacklight: (force) => syncBacklight(force),
    },
    ac.signal,
  );
  const filesModal = new FilesModal(
    filesModalEl,
    emu,
    {
      syncRtc: syncRtcFromHost,
      refreshLcd: (force) => refreshLcd(force),
      syncBacklight: (force) => syncBacklight(force),
      unpause: () => {
        paused = false;
      },
      onMachineReset: () => dbgPanel.onMachineReset(),
      persistFlash: () => persistMachineIfUserRom(true),
      showToast,
    },
    ac.signal,
  );
  const slotsModal = new SlotsModal(
    slotsModalEl,
    emu,
    {
      getRomName: () => (emu.is_using_test_rom() ? "Test ROM" : currentRomName),
      captureThumbnail: () => lcd.captureThumbnailDataUrl(),
      syncRtc: syncRtcFromHost,
      resetLcdHistory: () => lcd.resetHistory(),
      refreshLcd: (force) => refreshLcd(force, false),
      syncBacklight: (force) => syncBacklight(force),
      onMachineReset: () => dbgPanel.onMachineReset(),
      persistAutoSave: () => persistMachineIfUserRom(false),
      showToast,
    },
    ac.signal,
  );
  const shortcutsModal = new ShortcutsModal(shortcutsModalEl, ac.signal);
  const serialLinkModal = new SerialLinkModal(linkModalEl, emu, ac.signal);
  const keyButtons = new Map<string, HTMLButtonElement>();
  // True multi-touch tracking keyed by pointerId so simultaneous presses (e.g. SHIFT + key) work cleanly
  const activePointers = new Map<number, { key: CalcKey; btn: HTMLButtonElement }>();
  const activePcKeys = new Map<string, CalcKey>();

  const isKeyCurrentlyHeld = (keyId: string): boolean => {
    for (const p of activePointers.values()) {
      if (p.key.id === keyId) return true;
    }
    for (const k of activePcKeys.values()) {
      if (k.id === keyId) return true;
    }
    return false;
  };

  for (const k of ALL_KEYS) {
    const btn = document.querySelector<HTMLButtonElement>(`[data-key-id="${k.id}"]`);
    if (!btn) continue;

    const press = (e: PointerEvent) => {
      e.preventDefault();
      if (activePointers.has(e.pointerId)) return;
      try {
        btn.setPointerCapture(e.pointerId);
      } catch {
        // Ignore capture failure on synthetic or already-ended pointers
      }
      activePointers.set(e.pointerId, { key: k, btn });
      btn.classList.add("pressed");
      emu.set_key(k.row, k.col, true);
      if (e.pointerType === "touch" && typeof navigator.vibrate === "function") {
        navigator.vibrate(8);
      }
    };
    const release = (e: PointerEvent) => {
      const entry = activePointers.get(e.pointerId);
      if (!entry) return;
      activePointers.delete(e.pointerId);
      if (!isKeyCurrentlyHeld(entry.key.id)) {
        entry.btn.classList.remove("pressed");
        emu.set_key(entry.key.row, entry.key.col, false);
      }
    };

    btn.addEventListener("pointerdown", press, { signal: ac.signal });
    btn.addEventListener("pointerup", release, { signal: ac.signal });
    btn.addEventListener("pointercancel", release, { signal: ac.signal });
    btn.addEventListener("lostpointercapture", release, { signal: ac.signal });
    keyButtons.set(k.id, btn);
  }

  // Physical keyboard bindings
  const pcKeyMap = buildPcKeyMap();

  const isTypingInField = (): boolean => {
    const el = document.activeElement;
    return (
      el instanceof HTMLInputElement ||
      el instanceof HTMLTextAreaElement ||
      el instanceof HTMLSelectElement ||
      (el instanceof HTMLElement && el.isContentEditable)
    );
  };

  window.addEventListener(
    "keydown",
    (e) => {
      if (e.key === "?" && !e.ctrlKey && !e.metaKey && !e.altKey && !isTypingInField()) {
        if (shortcutsModalEl.open) {
          e.preventDefault();
          shortcutsModalEl.close();
          return;
        }
        if (!usbModal.open && !filesModalEl.open && !slotsModalEl.open && !linkModalEl.open) {
          e.preventDefault();
          closeMenus();
          shortcutsModal.open();
          return;
        }
      }

      if (
        usbModal.open ||
        filesModalEl.open ||
        slotsModalEl.open ||
        shortcutsModalEl.open ||
        linkModalEl.open ||
        isTypingInField()
      ) {
        return;
      }
      const mapped = pcKeyMap.get(e.key);
      if (!mapped) return;
      e.preventDefault();
      if (e.repeat) return;
      activePcKeys.set(e.key, mapped);
      emu.set_key(mapped.row, mapped.col, true);
      keyButtons.get(mapped.id)?.classList.add("pressed");
    },
    { signal: ac.signal },
  );

  window.addEventListener(
    "keyup",
    (e) => {
      const mapped = activePcKeys.get(e.key);
      if (!mapped) return;
      activePcKeys.delete(e.key);
      if (!isKeyCurrentlyHeld(mapped.id)) {
        emu.set_key(mapped.row, mapped.col, false);
        keyButtons.get(mapped.id)?.classList.remove("pressed");
      }
    },
    { signal: ac.signal },
  );

  window.addEventListener(
    "blur",
    () => {
      emu.clear_keys();
      for (const btn of keyButtons.values()) btn.classList.remove("pressed");
      activePcKeys.clear();
      activePointers.clear();
    },
    { signal: ac.signal },
  );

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
    lcd.resetHistory();
    refreshLcd(true, false);
    dbgPanel.onMachineReset();
  }

  async function loadRomFile(file: File) {
    const bytes = new Uint8Array(await file.arrayBuffer());
    await loadRomBytes(file.name, bytes);
  }

  async function loadG1aFile(file: File) {
    try {
      const bytes = new Uint8Array(await file.arrayBuffer());
      const meta = JSON.parse(emu.load_g1a(bytes)) as {
        internal_name?: string;
        version?: string;
      };
      const label = meta.internal_name?.trim() || file.name;
      currentRomName = file.name;
      syncRtcFromHost();
      paused = false;
      romBadge.textContent = `HLE · ${label}`;
      romBadge.classList.add("user-rom");
      lcd.resetHistory();
      syncBacklight(true);
      refreshLcd(true, false);
      dbgPanel.onMachineReset();
      showToast(`Running ${file.name} via HLE (no ROM)`, "ok");
    } catch (err) {
      showToast(`Failed to run ${file.name}: ${String(err)}`, "error");
    }
  }

  romInput.addEventListener("change", () => {
    const file = romInput.files?.[0];
    if (file) void loadRomFile(file);
    romInput.value = "";
  });

  g1aInput.addEventListener("change", () => {
    const file = g1aInput.files?.[0];
    if (file) void loadG1aFile(file);
    g1aInput.value = "";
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
    const files = e.dataTransfer?.files ? Array.from(e.dataTransfer.files) : [];
    if (files.length === 0) return;
    if (files.length === 1 && /\.shstate$/i.test(files[0].name)) {
      void slotsModal.importStateFile(files[0]);
    } else if (files.length === 1 && isRomFile(files[0])) {
      void loadRomFile(files[0]);
    } else if (
      files.length === 1 &&
      /\.(g1a|g2a)$/i.test(files[0].name) &&
      (emu.is_using_test_rom() || emu.is_hle_mode())
    ) {
      void loadG1aFile(files[0]);
    } else {
      void filesModal.installFiles(files, true);
    }
  });

  document.getElementById("btn-files")!.addEventListener("click", () => {
    closeMenus();
    filesModal.open();
  });

  // Topbar dropdown menus (ROM & More tools)
  const loadRomMenu = document.getElementById("load-rom-menu") as HTMLElement;
  const btnLoadRom = document.getElementById("btn-load-rom") as HTMLButtonElement;
  const loadRomDropdown = document.getElementById("load-rom-dropdown") as HTMLElement;
  const moreMenu = document.getElementById("more-menu") as HTMLElement;
  const btnMore = document.getElementById("btn-more") as HTMLButtonElement;
  const moreDropdown = document.getElementById("more-dropdown") as HTMLElement;

  const setLoadRomMenuOpen = (open: boolean) => {
    if (open) setMoreMenuOpen(false);
    loadRomDropdown.classList.toggle("hidden", !open);
    btnLoadRom.setAttribute("aria-expanded", String(open));
  };

  const setMoreMenuOpen = (open: boolean) => {
    if (open) {
      loadRomDropdown.classList.add("hidden");
      btnLoadRom.setAttribute("aria-expanded", "false");
    }
    moreDropdown.classList.toggle("hidden", !open);
    btnMore.setAttribute("aria-expanded", String(open));
  };

  const closeMenus = () => {
    setLoadRomMenuOpen(false);
    setMoreMenuOpen(false);
  };

  btnLoadRom.addEventListener("click", (e) => {
    e.stopPropagation();
    setLoadRomMenuOpen(loadRomDropdown.classList.contains("hidden"));
  });

  btnMore.addEventListener("click", (e) => {
    e.stopPropagation();
    setMoreMenuOpen(moreDropdown.classList.contains("hidden"));
  });

  document.addEventListener(
    "click",
    (e) => {
      const target = e.target as Node;
      if (!loadRomMenu.contains(target)) setLoadRomMenuOpen(false);
      if (!moreMenu.contains(target)) setMoreMenuOpen(false);
    },
    { signal: ac.signal },
  );

  document.addEventListener(
    "keydown",
    (e) => {
      if (e.key === "Escape") closeMenus();
    },
    { signal: ac.signal },
  );

  document.getElementById("btn-upload-rom")!.addEventListener("click", () => {
    setLoadRomMenuOpen(false);
    romInput.click();
  });

  document.getElementById("btn-run-g1a")!.addEventListener("click", () => {
    setLoadRomMenuOpen(false);
    g1aInput.click();
  });

  document.getElementById("btn-test-rom")!.addEventListener("click", () => {
    setLoadRomMenuOpen(false);
    emu.load_test_rom();
    syncRtcFromHost();
    romBadge.textContent = "Test ROM";
    romBadge.classList.remove("user-rom");
    lcd.resetHistory();
    refreshLcd(true, false);
    dbgPanel.onMachineReset();
  });

  document.getElementById("btn-save-state")!.addEventListener("click", async () => {
    setLoadRomMenuOpen(false);
    await persistMachineIfUserRom(true);
    showToast("Saved current state", "ok");
  });

  document.getElementById("btn-save-slots")!.addEventListener("click", () => {
    setLoadRomMenuOpen(false);
    slotsModal.open();
  });

  document.getElementById("btn-clear-storage")!.addEventListener("click", async () => {
    setLoadRomMenuOpen(false);
    if (!window.confirm("Clear saved ROM, flash, savestate, and all save slots from this browser?")) {
      return;
    }
    emu.load_test_rom();
    syncRtcFromHost();
    romBadge.textContent = "Test ROM";
    romBadge.classList.remove("user-rom");
    lcd.resetHistory();
    refreshLcd(true, false);
    dbgPanel.onMachineReset();
    await runExclusiveStorageOp(() => clearAllSaved()).catch((err) => console.warn(err));
  });

  document.getElementById("btn-download-rom")!.addEventListener("click", () => {
    closeMenus();
    const bytes = emu.export_flash();
    const filename = emu.is_using_test_rom() ? "test-rom.rom" : currentRomName;
    const blob = new Blob([bytes as BlobPart], { type: "application/octet-stream" });
    downloadBlob(blob, filename);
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
    closeMenus();
    emu.reset();
    syncRtcFromHost();
    void runExclusiveStorageOp(() => clearSavedState()).catch(() => {});
    lcd.resetHistory();
    refreshLcd(true, false);
    dbgPanel.onMachineReset();
  });

  // Speed selector (1×, 2×, 4×, Max)
  const speedButtons = Array.from(
    document.querySelectorAll<HTMLButtonElement>("#speed-control .seg-btn"),
  );
  for (const btn of speedButtons) {
    btn.addEventListener("click", () => {
      const raw = btn.dataset.speed;
      speedMode = raw === "max" ? "max" : ((Number(raw) || 1) as 1 | 2 | 4);
      for (const other of speedButtons) {
        other.classList.toggle("active", other === btn);
      }
    });
  }

  // More menu status indicators (Grayscale LCD + Serial Link + GIF Recorder + Mobile Debugger)
  const moreStatusDot = document.getElementById("more-status-dot") as HTMLElement;
  const btnGrayscale = document.getElementById("btn-grayscale") as HTMLButtonElement;
  const grayscalePill = document.getElementById("grayscale-pill") as HTMLElement;
  const btnRecordGif = document.getElementById("btn-record-gif") as HTMLButtonElement;
  const recordGifLabel = document.getElementById("record-gif-label") as HTMLElement;
  const recordGifPill = document.getElementById("record-gif-pill") as HTMLElement;
  const btnRecIndicator = document.getElementById("btn-rec-indicator") as HTMLButtonElement;
  const recTimerEl = document.getElementById("rec-timer") as HTMLElement;
  const linkPill = document.getElementById("link-pill") as HTMLElement;
  const btnDebugToggle = document.getElementById("btn-debug-toggle") as HTMLButtonElement;
  const btnDebugMobile = document.getElementById("btn-debug-mobile") as HTMLButtonElement;
  const debugMobilePill = document.getElementById("debug-mobile-pill") as HTMLElement;

  const gifRecorder = new GifRecorder();
  let lastRecSec = -1;

  let lastLinkActive = false;
  const syncMoreStatusDot = () => {
    const grayOn = lcd.getMode() === "grayscale";
    const recOn = gifRecorder.isRecording();
    moreStatusDot.classList.toggle("hidden", !grayOn && !lastLinkActive && !recOn);
    moreStatusDot.classList.toggle("rec", recOn);
  };

  const syncRecordingUi = (now = performance.now()) => {
    const recOn = gifRecorder.isRecording();
    btnRecIndicator.classList.toggle("hidden", !recOn);
    recordGifPill.classList.toggle("hidden", !recOn);
    recordGifLabel.textContent = recOn ? "Stop GIF Recording" : "Record GIF";
    if (recOn) {
      const sec = Math.floor(gifRecorder.getElapsedMs(now) / 1000);
      lastRecSec = sec;
      recTimerEl.textContent = formatRecordingDuration(sec * 1000);
    } else {
      lastRecSec = -1;
      recTimerEl.textContent = "0:00";
    }
    syncMoreStatusDot();
  };

  const startGifRecording = () => {
    const now = performance.now();
    gifRecorder.start(lcd.getCurrentFrame(), now);
    syncRecordingUi(now);
    showToast("Recording LCD GIF…", "ok");
  };

  const stopGifRecording = (reason?: "limit") => {
    const now = performance.now();
    let result;
    try {
      result = gifRecorder.stop(now);
    } catch (err) {
      syncRecordingUi(now);
      showToast(`GIF recording failed: ${String(err)}`, "error");
      return;
    }
    syncRecordingUi(now);
    if (!result) return;
    const filename = `sh7305-lcd-${formatFileTimestamp()}.gif`;
    downloadBlob(result.blob, filename);
    const framesLabel = `${result.frameCount} frame${result.frameCount === 1 ? "" : "s"}`;
    const prefix = reason === "limit" ? "Frame limit reached — saved" : "Saved";
    showToast(`${prefix} ${filename} (${framesLabel}, ${formatBytes(result.bytes.length)})`, "ok");
  };

  btnRecordGif.addEventListener("click", () => {
    closeMenus();
    if (gifRecorder.isRecording()) {
      stopGifRecording();
    } else {
      startGifRecording();
    }
  });
  btnRecIndicator.addEventListener("click", () => {
    closeMenus();
    stopGifRecording();
  });

  const syncGrayscaleUi = () => {
    const enabled = lcd.getMode() === "grayscale";
    btnGrayscale.setAttribute("aria-checked", String(enabled));
    grayscalePill.textContent = enabled ? "On" : "Off";
    grayscalePill.classList.toggle("on", enabled);
    syncMoreStatusDot();
  };
  syncGrayscaleUi();
  btnGrayscale.addEventListener("click", () => {
    const next = lcd.getMode() === "grayscale" ? "crisp" : "grayscale";
    lcd.setMode(next);
    syncGrayscaleUi();
    refreshLcd(true, false);
    closeMenus();
    showToast(
      next === "grayscale" ? "Grayscale LCD blending enabled" : "Crisp monochrome LCD enabled",
      "ok",
    );
  });

  // Download 128×64 LCD screenshot PNG and copy to clipboard when supported
  document.getElementById("btn-screenshot")!.addEventListener("click", async () => {
    closeMenus();
    try {
      const blobPromise = lcd.capturePngBlob();
      const copyPromise =
        typeof navigator.clipboard?.write === "function" && typeof ClipboardItem === "function"
          ? navigator.clipboard
              .write([new ClipboardItem({ "image/png": blobPromise })])
              .then(
                () => true,
                () => false,
              )
          : Promise.resolve(false);
      const blob = await blobPromise;
      const filename = `sh7305-lcd-${formatFileTimestamp()}.png`;
      downloadBlob(blob, filename);
      const copied = await copyPromise;
      showToast(copied ? `Saved ${filename} & copied to clipboard` : `Saved ${filename}`, "ok");
    } catch (err) {
      showToast(`Screenshot failed: ${String(err)}`, "error");
    }
  });

  // Virtual 3-pin serial link (SCIF0) modal
  document.getElementById("btn-link")!.addEventListener("click", () => {
    closeMenus();
    serialLinkModal.open();
  });

  // Keyboard shortcuts cheat sheet
  document.getElementById("btn-shortcuts")!.addEventListener("click", () => {
    closeMenus();
    shortcutsModal.open();
  });

  // Debugger toggle (desktop topbar button + mobile More menu item)
  const toggleDebugger = () => {
    const nextVisible = !dbgPanel.isVisible();
    dbgPanel.setVisible(nextVisible);
    btnDebugToggle.classList.toggle("active", nextVisible);
    btnDebugMobile.setAttribute("aria-checked", String(nextVisible));
    debugMobilePill.textContent = nextVisible ? "On" : "Off";
    debugMobilePill.classList.toggle("on", nextVisible);
    fitCalculator();
  };
  btnDebugToggle.addEventListener("click", () => {
    closeMenus();
    toggleDebugger();
  });
  btnDebugMobile.addEventListener("click", () => {
    closeMenus();
    toggleDebugger();
  });

  // PWA install prompt entry in More menu
  const btnInstallPwa = document.getElementById("btn-install-pwa") as HTMLButtonElement;
  onInstallAvailable((available) => {
    btnInstallPwa.classList.toggle("hidden", !available);
  }, ac.signal);
  onAppInstalled(() => {
    showToast("SH7305 Calculator installed", "ok");
  }, ac.signal);
  btnInstallPwa.addEventListener("click", async () => {
    closeMenus();
    const outcome = await promptInstall();
    if (outcome === "accepted") {
      showToast("Installing SH7305 Calculator…", "ok");
    }
  });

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
    if (emu.is_using_test_rom() || emu.is_hle_mode()) return Promise.resolve();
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

  function syncBacklight(forceRender = false) {
    const effective = emu.is_lcd_on() && emu.is_backlight_on();
    if (effective !== lastEffectiveBacklight || forceRender) {
      lastEffectiveBacklight = effective;
      lcd.setBacklight(effective);
      lcdBezel.classList.toggle("backlit", effective);
      refreshLcd(true, false);
    }
  }

  function refreshLcd(force = false, sample = true) {
    const dirty = emu.take_lcd_dirty();
    if (!force && !dirty) return;
    const fb = emu.framebuffer();
    const bgCss = lcd.render(fb, emu.is_lcd_on(), emu.lcd_contrast(), sample);
    lcdBezel.style.setProperty("--lcd-bg", bgCss);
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
      // Pace down while a key is physically held in high-speed modes so a normal
      // tap does not trigger Casio OS key auto-repeat across menus.
      const keyHeld = activePcKeys.size > 0 || activePointers.size > 0;
      if (speedMode === "max" && !keyHeld) {
        const deadline = performance.now() + MAX_SPEED_BUDGET_MS;
        const chunkCycles = Math.max(10_000, Math.round((4 / 1000) * emu.cpu_hz()));
        do {
          const stopReason = emu.step_cycles_debug(chunkCycles);
          if (stopReason) {
            dbgPanel.notifyStop(stopReason);
            break;
          }
        } while (!paused && performance.now() < deadline);
      } else {
        const effectiveSpeed =
          speedMode === "max" ? 1 : keyHeld && speedMode > 2 ? 2 : speedMode;
        const cycles = Math.round((dtMs / 1000) * emu.cpu_hz() * effectiveSpeed);
        if (cycles > 0) {
          const stopReason = emu.step_cycles_debug(cycles);
          if (stopReason) {
            dbgPanel.notifyStop(stopReason);
          }
        }
      }
      syncBacklight(false);
      refreshLcd(lcd.getMode() === "grayscale", true);
      serialLinkModal.tick();
      const linked = serialLinkModal.isLinked();
      if (linked !== lastLinkActive) {
        lastLinkActive = linked;
        linkPill.classList.toggle("hidden", !linked);
        syncMoreStatusDot();
      }
      if (dbgPanel.isVisible() && frameCount % 6 === 0) {
        dbgPanel.refresh(false);
      }
    } else {
      serialLinkModal.tick();
      const linked = serialLinkModal.isLinked();
      if (linked !== lastLinkActive) {
        lastLinkActive = linked;
        linkPill.classList.toggle("hidden", !linked);
        syncMoreStatusDot();
      }
    }
    if (gifRecorder.isRecording()) {
      const outcome = gifRecorder.captureIfChanged(lcd.getCurrentFrame(), now);
      if (outcome === "limit_reached") {
        stopGifRecording("limit");
      } else {
        const sec = Math.floor(gifRecorder.getElapsedMs(now) / 1000);
        if (sec !== lastRecSec) {
          lastRecSec = sec;
          recTimerEl.textContent = formatRecordingDuration(sec * 1000);
        }
      }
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
