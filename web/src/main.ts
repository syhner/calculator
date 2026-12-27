import { AddinsModal } from "./addins";
import {
  EmuClient,
  type EmuFrameEvent,
  type RewindEntryMeta,
  type RewindStatus,
  type SpeedMode,
} from "./emu-client";
import {
  ALL_KEYS,
  buildPcKeyMap,
  resolveDpadDirection,
  type CalcKey,
  type DpadDirection,
} from "./keypad";
import { DebuggerPanel } from "./debugger";
import { FilesModal, isRomFile } from "./files";
import { GifRecorder } from "./gif";
import { LcdRenderer } from "./lcd";
import { SerialLinkModal } from "./link";
import { MacrosModal } from "./macros";
import {
  type InstallMode,
  onAppInstalled,
  onInstallModeChange,
  promptInstall,
  registerPwa,
} from "./pwa";
import { ShortcutsModal } from "./shortcuts";
import { SlotsModal } from "./slots";
import {
  clearAllSaved,
  clearSavedState,
  loadHleSession,
  loadSavedRam,
  loadSavedRom,
  loadSavedState,
  replaceRom,
  saveHleSession,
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
import { VirtualUsbModal } from "./virtual-usb";

const FLASH_PERSIST_DEBOUNCE_MS = 1200;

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

function formatBytes(n: number): string {
  if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(2)} MiB`;
  if (n >= 1024) return `${(n / 1024).toFixed(1)} KiB`;
  return `${n} B`;
}

function formatRewindClock(timestampMs: number): string {
  const d = new Date(timestampMs);
  const pad = (n: number) => String(n).padStart(2, "0");
  const tenths = Math.floor(d.getMilliseconds() / 100);
  return `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}.${tenths}`;
}

function formatRelativeAgo(timestampMs: number, now = Date.now()): string {
  const diffMs = Math.max(0, now - timestampMs);
  if (diffMs < 500) return "just now";
  if (diffMs < 60_000) return `${(diffMs / 1000).toFixed(1)}s ago`;
  const mins = Math.floor(diffMs / 60_000);
  const secs = Math.floor((diffMs % 60_000) / 1000);
  return `${mins}m ${secs}s ago`;
}

function formatCycles(cycles: number): string {
  if (cycles >= 1_000_000) return `${(cycles / 1_000_000).toFixed(2)}M cyc`;
  if (cycles >= 1_000) return `${(cycles / 1_000).toFixed(1)}k cyc`;
  return `${cycles} cyc`;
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
  const emu = await EmuClient.create();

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
  const macrosModalEl = document.getElementById("macros-modal") as HTMLDialogElement;
  const vusbModalEl = document.getElementById("vusb-modal") as HTMLDialogElement;
  const addinsModalEl = document.getElementById("addins-modal") as HTMLDialogElement;
  const rewindModalEl = document.getElementById("rewind-modal") as HTMLDialogElement;
  const installModalEl = document.getElementById("install-modal") as HTMLDialogElement;
  const installIosSafariNote = document.getElementById("install-ios-safari-note") as HTMLElement;
  const installCloseBtn = document.getElementById("install-close") as HTMLButtonElement;
  const installDoneBtn = document.getElementById("install-done") as HTMLButtonElement;
  const toastEl = document.getElementById("toast") as HTMLElement;

  // Rewind & More-menu status controls
  const btnRewind = document.getElementById("btn-rewind") as HTMLButtonElement;
  const rewindBadge = document.getElementById("rewind-badge") as HTMLElement;
  const btnRewindTimeline = document.getElementById("btn-rewind-timeline") as HTMLButtonElement;
  const rewindMenuPill = document.getElementById("rewind-menu-pill") as HTMLElement;
  const rewindSlider = document.getElementById("rewind-slider") as HTMLInputElement;
  const rewindStartLabel = document.getElementById("rewind-start-label") as HTMLElement;
  const rewindCountLabel = document.getElementById("rewind-count-label") as HTMLElement;
  const rewindEndLabel = document.getElementById("rewind-end-label") as HTMLElement;
  const rewindMeta = document.getElementById("rewind-meta") as HTMLElement;
  const rewindJumpBtn = document.getElementById("rewind-jump") as HTMLButtonElement;
  const rewindClearBtn = document.getElementById("rewind-clear") as HTMLButtonElement;
  const rewindCloseBtn = document.getElementById("rewind-close") as HTMLButtonElement;
  const rewindDoneBtn = document.getElementById("rewind-done") as HTMLButtonElement;

  const moreStatusDot = document.getElementById("more-status-dot") as HTMLElement;
  const btnGrayscale = document.getElementById("btn-grayscale") as HTMLButtonElement;
  const grayscalePill = document.getElementById("grayscale-pill") as HTMLElement;
  const btnRecordGif = document.getElementById("btn-record-gif") as HTMLButtonElement;
  const recordGifLabel = document.getElementById("record-gif-label") as HTMLElement;
  const recordGifPill = document.getElementById("record-gif-pill") as HTMLElement;
  const btnRecIndicator = document.getElementById("btn-rec-indicator") as HTMLButtonElement;
  const recTimerEl = document.getElementById("rec-timer") as HTMLElement;
  const btnMacroIndicator = document.getElementById("btn-macro-indicator") as HTMLButtonElement;
  const macroIndLabel = document.getElementById("macro-ind-label") as HTMLElement;
  const btnMacros = document.getElementById("btn-macros") as HTMLButtonElement;
  const macrosPill = document.getElementById("macros-pill") as HTMLElement;
  const btnVusb = document.getElementById("btn-vusb") as HTMLButtonElement;
  const vusbPill = document.getElementById("vusb-pill") as HTMLElement;
  const linkPill = document.getElementById("link-pill") as HTMLElement;
  const btnDebugToggle = document.getElementById("btn-debug-toggle") as HTMLButtonElement;
  const btnDebugMobile = document.getElementById("btn-debug-mobile") as HTMLButtonElement;
  const debugMobilePill = document.getElementById("debug-mobile-pill") as HTMLElement;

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
  const gifRecorder = new GifRecorder();
  let paused = false;
  let lastEffectiveBacklight = false;
  let currentRomName = "rom.bin";
  let hasSavedUserRom = false;
  let currentHleLabel = "";
  let currentHleBytes: Uint8Array | null = null;
  let lastRecSec = -1;
  let lastLinkActive = false;
  let lastVbusAttached = false;
  let lastRewindCount = -1;
  let macroRecording = false;
  let macroPlaying = false;

  const setPaused = (v: boolean) => {
    paused = v;
    void emu.setPaused(v);
  };

  const syncRtcFromHost = () => {
    const now = new Date();
    void emu.set_rtc_datetime(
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

  // Restore locally saved ROM (including modified NOR flash `fls0`) + full savestate if present,
  // or resume a saved no-ROM HLE `.g1a` session when no Casio ROM is stored.
  try {
    const savedRom = await loadSavedRom();
    if (savedRom && savedRom.bytes.length > 0) {
      hasSavedUserRom = true;
      currentRomName = savedRom.name;
      await emu.load_rom(savedRom.bytes);
      romBadge.textContent = savedRom.name;
      romBadge.classList.add("user-rom");
      const savedState = await loadSavedState();
      if (savedState && savedState.length > 0 && (await emu.import_state(savedState))) {
        syncRtcFromHost();
      } else {
        const savedRam = await loadSavedRam();
        if (savedRam && savedRam.length > 0) {
          await emu.import_ram(savedRam);
        }
        syncRtcFromHost();
      }
    } else {
      const savedHle = await loadHleSession();
      if (savedHle && savedHle.g1a.length > 0) {
        currentRomName = savedHle.name;
        currentHleLabel = savedHle.label;
        currentHleBytes = savedHle.g1a;
        let restored = false;
        if (savedHle.flash.length > 0 && savedHle.state.length > 0) {
          await emu.load_rom(savedHle.flash);
          restored = await emu.import_state(savedHle.state);
        }
        if (!restored) {
          await emu.load_g1a(savedHle.g1a);
        }
        romBadge.textContent = `HLE · ${savedHle.label}`;
        romBadge.classList.add("user-rom");
        syncRtcFromHost();
      }
    }
  } catch (err) {
    console.warn("IndexedDB restore skipped:", err);
  }

  const syncMoreStatusDot = () => {
    const grayOn = lcd.getMode() === "grayscale";
    const gifRecOn = gifRecorder.isRecording();
    const macroActive = macroRecording || macroPlaying;
    const anyActive = grayOn || lastLinkActive || gifRecOn || lastVbusAttached || macroActive;
    moreStatusDot.classList.toggle("hidden", !anyActive);
    moreStatusDot.classList.toggle("rec", gifRecOn || macroRecording);
  };

  const syncVbusUi = (connected: boolean) => {
    lastVbusAttached = connected;
    vusbPill.classList.toggle("hidden", !connected);
    vusbPill.classList.toggle("on", connected);
    syncMoreStatusDot();
  };

  function applyFrameDisplay(frame: EmuFrameEvent, forceRender = false, sample = true): void {
    const effective = frame.lcdOn && frame.backlightOn;
    let backlightChanged = false;
    if (effective !== lastEffectiveBacklight) {
      lastEffectiveBacklight = effective;
      lcd.setBacklight(effective);
      lcdBezel.classList.toggle("backlit", effective);
      backlightChanged = true;
    }

    const shouldRender =
      forceRender ||
      backlightChanged ||
      frame.lcdDirty ||
      frame.forced ||
      lcd.getMode() === "grayscale";
    if (shouldRender) {
      const bgCss = lcd.render(
        frame.framebuffer,
        frame.lcdOn,
        frame.lcdContrast,
        sample && !forceRender && !backlightChanged,
      );
      lcdBezel.style.setProperty("--lcd-bg", bgCss);
    }
  }

  function syncBacklight(forceRender = false) {
    const last = emu.lastFrame;
    if (!last) {
      if (forceRender) void emu.forceFrame();
      return;
    }
    const effective = last.lcdOn && last.backlightOn;
    if (effective !== lastEffectiveBacklight || forceRender) {
      lastEffectiveBacklight = effective;
      lcd.setBacklight(effective);
      lcdBezel.classList.toggle("backlit", effective);
      const bgCss = lcd.render(last.framebuffer, last.lcdOn, last.lcdContrast, false);
      lcdBezel.style.setProperty("--lcd-bg", bgCss);
    }
  }

  function refreshLcd(force = false, sample = false) {
    const last = emu.lastFrame;
    if (last && (force || last.lcdDirty)) {
      const bgCss = lcd.render(last.framebuffer, last.lcdOn, last.lcdContrast, sample);
      lcdBezel.style.setProperty("--lcd-bg", bgCss);
    }
    if (force) {
      void emu.forceFrame();
    }
  }

  function refreshLcdFromLast(sample = false) {
    const last = emu.lastFrame;
    if (!last) return;
    const bgCss = lcd.render(last.framebuffer, last.lcdOn, last.lcdContrast, sample);
    lcdBezel.style.setProperty("--lcd-bg", bgCss);
  }

  // Serialize IndexedDB writes and pair savestate + dirty NOR flash (`fls0`) in one transaction.
  let storageEpoch = 0;
  let flashDirty = false;
  let storageTail: Promise<void> = Promise.resolve();
  let storageInFlight = false;
  let persistPending = false;
  let persistDebounceTimer = 0;

  const finishStorageTask = (done: Promise<void>) => {
    if (storageTail !== done) return;
    storageInFlight = false;
    if (persistPending) {
      persistPending = false;
      void persistMachineIfUserRom(false);
    }
  };

  const runExclusiveStorageOp = (op: () => Promise<void>): Promise<void> => {
    window.clearTimeout(persistDebounceTimer);
    persistDebounceTimer = 0;
    storageEpoch++;
    flashDirty = false;
    persistPending = false;
    storageInFlight = true;
    const run = storageTail.then(op, op);
    const done = run.finally(() => finishStorageTask(done));
    storageTail = done;
    return run;
  };

  const canAutoPersist = (): boolean => {
    if (emu.isUsingTestRom()) return false;
    if (emu.isHleMode()) {
      return !hasSavedUserRom && currentHleBytes !== null;
    }
    return true;
  };

  const persistMachineIfUserRom = (forceFlash = false): Promise<void> => {
    if (!canAutoPersist()) return Promise.resolve();
    if (forceFlash) {
      flashDirty = true;
    }
    if (storageInFlight) {
      persistPending = true;
      return storageTail;
    }

    const epoch = storageEpoch;
    const includeFlash = flashDirty;
    const isHle = emu.isHleMode();
    const hleBytes = currentHleBytes;
    const hleLabel = currentHleLabel;
    const romName = currentRomName;
    flashDirty = false;
    storageInFlight = true;

    const run = (async () => {
      const stateBytes = await emu.export_state();
      if (epoch !== storageEpoch) return;
      if (isHle) {
        if (!hleBytes) return;
        const flashBytes = await emu.export_flash();
        if (epoch !== storageEpoch) return;
        await saveHleSession({
          name: romName,
          label: hleLabel,
          g1a: hleBytes,
          flash: flashBytes,
          state: stateBytes,
        });
        return;
      }
      const romSnapshot = includeFlash
        ? { name: romName, bytes: await emu.export_flash() }
        : undefined;
      if (epoch !== storageEpoch) return;
      await saveSnapshot(stateBytes, romSnapshot);
    })().catch(() => {
      if (includeFlash && epoch === storageEpoch) {
        flashDirty = true;
      }
    });
    const done = run.finally(() => finishStorageTask(done));
    storageTail = done;
    return run;
  };

  const schedulePersist = () => {
    if (!canAutoPersist()) return;
    window.clearTimeout(persistDebounceTimer);
    persistDebounceTimer = window.setTimeout(() => {
      persistDebounceTimer = 0;
      void persistMachineIfUserRom(false);
    }, FLASH_PERSIST_DEBOUNCE_MS);
  };

  // Bind panels & modals
  const ac = new AbortController();
  const dbgPanel = new DebuggerPanel(
    dbgPanelEl,
    emu,
    {
      isPaused: () => paused,
      setPaused,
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
      unpause: () => setPaused(false),
      onMachineReset: () => dbgPanel.onMachineReset(),
      persistFlash: () => persistMachineIfUserRom(true),
      showToast,
    },
    ac.signal,
  );
  const addinsModal = new AddinsModal(
    addinsModalEl,
    {
      runG1a: (bytes, filename, displayName) => loadG1aBytes(bytes, filename, displayName),
      installToFls0: async (bytes, filename) => {
        const copy = new Uint8Array(bytes.byteLength);
        copy.set(bytes);
        await filesModal.installFiles([new File([copy.buffer], filename)], false);
      },
      canInstallToFls0: () => !emu.isUsingTestRom() && !emu.isHleMode(),
      openUploadG1a: () => g1aInput.click(),
      showToast,
    },
    ac.signal,
  );
  const slotsModal = new SlotsModal(
    slotsModalEl,
    emu,
    {
      getRomName: () => (emu.isUsingTestRom() ? "Test ROM" : currentRomName),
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
  const macrosModal = new MacrosModal(
    macrosModalEl,
    {
      setKey: (row, col, pressed) => emu.setKey(row, col, pressed),
      clearKeys: () => emu.clearKeys(),
      showToast,
      onStateChange: ({ recording, playing }) => {
        macroRecording = recording;
        macroPlaying = playing;
        const active = recording || playing;
        btnMacroIndicator.classList.toggle("hidden", !active);
        btnMacroIndicator.classList.toggle("playing", playing && !recording);
        macroIndLabel.textContent = recording ? "REC" : "PLAY";
        btnMacroIndicator.title = recording
          ? "Stop macro recording and open script"
          : "Stop macro playback";
        macrosPill.classList.toggle("hidden", !active);
        macrosPill.classList.toggle("rec", recording);
        macrosPill.classList.toggle("on", playing && !recording);
        macrosPill.textContent = recording ? "REC" : "PLAY";
        syncMoreStatusDot();
      },
    },
    ac.signal,
  );
  const vusbModal = new VirtualUsbModal(
    vusbModalEl,
    emu,
    {
      onVbusChange: (connected) => {
        syncVbusUi(connected);
      },
      onFlashChanged: async () => {
        await persistMachineIfUserRom(true);
      },
      showToast,
    },
    ac.signal,
  );

  // Rewind controls & Timeline modal
  let rewindSnapshot: RewindStatus | null = null;
  let rewindBusy = false;

  const updateRewindUi = (count: number) => {
    lastRewindCount = count;
    btnRewind.disabled = count === 0;
    rewindBadge.textContent = String(count);
    rewindBadge.classList.toggle("hidden", count === 0);
    rewindMenuPill.textContent = String(count);
    rewindMenuPill.classList.toggle("hidden", count === 0);
    dbgPanel.updateRewindCount(count);
  };

  const formatRewindLabel = (label: string): string => {
    switch (label) {
      case "key":
        return "key press";
      case "display":
        return "display change";
      case "step":
        return "debug step";
      case "init":
        return "initial state";
      case "manual":
        return "manual";
      default:
        return label;
    }
  };

  const renderRewindEntryMeta = (status: RewindStatus, idx: number) => {
    rewindMeta.innerHTML = "";
    const entry: RewindEntryMeta | undefined = status.entries[idx];
    if (!entry) {
      rewindMeta.textContent = "No rewind checkpoints captured yet.";
      return;
    }

    const primary = document.createElement("div");
    primary.className = "rewind-meta-primary";
    primary.textContent = `Checkpoint #${idx + 1} / ${status.count} · ${formatRewindClock(entry.timestampMs)} (${formatRelativeAgo(entry.timestampMs)})`;

    const secondary = document.createElement("div");
    secondary.className = "rewind-meta-secondary";
    secondary.textContent = `${formatCycles(entry.cycles)} · ${formatRewindLabel(entry.label)} · ${formatBytes(entry.bytes)} (${formatBytes(status.totalBytes)} total)`;

    rewindMeta.append(primary, secondary);
  };

  const renderRewindModalStatus = (status: RewindStatus) => {
    rewindSnapshot = status;
    const count = status.count;
    rewindCountLabel.textContent = `${count} checkpoint${count === 1 ? "" : "s"}`;

    if (count === 0) {
      rewindSlider.min = "0";
      rewindSlider.max = "0";
      rewindSlider.value = "0";
      rewindSlider.disabled = true;
      rewindStartLabel.textContent = "Oldest";
      rewindEndLabel.textContent = "Newest";
      rewindJumpBtn.disabled = true;
      rewindClearBtn.disabled = true;
      rewindMeta.textContent =
        "No rewind checkpoints captured yet. Run the calculator to build rewind history.";
      return;
    }

    const lastIdx = count - 1;
    rewindSlider.min = "0";
    rewindSlider.max = String(lastIdx);
    rewindSlider.value = String(lastIdx);
    rewindSlider.disabled = false;
    rewindStartLabel.textContent = formatRewindClock(status.entries[0]!.timestampMs);
    rewindEndLabel.textContent = formatRewindClock(status.entries[lastIdx]!.timestampMs);
    rewindJumpBtn.disabled = false;
    rewindClearBtn.disabled = false;
    renderRewindEntryMeta(status, lastIdx);
  };

  const performQuickRewind = async () => {
    if (rewindBusy) return;
    rewindBusy = true;
    try {
      const res = await emu.rewindBack(1);
      updateRewindUi(res.status.count);
      if (!res.restored || !res.entry) {
        showToast("No earlier rewind checkpoint available", "error");
        return;
      }
      lcd.resetHistory();
      syncRtcFromHost();
      if (dbgPanel.isVisible()) {
        dbgPanel.refresh(true);
      }
      showToast(
        `Rewound to ${formatRewindLabel(res.entry.label)} · ${formatRewindClock(res.entry.timestampMs)} (${formatCycles(res.entry.cycles)})`,
        "ok",
      );
    } catch (err) {
      showToast(`Rewind failed: ${String(err)}`, "error");
    } finally {
      rewindBusy = false;
    }
  };

  const openRewindModal = async () => {
    try {
      const status = await emu.rewindStatus();
      updateRewindUi(status.count);
      renderRewindModalStatus(status);
      if (!rewindModalEl.open) {
        rewindModalEl.showModal();
      }
    } catch (err) {
      showToast(`Could not load rewind timeline: ${String(err)}`, "error");
    }
  };

  btnRewind.addEventListener("click", () => {
    closeMenus();
    void performQuickRewind();
  });

  btnRewindTimeline.addEventListener("click", () => {
    closeMenus();
    void openRewindModal();
  });

  rewindSlider.addEventListener(
    "input",
    () => {
      if (!rewindSnapshot) return;
      renderRewindEntryMeta(rewindSnapshot, Number(rewindSlider.value));
    },
    { signal: ac.signal },
  );

  rewindJumpBtn.addEventListener(
    "click",
    async () => {
      if (!rewindSnapshot || rewindSnapshot.count === 0) return;
      const idx = Number(rewindSlider.value);
      rewindJumpBtn.disabled = true;
      try {
        const res = await emu.rewindJump(idx);
        updateRewindUi(res.status.count);
        if (!res.restored || !res.entry) {
          showToast("Could not restore selected checkpoint", "error");
          renderRewindModalStatus(res.status);
          return;
        }
        lcd.resetHistory();
        syncRtcFromHost();
        if (dbgPanel.isVisible()) {
          dbgPanel.refresh(true);
        }
        rewindModalEl.close();
        showToast(
          `Jumped to checkpoint #${idx + 1} (${formatRewindClock(res.entry.timestampMs)})`,
          "ok",
        );
      } catch (err) {
        showToast(`Rewind jump failed: ${String(err)}`, "error");
      } finally {
        rewindJumpBtn.disabled = !rewindSnapshot || rewindSnapshot.count === 0;
      }
    },
    { signal: ac.signal },
  );

  rewindClearBtn.addEventListener(
    "click",
    async () => {
      try {
        const status = await emu.rewindClear();
        updateRewindUi(status.count);
        renderRewindModalStatus(status);
        showToast("Cleared rewind history", "ok");
      } catch (err) {
        showToast(`Failed to clear rewind history: ${String(err)}`, "error");
      }
    },
    { signal: ac.signal },
  );

  const closeRewindModal = () => {
    if (rewindModalEl.open) rewindModalEl.close();
  };
  rewindCloseBtn.addEventListener("click", closeRewindModal, { signal: ac.signal });
  rewindDoneBtn.addEventListener("click", closeRewindModal, { signal: ac.signal });
  rewindModalEl.addEventListener(
    "click",
    (e) => {
      if (e.target === rewindModalEl) closeRewindModal();
    },
    { signal: ac.signal },
  );

  // Bind pointer handlers to the pre-rendered keypad buttons
  const keyButtons = new Map<string, HTMLButtonElement>();
  const keyById = new Map<string, CalcKey>();
  // True multi-touch tracking keyed by pointerId so simultaneous presses (e.g. SHIFT + key) work cleanly
  const activePointers = new Map<number, { key: CalcKey; btn: HTMLButtonElement }>();
  const activeDpadPointers = new Set<number>();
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

  const pressPointerKey = (
    pointerId: number,
    k: CalcKey,
    btn: HTMLButtonElement,
    pointerType: string,
    vibrateMs = 8,
  ) => {
    const wasHeld = isKeyCurrentlyHeld(k.id);
    activePointers.set(pointerId, { key: k, btn });
    if (!wasHeld) {
      btn.classList.add("pressed");
      emu.setKey(k.row, k.col, true);
      macrosModal.recordKey(k.row, k.col, true);
    }
    if (pointerType === "touch" && vibrateMs > 0 && typeof navigator.vibrate === "function") {
      navigator.vibrate(vibrateMs);
    }
  };

  const releasePointerKey = (pointerId: number) => {
    const entry = activePointers.get(pointerId);
    if (!entry) return;
    activePointers.delete(pointerId);
    if (!isKeyCurrentlyHeld(entry.key.id)) {
      entry.btn.classList.remove("pressed");
      emu.setKey(entry.key.row, entry.key.col, false);
      macrosModal.recordKey(entry.key.row, entry.key.col, false);
    }
  };

  for (const k of ALL_KEYS) {
    keyById.set(k.id, k);
    const btn = document.querySelector<HTMLButtonElement>(`[data-key-id="${k.id}"]`);
    if (!btn) continue;
    keyButtons.set(k.id, btn);

    // Nav keys are handled as a unified radial/slide surface on `.replay-dpad`
    if (k.variant === "nav") continue;

    const press = (e: PointerEvent) => {
      e.preventDefault();
      if (activePointers.has(e.pointerId)) return;
      if (k.id === "exe" && emu.isUsingTestRom()) {
        void addinsModal.runBundledAddIn("doom");
        return;
      }
      try {
        btn.setPointerCapture(e.pointerId);
      } catch {
        // Ignore capture failure on synthetic or already-ended pointers
      }
      pressPointerKey(e.pointerId, k, btn, e.pointerType, 8);
    };
    const release = (e: PointerEvent) => {
      releasePointerKey(e.pointerId);
    };

    btn.addEventListener("pointerdown", press, { signal: ac.signal });
    btn.addEventListener("pointerup", release, { signal: ac.signal });
    btn.addEventListener("pointercancel", release, { signal: ac.signal });
    btn.addEventListener("lostpointercapture", release, { signal: ac.signal });
  }

  // Unified radial + slide-to-steer touch/pointer surface for the circular REPLAY D-pad
  const replayDpad = document.querySelector<HTMLElement>(".replay-dpad");
  if (replayDpad) {
    const directionFromEvent = (e: PointerEvent, allowTargetFallback: boolean): DpadDirection | null => {
      const rect = replayDpad.getBoundingClientRect();
      const radius = Math.min(rect.width, rect.height) / 2;
      const dx = e.clientX - (rect.left + rect.width / 2);
      const dy = e.clientY - (rect.top + rect.height / 2);
      const resolved = resolveDpadDirection(dx, dy, radius);
      if (resolved) return resolved;
      if (allowTargetFallback && e.target instanceof Element) {
        const navBtn = e.target.closest<HTMLButtonElement>(".key-nav[data-key-id]");
        const id = navBtn?.dataset.keyId;
        if (id === "up" || id === "down" || id === "left" || id === "right") {
          return id;
        }
      }
      return null;
    };

    const setDpadDirection = (
      pointerId: number,
      dir: DpadDirection | null,
      pointerType: string,
      vibrateMs: number,
    ) => {
      const current = activePointers.get(pointerId);
      if (current?.key.id === dir) return;
      if (current) {
        releasePointerKey(pointerId);
      }
      if (!dir) return;
      const key = keyById.get(dir);
      const btn = keyButtons.get(dir);
      if (key && btn) {
        pressPointerKey(pointerId, key, btn, pointerType, vibrateMs);
      }
    };

    replayDpad.addEventListener(
      "pointerdown",
      (e) => {
        e.preventDefault();
        if (activeDpadPointers.has(e.pointerId)) return;
        try {
          replayDpad.setPointerCapture(e.pointerId);
        } catch {
          // Ignore capture failure on synthetic or already-ended pointers
        }
        activeDpadPointers.add(e.pointerId);
        setDpadDirection(e.pointerId, directionFromEvent(e, true), e.pointerType, 8);
      },
      { signal: ac.signal },
    );

    replayDpad.addEventListener(
      "pointermove",
      (e) => {
        if (!activeDpadPointers.has(e.pointerId)) return;
        e.preventDefault();
        setDpadDirection(e.pointerId, directionFromEvent(e, false), e.pointerType, 5);
      },
      { signal: ac.signal },
    );

    const endDpad = (e: PointerEvent) => {
      if (!activeDpadPointers.has(e.pointerId)) return;
      activeDpadPointers.delete(e.pointerId);
      releasePointerKey(e.pointerId);
    };
    replayDpad.addEventListener("pointerup", endDpad, { signal: ac.signal });
    replayDpad.addEventListener("pointercancel", endDpad, { signal: ac.signal });
    replayDpad.addEventListener("lostpointercapture", endDpad, { signal: ac.signal });
  }

  // Block iOS Safari double-tap zoom, long-press callout, and accidental text selection on the calculator
  calcShell.addEventListener(
    "touchstart",
    (e) => {
      e.preventDefault();
      closeMenus();
    },
    { passive: false, signal: ac.signal },
  );
  calcShell.addEventListener("selectstart", (e) => e.preventDefault(), { signal: ac.signal });
  calcShell.addEventListener("dblclick", (e) => e.preventDefault(), { signal: ac.signal });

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

  const anyModalOpen = (): boolean =>
    usbModal.open ||
    filesModalEl.open ||
    slotsModalEl.open ||
    shortcutsModalEl.open ||
    linkModalEl.open ||
    macrosModalEl.open ||
    vusbModalEl.open ||
    addinsModalEl.open ||
    rewindModalEl.open ||
    installModalEl.open;

  window.addEventListener(
    "keydown",
    (e) => {
      if (e.key === "?" && !e.ctrlKey && !e.metaKey && !e.altKey && !isTypingInField()) {
        if (shortcutsModalEl.open) {
          e.preventDefault();
          shortcutsModalEl.close();
          return;
        }
        if (!anyModalOpen()) {
          e.preventDefault();
          closeMenus();
          shortcutsModal.open();
          return;
        }
      }

      if (
        e.altKey &&
        e.key === "ArrowLeft" &&
        !e.ctrlKey &&
        !e.metaKey &&
        !e.shiftKey &&
        !anyModalOpen() &&
        !isTypingInField()
      ) {
        e.preventDefault();
        if (!e.repeat) {
          void performQuickRewind();
        }
        return;
      }

      if (anyModalOpen() || isTypingInField() || e.altKey || e.ctrlKey || e.metaKey) {
        return;
      }
      const mapped = pcKeyMap.get(e.key);
      if (!mapped) return;
      e.preventDefault();
      if (e.repeat) return;
      if (mapped.id === "exe" && emu.isUsingTestRom()) {
        void addinsModal.runBundledAddIn("doom");
        return;
      }
      activePcKeys.set(e.key, mapped);
      emu.setKey(mapped.row, mapped.col, true);
      macrosModal.recordKey(mapped.row, mapped.col, true);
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
        emu.setKey(mapped.row, mapped.col, false);
        macrosModal.recordKey(mapped.row, mapped.col, false);
        keyButtons.get(mapped.id)?.classList.remove("pressed");
      }
    },
    { signal: ac.signal },
  );

  window.addEventListener(
    "blur",
    () => {
      const releasedIds = new Set<string>();
      for (const k of activePcKeys.values()) {
        if (!releasedIds.has(k.id)) {
          releasedIds.add(k.id);
          macrosModal.recordKey(k.row, k.col, false);
        }
      }
      for (const p of activePointers.values()) {
        if (!releasedIds.has(p.key.id)) {
          releasedIds.add(p.key.id);
          macrosModal.recordKey(p.key.row, p.key.col, false);
        }
      }
      emu.clearKeys();
      for (const btn of keyButtons.values()) btn.classList.remove("pressed");
      activePcKeys.clear();
      activePointers.clear();
      activeDpadPointers.clear();
    },
    { signal: ac.signal },
  );

  // ROM loading (file picker, drag-and-drop, and USB extraction)
  async function loadRomBytes(name: string, bytes: Uint8Array) {
    hasSavedUserRom = true;
    currentHleBytes = null;
    currentHleLabel = "";
    currentRomName = name;
    await emu.load_rom(bytes);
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

  async function loadG1aBytes(
    bytes: Uint8Array,
    filename: string,
    displayName?: string,
  ): Promise<boolean> {
    try {
      const meta = JSON.parse(await emu.load_g1a(bytes)) as {
        internal_name?: string;
        version?: string;
      };
      const label = displayName?.trim() || meta.internal_name?.trim() || filename;
      currentRomName = filename;
      currentHleLabel = label;
      currentHleBytes = bytes;
      syncRtcFromHost();
      setPaused(false);
      romBadge.textContent = `HLE · ${label}`;
      romBadge.classList.add("user-rom");
      lcd.resetHistory();
      syncBacklight(true);
      refreshLcd(true, false);
      dbgPanel.onMachineReset();
      if (!hasSavedUserRom) {
        schedulePersist();
      }
      showToast(`Running ${displayName ?? filename} via HLE (no ROM)`, "ok");
      return true;
    } catch (err) {
      showToast(`Failed to run ${displayName ?? filename}: ${String(err)}`, "error");
      return false;
    }
  }

  async function loadG1aFile(file: File) {
    try {
      const bytes = new Uint8Array(await file.arrayBuffer());
      await loadG1aBytes(bytes, file.name);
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
      (emu.isUsingTestRom() || emu.isHleMode())
    ) {
      void loadG1aFile(files[0]);
    } else {
      void filesModal.installFiles(files, true);
    }
  });

  document.getElementById("btn-addins")!.addEventListener("click", () => {
    closeMenus();
    addinsModal.open();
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

  document.getElementById("btn-addins-menu")!.addEventListener("click", () => {
    setLoadRomMenuOpen(false);
    addinsModal.open();
  });

  document.getElementById("btn-run-g1a")!.addEventListener("click", () => {
    setLoadRomMenuOpen(false);
    g1aInput.click();
  });

  document.getElementById("btn-test-rom")!.addEventListener("click", async () => {
    setLoadRomMenuOpen(false);
    await emu.load_test_rom();
    syncRtcFromHost();
    romBadge.textContent = "Test ROM";
    romBadge.classList.remove("user-rom");
    lcd.resetHistory();
    refreshLcd(true, false);
    dbgPanel.onMachineReset();
  });

  document.getElementById("btn-save-state")!.addEventListener("click", async () => {
    setLoadRomMenuOpen(false);
    if (emu.isUsingTestRom()) {
      showToast("Load a ROM or .g1a add-in to save state", "error");
      return;
    }
    if (emu.isHleMode() && hasSavedUserRom) {
      showToast("Use Save Slots to snapshot HLE while a Casio ROM is saved", "ok");
      return;
    }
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
    hasSavedUserRom = false;
    currentHleBytes = null;
    currentHleLabel = "";
    await emu.load_test_rom();
    syncRtcFromHost();
    romBadge.textContent = "Test ROM";
    romBadge.classList.remove("user-rom");
    lcd.resetHistory();
    refreshLcd(true, false);
    dbgPanel.onMachineReset();
    await runExclusiveStorageOp(() => clearAllSaved()).catch((err) => console.warn(err));
  });

  document.getElementById("btn-download-rom")!.addEventListener("click", async () => {
    closeMenus();
    try {
      const bytes = await emu.export_flash();
      const filename = emu.isUsingTestRom() ? "test-rom.rom" : currentRomName;
      const blob = new Blob([bytes as BlobPart], { type: "application/octet-stream" });
      downloadBlob(blob, filename);
    } catch (err) {
      showToast(`Failed to export ROM: ${String(err)}`, "error");
    }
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
      const flashSize = await emu.rom_dumper_flash_size();
      const result = await streamRomFromStub(
        device,
        flashSize,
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
      const [stub, loadAddr, flashSize] = await Promise.all([
        emu.rom_dumper_stub(),
        emu.rom_dumper_load_addr(),
        emu.rom_dumper_flash_size(),
      ]);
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
        bytesTotal: flashSize,
        bytesPerSec: 0,
        deviceInfo: info,
      });

      const reconnected = await waitForAutoReconnect(device, 3500, abort.signal);
      let streamed = false;
      if (reconnected) {
        try {
          const result = await streamRomFromStub(
            reconnected,
            flashSize,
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
          bytesTotal: flashSize,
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

  document.getElementById("btn-reset")!.addEventListener("click", async () => {
    closeMenus();
    await emu.reset();
    syncRtcFromHost();
    void runExclusiveStorageOp(() => clearSavedState()).catch(() => {});
    lcd.resetHistory();
    refreshLcd(true, false);
    dbgPanel.onMachineReset();
  });

  // Speed selector (1×, 2×, 4×, Max) + compact mobile cycle pill
  const SPEED_ORDER: readonly SpeedMode[] = [1, 2, 4, "max"];
  let currentSpeedMode: SpeedMode = 1;
  const speedButtons = Array.from(
    document.querySelectorAll<HTMLButtonElement>("#speed-control .seg-btn"),
  );
  const btnSpeedMobile = document.getElementById("btn-speed-mobile") as HTMLButtonElement | null;

  const formatSpeedLabel = (mode: SpeedMode): string => (mode === "max" ? "Max" : `${mode}×`);

  const applySpeedMode = (mode: SpeedMode) => {
    currentSpeedMode = mode;
    void emu.setSpeedMode(mode);
    const label = formatSpeedLabel(mode);
    for (const other of speedButtons) {
      const otherMode: SpeedMode =
        other.dataset.speed === "max" ? "max" : ((Number(other.dataset.speed) || 1) as 1 | 2 | 4);
      other.classList.toggle("active", otherMode === mode);
    }
    if (btnSpeedMobile) {
      btnSpeedMobile.textContent = label;
      btnSpeedMobile.classList.toggle("active", mode !== 1);
      btnSpeedMobile.setAttribute("aria-label", `Emulation speed: ${label}`);
    }
  };

  for (const btn of speedButtons) {
    btn.addEventListener("click", () => {
      const raw = btn.dataset.speed;
      const mode: SpeedMode = raw === "max" ? "max" : ((Number(raw) || 1) as 1 | 2 | 4);
      applySpeedMode(mode);
    });
  }

  btnSpeedMobile?.addEventListener("click", () => {
    closeMenus();
    const idx = SPEED_ORDER.indexOf(currentSpeedMode);
    const next = SPEED_ORDER[(idx + 1) % SPEED_ORDER.length]!;
    applySpeedMode(next);
  });

  // GIF recording (captures frames on main thread, encodes off-main-thread in worker)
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

  const stopGifRecording = async (reason?: "limit") => {
    const now = performance.now();
    const raw = gifRecorder.stopRaw(now);
    syncRecordingUi(now);
    if (!raw) return;
    showToast("Encoding GIF…", "ok");
    try {
      const bytes = await emu.encodeGif(raw.frames, raw.endTimeMs, raw.scale);
      const blob = new Blob([bytes as BlobPart], { type: "image/gif" });
      const filename = `sh7305-lcd-${formatFileTimestamp()}.gif`;
      downloadBlob(blob, filename);
      const framesLabel = `${raw.frames.length} frame${raw.frames.length === 1 ? "" : "s"}`;
      const prefix = reason === "limit" ? "Frame limit reached — saved" : "Saved";
      showToast(`${prefix} ${filename} (${framesLabel}, ${formatBytes(bytes.length)})`, "ok");
    } catch (err) {
      showToast(`GIF encoding failed: ${String(err)}`, "error");
    }
  };

  btnRecordGif.addEventListener("click", () => {
    closeMenus();
    if (gifRecorder.isRecording()) {
      void stopGifRecording();
    } else {
      startGifRecording();
    }
  });
  btnRecIndicator.addEventListener("click", () => {
    closeMenus();
    void stopGifRecording();
  });

  // Macro recording / playback indicator & More menu item
  btnMacros.addEventListener("click", () => {
    closeMenus();
    macrosModal.open();
  });
  btnMacroIndicator.addEventListener("click", () => {
    closeMenus();
    if (macrosModal.isRecording()) {
      macrosModal.toggleRecording();
    } else if (macrosModal.isPlaying()) {
      macrosModal.stopPlayback();
    }
  });

  // Virtual USB Host modal
  btnVusb.addEventListener("click", () => {
    closeMenus();
    vusbModal.open();
  });

  // Grayscale LCD blending toggle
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
    refreshLcdFromLast(false);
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

  // Serial Link (SCIF0 / WebSerial) modal
  const syncLinkStatus = () => {
    const linked = serialLinkModal.isLinked();
    if (linked !== lastLinkActive) {
      lastLinkActive = linked;
      linkPill.classList.toggle("hidden", !linked);
      linkPill.classList.toggle("on", linked);
      syncMoreStatusDot();
    }
  };
  document.getElementById("btn-link")!.addEventListener("click", () => {
    closeMenus();
    serialLinkModal.open();
  });
  linkModalEl.addEventListener("close", syncLinkStatus, { signal: ac.signal });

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

  // PWA install entry in More menu (native prompt on Chromium, Home Screen guide on iOS)
  const btnInstallPwa = document.getElementById("btn-install-pwa") as HTMLButtonElement;
  let installMode: InstallMode = "none";
  const closeInstallModal = () => {
    if (installModalEl.open) installModalEl.close();
  };
  installCloseBtn.addEventListener("click", closeInstallModal, { signal: ac.signal });
  installDoneBtn.addEventListener("click", closeInstallModal, { signal: ac.signal });
  installModalEl.addEventListener(
    "click",
    (e) => {
      if (e.target === installModalEl) closeInstallModal();
    },
    { signal: ac.signal },
  );
  onInstallModeChange((mode) => {
    installMode = mode;
    btnInstallPwa.classList.toggle("hidden", mode === "none");
  }, ac.signal);
  onAppInstalled(() => {
    showToast("SH7305 Calculator installed", "ok");
  }, ac.signal);
  btnInstallPwa.addEventListener("click", async () => {
    closeMenus();
    if (installMode === "prompt") {
      const outcome = await promptInstall();
      if (outcome === "accepted") {
        showToast("Installing SH7305 Calculator…", "ok");
      }
      return;
    }
    if (installMode === "ios-safari" || installMode === "ios-other") {
      installIosSafariNote.classList.toggle("hidden", installMode !== "ios-other");
      if (!installModalEl.open) {
        installModalEl.showModal();
      }
    }
  });

  // Persistence triggers (periodic + lifecycle best-effort save)
  window.addEventListener("pagehide", () => void persistMachineIfUserRom(false), {
    signal: ac.signal,
  });
  window.addEventListener("beforeunload", () => void persistMachineIfUserRom(false), {
    signal: ac.signal,
  });
  document.addEventListener(
    "visibilitychange",
    () => {
      if (document.visibilityState === "hidden") void persistMachineIfUserRom(false);
    },
    { signal: ac.signal },
  );
  const persistIntervalId = window.setInterval(() => void persistMachineIfUserRom(false), 10_000);

  // Prevent toolbar buttons from retaining focus and intercepting keyboard shortcuts
  for (const el of document.querySelectorAll<HTMLButtonElement>(".topbar button")) {
    el.addEventListener("click", () => el.blur(), { signal: ac.signal });
  }

  // Worker frame event stream (drives LCD rendering, GIF capture, SCIF0 TX, VBUS, Rewind, flash persist & debugger)
  let frameCount = 0;
  const unsubFrame = emu.onFrame((frame) => {
    applyFrameDisplay(frame, false, !frame.forced || frame.lcdDirty);

    if (gifRecorder.isRecording()) {
      const now = performance.now();
      const outcome = gifRecorder.captureIfChanged(lcd.getCurrentFrame(), now);
      if (outcome === "limit_reached") {
        void stopGifRecording("limit");
      } else {
        const sec = Math.floor(gifRecorder.getElapsedMs(now) / 1000);
        if (sec !== lastRecSec) {
          lastRecSec = sec;
          recTimerEl.textContent = formatRecordingDuration(sec * 1000);
        }
      }
    }

    if (frame.scifTx.length > 0) {
      serialLinkModal.handleEmulatedTx(frame.scifTx);
    }
    syncLinkStatus();

    if (frame.usbVbus !== lastVbusAttached) {
      vusbModal.setVbusAttached(frame.usbVbus);
      syncVbusUi(frame.usbVbus);
    }

    if (frame.rewindCount !== lastRewindCount) {
      updateRewindUi(frame.rewindCount);
    }

    if (frame.flashDirty) {
      flashDirty = true;
      schedulePersist();
    }

    if (frame.stopReason) {
      paused = true;
      dbgPanel.notifyStop(frame.stopReason);
    }

    if (dbgPanel.isVisible() && frameCount % 6 === 0) {
      dbgPanel.refresh(false);
    }

    frameCount++;
  });

  // Lightweight UI heartbeat for link badge and GIF timer while LCD is static
  const statusPollTimerId = window.setInterval(() => {
    syncLinkStatus();
    if (gifRecorder.isRecording()) {
      const sec = Math.floor(gifRecorder.getElapsedMs(performance.now()) / 1000);
      if (sec !== lastRecSec) {
        lastRecSec = sec;
        recTimerEl.textContent = formatRecordingDuration(sec * 1000);
      }
    }
  }, 500);

  // Paint initial frame and sync status indicators from cached worker snapshot
  if (emu.lastFrame) {
    applyFrameDisplay(emu.lastFrame, true, false);
    vusbModal.setVbusAttached(emu.lastFrame.usbVbus);
    syncVbusUi(emu.lastFrame.usbVbus);
    updateRewindUi(emu.lastFrame.rewindCount);
  } else {
    void emu.forceFrame();
  }

  const workspace = document.querySelector<HTMLElement>(".workspace");
  const resizeObserver = new ResizeObserver(() => fitCalculator());
  if (workspace) resizeObserver.observe(workspace);
  void document.fonts?.ready.then(() => fitCalculator());
  fitCalculator();

  // Prevent duplicate workers, intervals, and key listeners during Vite HMR
  const hot = (import.meta as { hot?: { dispose: (cb: () => void) => void } }).hot;
  hot?.dispose(() => {
    unsubFrame();
    window.clearInterval(persistIntervalId);
    window.clearInterval(statusPollTimerId);
    window.clearTimeout(persistDebounceTimer);
    window.clearTimeout(toastTimer);
    resizeObserver.disconnect();
    ac.abort();
    emu.dispose();
  });
}

main().catch((err) => {
  console.error("Failed to start emulator:", err);
  const app = document.getElementById("app");
  if (app) {
    app.innerHTML = `<pre style="padding:24px;color:#f87171">Startup error: ${String(err)}</pre>`;
  }
});
