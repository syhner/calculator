/**
 * Named savestate slots modal and `.shstate` file export/import helpers.
 */

import type { EmuClient } from "./emu-client";
import { deleteSaveSlot, listSaveSlots, putSaveSlot, type SaveSlot } from "./storage";

export interface SlotsModalCallbacks {
  getRomName: () => string;
  captureThumbnail: () => string;
  syncRtc: () => void;
  resetLcdHistory: () => void;
  refreshLcd: (force: boolean) => void;
  syncBacklight: (force: boolean) => void;
  onMachineReset: () => void;
  persistAutoSave: () => Promise<void>;
  showToast: (message: string, variant?: "ok" | "error") => void;
}

function formatSize(n: number): string {
  if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(2)} MiB`;
  if (n >= 1024) return `${(n / 1024).toFixed(1)} KiB`;
  return `${n} B`;
}

function formatTimestamp(ms: number): string {
  const d = new Date(ms);
  return d.toLocaleString(undefined, {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

function formatFileStamp(d = new Date()): string {
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}${pad(d.getMonth() + 1)}${pad(d.getDate())}-${pad(d.getHours())}${pad(d.getMinutes())}${pad(d.getSeconds())}`;
}

function sanitizeFilename(name: string): string {
  const cleaned = name
    .trim()
    .replace(/\.[^.]+$/, "")
    .replace(/[^a-zA-Z0-9._-]+/g, "-")
    .replace(/^-+|-+$/g, "");
  return cleaned || "sh7305-state";
}

function generateSlotId(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  return `slot-${Date.now()}-${Math.random().toString(36).slice(2, 10)}`;
}

function downloadBytes(filename: string, bytes: Uint8Array): void {
  const blob = new Blob([bytes as BlobPart], { type: "application/octet-stream" });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  a.remove();
  window.setTimeout(() => URL.revokeObjectURL(url), 1000);
}

export class SlotsModal {
  private dialog: HTMLDialogElement;
  private emu: EmuClient;
  private cb: SlotsModalCallbacks;

  private form: HTMLFormElement;
  private nameInput: HTMLInputElement;
  private listEl: HTMLElement;
  private importInput: HTMLInputElement;

  constructor(
    dialog: HTMLDialogElement,
    emu: EmuClient,
    callbacks: SlotsModalCallbacks,
    signal: AbortSignal,
  ) {
    this.dialog = dialog;
    this.emu = emu;
    this.cb = callbacks;

    this.form = dialog.querySelector<HTMLFormElement>("#slot-create-form")!;
    this.nameInput = dialog.querySelector<HTMLInputElement>("#slot-name-input")!;
    this.listEl = dialog.querySelector<HTMLElement>("#slots-list")!;
    this.importInput = dialog.querySelector<HTMLInputElement>("#slot-import-input")!;

    dialog.querySelector<HTMLButtonElement>("#slots-close")!.addEventListener(
      "click",
      () => this.dialog.close(),
      { signal },
    );
    dialog.querySelector<HTMLButtonElement>("#slots-done")!.addEventListener(
      "click",
      () => this.dialog.close(),
      { signal },
    );

    this.form.addEventListener(
      "submit",
      (e) => {
        e.preventDefault();
        void this.createSlot();
      },
      { signal },
    );

    dialog.querySelector<HTMLButtonElement>("#slots-export-btn")!.addEventListener(
      "click",
      () => void this.exportCurrentState(),
      { signal },
    );

    dialog.querySelector<HTMLButtonElement>("#slots-import-btn")!.addEventListener(
      "click",
      () => this.importInput.click(),
      { signal },
    );

    this.importInput.addEventListener(
      "change",
      () => {
        const file = this.importInput.files?.[0];
        this.importInput.value = "";
        if (file) void this.importStateFile(file);
      },
      { signal },
    );
  }

  open(): void {
    this.dialog.showModal();
    this.nameInput.focus();
    void this.renderList();
  }

  private async applyStateBytes(
    bytes: Uint8Array,
    successMessage: string,
    errorMessage: string,
  ): Promise<boolean> {
    let ok = false;
    try {
      ok = await this.emu.import_state(bytes);
    } catch {
      ok = false;
    }
    if (!ok) {
      this.cb.showToast(errorMessage, "error");
      return false;
    }
    this.cb.syncRtc();
    this.cb.resetLcdHistory();
    this.cb.syncBacklight(true);
    this.cb.refreshLcd(true);
    this.cb.onMachineReset();
    void this.cb.persistAutoSave();
    this.cb.showToast(successMessage, "ok");
    return true;
  }

  private async createSlot(): Promise<void> {
    const rawName = this.nameInput.value.trim();
    const now = Date.now();
    const defaultName = `Snapshot ${new Date(now).toLocaleTimeString(undefined, {
      hour: "2-digit",
      minute: "2-digit",
      second: "2-digit",
    })}`;
    const name = rawName || defaultName;

    try {
      const state = await this.emu.export_state();
      const slot: SaveSlot = {
        id: generateSlotId(),
        name,
        savedAt: now,
        romName: this.cb.getRomName(),
        state,
        thumbnail: this.cb.captureThumbnail(),
      };
      await putSaveSlot(slot);
      this.nameInput.value = "";
      this.cb.showToast(`Saved slot "${name}"`, "ok");
      await this.renderList();
    } catch (err) {
      this.cb.showToast(`Failed to save slot: ${String(err)}`, "error");
    }
  }

  private async exportCurrentState(): Promise<void> {
    try {
      const bytes = await this.emu.export_state();
      const stem = sanitizeFilename(this.cb.getRomName());
      const filename = `${stem}-${formatFileStamp()}.shstate`;
      downloadBytes(filename, bytes);
      this.cb.showToast(`Exported ${filename}`, "ok");
    } catch (err) {
      this.cb.showToast(`Failed to export state: ${String(err)}`, "error");
    }
  }

  async importStateFile(file: File): Promise<void> {
    try {
      const bytes = new Uint8Array(await file.arrayBuffer());
      const ok = await this.applyStateBytes(
        bytes,
        `Imported ${file.name}`,
        `Could not import ${file.name} (invalid or incompatible savestate)`,
      );
      if (ok && this.dialog.open) {
        this.dialog.close();
      }
    } catch (err) {
      this.cb.showToast(`Failed to read ${file.name}: ${String(err)}`, "error");
    }
  }

  private async renderList(): Promise<void> {
    let slots: SaveSlot[];
    try {
      slots = await listSaveSlots();
    } catch (err) {
      this.listEl.innerHTML = "";
      const empty = document.createElement("div");
      empty.className = "fls-empty";
      empty.textContent = `Could not load save slots: ${String(err)}`;
      this.listEl.appendChild(empty);
      return;
    }

    this.listEl.innerHTML = "";
    if (slots.length === 0) {
      const empty = document.createElement("div");
      empty.className = "fls-empty";
      empty.textContent =
        "No saved slots yet. Name a snapshot above to save the current state, or import a .shstate file.";
      this.listEl.appendChild(empty);
      return;
    }

    const currentRom = this.cb.getRomName();

    for (const slot of slots) {
      const row = document.createElement("div");
      row.className = "slot-row";

      const thumbWrap = document.createElement("div");
      thumbWrap.className = "slot-thumb-wrap";
      if (slot.thumbnail) {
        const img = document.createElement("img");
        img.className = "slot-thumb";
        img.src = slot.thumbnail;
        img.width = 80;
        img.height = 40;
        img.alt = "";
        thumbWrap.appendChild(img);
      } else {
        const ph = document.createElement("div");
        ph.className = "slot-thumb-placeholder";
        ph.textContent = "LCD";
        thumbWrap.appendChild(ph);
      }

      const info = document.createElement("div");
      info.className = "slot-info";

      const title = document.createElement("div");
      title.className = "slot-name";
      title.textContent = slot.name;
      title.title = slot.name;

      const meta = document.createElement("div");
      meta.className = "slot-meta";
      const mismatch = slot.romName !== currentRom;
      meta.textContent = `${slot.romName} · ${formatTimestamp(slot.savedAt)} · ${formatSize(slot.state.byteLength)}`;
      if (mismatch) {
        meta.classList.add("warn");
        meta.title = `Saved with ${slot.romName} (currently loaded: ${currentRom})`;
      }

      info.append(title, meta);

      const actions = document.createElement("div");
      actions.className = "fls-row-actions";

      const loadBtn = document.createElement("button");
      loadBtn.type = "button";
      loadBtn.className = "btn sm primary";
      loadBtn.textContent = "Load";
      loadBtn.addEventListener("click", async () => {
        const ok = await this.applyStateBytes(
          slot.state,
          `Loaded slot "${slot.name}"`,
          `Could not load "${slot.name}" (incompatible ROM or savestate format)`,
        );
        if (ok) this.dialog.close();
      });

      const exportBtn = document.createElement("button");
      exportBtn.type = "button";
      exportBtn.className = "btn sm";
      exportBtn.textContent = "Export";
      exportBtn.title = "Download this slot as a .shstate file";
      exportBtn.addEventListener("click", () => {
        const filename = `${sanitizeFilename(slot.name)}.shstate`;
        downloadBytes(filename, slot.state);
        this.cb.showToast(`Exported ${filename}`, "ok");
      });

      const delBtn = document.createElement("button");
      delBtn.type = "button";
      delBtn.className = "btn sm danger";
      delBtn.textContent = "Delete";
      delBtn.addEventListener("click", async () => {
        try {
          await deleteSaveSlot(slot.id);
          this.cb.showToast(`Deleted slot "${slot.name}"`, "ok");
          await this.renderList();
        } catch (err) {
          this.cb.showToast(`Failed to delete slot: ${String(err)}`, "error");
        }
      });

      actions.append(loadBtn, exportBtn, delBtn);
      row.append(thumbWrap, info, actions);
      this.listEl.appendChild(row);
    }
  }
}
