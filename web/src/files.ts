/**
 * Storage Memory (`fls0`) file manager modal and `.g1a`/`.g1m` drop helpers.
 */

import type { Emulator } from "./wasm/calculator_wasm";

export interface AddInMeta {
  internal_name: string;
  version: string;
  date: string;
  icon: number[];
}

export interface G1mItemMeta {
  type: string;
  dir: string;
  name: string;
  size: number;
}

export interface Fls0FileInfo {
  name: string;
  folder: string | null;
  size: number;
  kind: "g1a" | "g1m" | "file";
  addin: AddInMeta | null;
  items: G1mItemMeta[];
}

export interface Fls0Listing {
  formatted: boolean;
  total_bytes: number;
  used_bytes: number;
  free_bytes: number;
  reclaimable_bytes: number;
  files: Fls0FileInfo[];
}

export interface InstallResult {
  filename: string;
  kind: "g1a" | "g1m" | "file";
  size: number;
  replaced: boolean;
  optimized: boolean;
}

export interface FilesModalCallbacks {
  syncRtc: () => void;
  refreshLcd: (force: boolean) => void;
  syncBacklight: (force: boolean) => void;
  unpause: () => void;
  onMachineReset: () => void;
  persistFlash: () => Promise<void>;
  showToast: (message: string, variant?: "ok" | "error") => void;
}

const ROM_EXT_RE = /\.(rom|fls)$/i;
const CASIO_FILE_EXT_RE = /\.(g1a|g2a|g1m|g2m|g1r|g2r|g1e|g2e|g1s|g2s)$/i;

/** Decides whether a dropped file should be treated as a full ROM image vs a `fls0` file. */
export function isRomFile(file: File): boolean {
  if (ROM_EXT_RE.test(file.name)) return true;
  if (CASIO_FILE_EXT_RE.test(file.name)) return false;
  // Raw `.bin` files >= 2 MiB are ROM dumps; smaller `.bin` files go to Storage Memory.
  if (/\.bin$/i.test(file.name) && file.size >= 2 * 1024 * 1024) return true;
  return file.size >= 2 * 1024 * 1024;
}

function formatSize(n: number): string {
  if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(2)} MiB`;
  if (n >= 1024) return `${(n / 1024).toFixed(1)} KiB`;
  return `${n} B`;
}

function triggerDownload(filename: string, bytes: Uint8Array): void {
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

/** Renders a 30×18 Casio `.g1a` add-in icon bitmap onto a crisp 2× pixel canvas. */
function renderAddInIcon(rows: number[]): HTMLCanvasElement {
  const w = 30;
  const h = 18;
  const scale = 2;
  const canvas = document.createElement("canvas");
  canvas.width = w * scale;
  canvas.height = h * scale;
  canvas.className = "fls-addin-icon";
  const ctx = canvas.getContext("2d");
  if (!ctx) return canvas;

  ctx.fillStyle = "#c2c9c6";
  ctx.fillRect(0, 0, canvas.width, canvas.height);
  ctx.fillStyle = "#12161a";

  for (let y = 0; y < Math.min(h, rows.length); y++) {
    const bits = rows[y] >>> 0;
    for (let x = 0; x < w; x++) {
      if ((bits & (0x80000000 >>> x)) !== 0) {
        ctx.fillRect(x * scale, y * scale, scale, scale);
      }
    }
  }
  return canvas;
}

function summarizeG1mItems(items: G1mItemMeta[]): string {
  if (items.length === 0) return "Main Memory archive";
  const progs = items.filter((it) => it.type.toUpperCase() === "PROGRAM").map((it) => it.name);
  const parts: string[] = [];
  if (progs.length > 0) {
    const preview = progs.slice(0, 3).join(", ");
    const extra = progs.length > 3 ? ` +${progs.length - 3}` : "";
    parts.push(`${progs.length === 1 ? "Program" : `${progs.length} programs`}: ${preview}${extra}`);
  }
  const others = items.length - progs.length;
  if (others > 0) {
    if (progs.length === 0) {
      const names = items
        .slice(0, 3)
        .map((it) => (it.name && it.name !== it.type ? `${it.type} ${it.name}` : it.type));
      const extra = items.length > 3 ? ` +${items.length - 3}` : "";
      parts.push(`${names.join(", ")}${extra}`);
    } else {
      parts.push(`+${others} other ${others === 1 ? "item" : "items"}`);
    }
  }
  return parts.join(" · ");
}

function errorMessage(err: unknown): string {
  if (err instanceof Error) return err.message;
  return String(err);
}

export class FilesModal {
  private dialog: HTMLDialogElement;
  private emu: Emulator;
  private cb: FilesModalCallbacks;

  private testRomBanner: HTMLElement;
  private storageStats: HTMLElement;
  private barUsed: HTMLElement;
  private barReclaim: HTMLElement;
  private btnOptimize: HTMLButtonElement;
  private dropzone: HTMLElement;
  private fileInput: HTMLInputElement;
  private listEl: HTMLElement;
  private statusBanner: HTMLElement;
  private btnInstall: HTMLButtonElement;

  constructor(
    dialog: HTMLDialogElement,
    emu: Emulator,
    cb: FilesModalCallbacks,
    signal: AbortSignal,
  ) {
    this.dialog = dialog;
    this.emu = emu;
    this.cb = cb;

    this.testRomBanner = dialog.querySelector("#fls-test-rom-warn")!;
    this.storageStats = dialog.querySelector("#fls-storage-stats")!;
    this.barUsed = dialog.querySelector("#fls-bar-used")!;
    this.barReclaim = dialog.querySelector("#fls-bar-reclaim")!;
    this.btnOptimize = dialog.querySelector("#fls-optimize")!;
    this.dropzone = dialog.querySelector("#fls-dropzone")!;
    this.fileInput = dialog.querySelector("#fls-file-input")!;
    this.listEl = dialog.querySelector("#fls-file-list")!;
    this.statusBanner = dialog.querySelector("#fls-status")!;
    this.btnInstall = dialog.querySelector("#fls-install-btn")!;

    const close = () => this.dialog.close();
    dialog.querySelector("#fls-close")!.addEventListener("click", close, { signal });
    dialog.querySelector("#fls-done")!.addEventListener("click", close, { signal });

    const openPicker = () => {
      if (this.emu.is_using_test_rom()) return;
      this.fileInput.click();
    };
    this.btnInstall.addEventListener("click", openPicker, { signal });
    this.dropzone.addEventListener("click", openPicker, { signal });
    this.dropzone.addEventListener(
      "keydown",
      (e) => {
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault();
          openPicker();
        }
      },
      { signal },
    );

    this.fileInput.addEventListener(
      "change",
      () => {
        const files = this.fileInput.files ? Array.from(this.fileInput.files) : [];
        this.fileInput.value = "";
        if (files.length > 0) void this.installFiles(files, false);
      },
      { signal },
    );

    this.dropzone.addEventListener(
      "dragover",
      (e) => {
        e.preventDefault();
        if (!this.emu.is_using_test_rom()) {
          this.dropzone.classList.add("drag-over");
        }
      },
      { signal },
    );
    this.dropzone.addEventListener(
      "dragleave",
      () => this.dropzone.classList.remove("drag-over"),
      { signal },
    );
    this.dropzone.addEventListener(
      "drop",
      (e) => {
        e.preventDefault();
        this.dropzone.classList.remove("drag-over");
        const files = e.dataTransfer?.files ? Array.from(e.dataTransfer.files) : [];
        if (files.length > 0) void this.installFiles(files, false);
      },
      { signal },
    );

    this.btnOptimize.addEventListener(
      "click",
      () => {
        if (this.emu.is_using_test_rom()) return;
        try {
          this.emu.fls0_optimize();
          this.setBanner("Storage Memory optimized and deleted space reclaimed.", "ok");
          this.refresh();
          void this.cb.persistFlash();
        } catch (err) {
          this.setBanner(errorMessage(err), "error");
        }
      },
      { signal },
    );
  }

  open(): void {
    this.clearBanner();
    this.refresh();
    this.dialog.showModal();
  }

  private clearBanner(): void {
    this.statusBanner.classList.add("hidden");
    this.statusBanner.classList.remove("ok", "error");
    this.statusBanner.textContent = "";
  }

  private setBanner(msg: string, variant: "ok" | "error"): void {
    this.statusBanner.textContent = msg;
    this.statusBanner.classList.remove("hidden", "ok", "error");
    this.statusBanner.classList.add(variant);
  }

  /**
   * Installs one or more files into `fls0` Storage Memory.
   * When `autoActivate` is true (e.g. dropped directly onto the calculator):
   *   - Single `.g1a`: installs, reboots, and immediately launches the add-in.
   *   - Single `.g1m`/`.g2m`: installs and imports into Main Memory (opening PRGM if applicable).
   *   - Multiple files: installs all and reboots to Main Menu so new add-ins appear.
   */
  async installFiles(files: File[], autoActivate: boolean): Promise<void> {
    if (this.emu.is_using_test_rom()) {
      const msg = "Load a calculator ROM first before installing .g1a or .g1m files.";
      if (this.dialog.open) this.setBanner(msg, "error");
      this.cb.showToast(msg, "error");
      return;
    }

    const installed: InstallResult[] = [];
    const errors: string[] = [];

    for (const file of files) {
      try {
        const bytes = new Uint8Array(await file.arrayBuffer());
        const res = JSON.parse(this.emu.fls0_write_file(file.name, bytes)) as InstallResult;
        installed.push(res);
      } catch (err) {
        errors.push(`${file.name}: ${errorMessage(err)}`);
      }
    }

    if (installed.length === 0) {
      const errText = errors.join(" · ") || "No files installed.";
      if (this.dialog.open) this.setBanner(errText, "error");
      this.cb.showToast(errText, "error");
      return;
    }

    let toastMsg = "";
    if (autoActivate && installed.length === 1) {
      const only = installed[0];
      if (only.kind === "g1a") {
        try {
          this.runAddIn(only.filename);
          toastMsg = `Installed & launched ${only.filename}`;
        } catch (err) {
          this.rebootToMainMenu();
          toastMsg = `Installed ${only.filename} (${errorMessage(err)})`;
        }
      } else if (only.kind === "g1m") {
        try {
          this.importG1m(only.filename);
          toastMsg = `Installed & imported ${only.filename} to Main Memory`;
        } catch (err) {
          this.rebootToMainMenu();
          toastMsg = `Installed ${only.filename} to fls0 (${errorMessage(err)})`;
        }
      } else {
        toastMsg = `Installed ${only.filename} (${formatSize(only.size)}) to Storage Memory`;
      }
    } else {
      const hasAddIn = installed.some((r) => r.kind === "g1a");
      if (autoActivate && hasAddIn) {
        this.rebootToMainMenu();
      }
      const names = installed.map((r) => r.filename).join(", ");
      toastMsg =
        installed.length === 1
          ? `Installed ${names} (${formatSize(installed[0].size)})`
          : `Installed ${installed.length} files: ${names}`;
    }

    if (errors.length > 0) {
      toastMsg += ` · Failed: ${errors.join("; ")}`;
    }

    if (this.dialog.open) {
      this.setBanner(toastMsg, errors.length > 0 ? "error" : "ok");
      this.refresh();
    }
    this.cb.showToast(toastMsg, errors.length > 0 ? "error" : "ok");
    await this.cb.persistFlash();
  }

  private rebootToMainMenu(): void {
    this.emu.reset();
    this.cb.syncRtc();
    this.emu.boot_to_idle(240);
    this.cb.unpause();
    this.cb.syncBacklight(true);
    this.cb.refreshLcd(true);
    this.cb.onMachineReset();
  }

  private runAddIn(filename: string): void {
    this.emu.launch_fls0_addin(filename);
    this.cb.syncRtc();
    this.cb.unpause();
    this.cb.syncBacklight(true);
    this.cb.refreshLcd(true);
    this.cb.onMachineReset();
  }

  private importG1m(filename: string): void {
    this.emu.import_fls0_g1m(filename, true);
    this.cb.syncRtc();
    this.cb.unpause();
    this.cb.syncBacklight(true);
    this.cb.refreshLcd(true);
    this.cb.onMachineReset();
  }

  refresh(): void {
    const isTestRom = this.emu.is_using_test_rom();
    this.testRomBanner.classList.toggle("hidden", !isTestRom);
    this.btnInstall.disabled = isTestRom;
    this.dropzone.classList.toggle("disabled", isTestRom);

    if (isTestRom) {
      this.storageStats.textContent = "Unavailable on Test ROM";
      this.barUsed.style.width = "0%";
      this.barReclaim.style.width = "0%";
      this.btnOptimize.classList.add("hidden");
      this.listEl.innerHTML = `<div class="fls-empty">Load your fx-9860GII ROM to manage Storage Memory.</div>`;
      return;
    }

    const listing = JSON.parse(this.emu.fls0_list_json()) as Fls0Listing;
    const total = Math.max(1, listing.total_bytes);
    const usedPct = Math.min(100, (listing.used_bytes / total) * 100);
    const reclaimPct = Math.min(100 - usedPct, (listing.reclaimable_bytes / total) * 100);
    this.barUsed.style.width = `${usedPct.toFixed(2)}%`;
    this.barReclaim.style.width = `${reclaimPct.toFixed(2)}%`;

    const reclaimNote =
      listing.reclaimable_bytes > 0
        ? ` · ${formatSize(listing.reclaimable_bytes)} reclaimable`
        : "";
    this.storageStats.textContent = `${formatSize(listing.used_bytes)} used · ${formatSize(listing.free_bytes)} free${reclaimNote} (${formatSize(listing.total_bytes)} total)`;
    this.btnOptimize.classList.toggle("hidden", listing.reclaimable_bytes === 0);

    this.listEl.innerHTML = "";
    if (listing.files.length === 0) {
      this.listEl.innerHTML = `<div class="fls-empty">Storage Memory is empty. Drop a <code>.g1a</code> add-in or <code>.g1m</code> file above to install it.</div>`;
      return;
    }

    // Show add-ins first, then Main Memory files, then other files
    const order = { g1a: 0, g1m: 1, file: 2 };
    const sorted = [...listing.files].sort((a, b) => {
      const d = order[a.kind] - order[b.kind];
      return d !== 0 ? d : a.name.localeCompare(b.name);
    });

    for (const f of sorted) {
      const row = document.createElement("div");
      row.className = "fls-row";

      const lead = document.createElement("div");
      lead.className = "fls-row-lead";
      if (f.addin) {
        lead.appendChild(renderAddInIcon(f.addin.icon));
      } else {
        const badge = document.createElement("span");
        badge.className = `fls-kind-badge ${f.kind}`;
        badge.textContent = f.kind === "g1m" ? "G1M" : f.kind === "g1a" ? "G1A" : "BIN";
        lead.appendChild(badge);
      }

      const info = document.createElement("div");
      info.className = "fls-row-info";

      const titleLine = document.createElement("div");
      titleLine.className = "fls-row-title";
      const nameEl = document.createElement("span");
      nameEl.className = "fls-filename";
      nameEl.textContent = f.folder ? `${f.folder}/${f.name}` : f.name;
      titleLine.appendChild(nameEl);

      const sizeEl = document.createElement("span");
      sizeEl.className = "fls-size";
      sizeEl.textContent = formatSize(f.size);
      titleLine.appendChild(sizeEl);

      const sub = document.createElement("div");
      sub.className = "fls-row-sub";
      if (f.addin) {
        const parts = [f.addin.internal_name || "Add-In"];
        if (f.addin.version) parts.push(`v${f.addin.version}`);
        sub.textContent = parts.join(" · ");
      } else if (f.kind === "g1m") {
        sub.textContent = summarizeG1mItems(f.items);
      } else if (f.kind === "g1a") {
        sub.textContent = "Invalid or corrupted .g1a header";
        sub.classList.add("warn");
      } else {
        sub.textContent = "Storage Memory file";
      }

      info.appendChild(titleLine);
      info.appendChild(sub);

      const actions = document.createElement("div");
      actions.className = "fls-row-actions";

      if (f.addin && f.folder === null) {
        const btnRun = document.createElement("button");
        btnRun.type = "button";
        btnRun.className = "btn sm primary";
        btnRun.textContent = "Run";
        btnRun.title = `Reboot and launch ${f.name}`;
        btnRun.addEventListener("click", () => {
          try {
            this.runAddIn(f.name);
            this.dialog.close();
            this.cb.showToast(`Launched ${f.name}`, "ok");
            void this.cb.persistFlash();
          } catch (err) {
            this.setBanner(errorMessage(err), "error");
          }
        });
        actions.appendChild(btnRun);
      } else if (f.kind === "g1m" && f.folder === null) {
        const btnImport = document.createElement("button");
        btnImport.type = "button";
        btnImport.className = "btn sm primary";
        btnImport.textContent = "Import";
        btnImport.title = `Copy ${f.name} into calculator Main Memory`;
        btnImport.addEventListener("click", () => {
          try {
            this.importG1m(f.name);
            this.dialog.close();
            this.cb.showToast(`Imported ${f.name} to Main Memory`, "ok");
            void this.cb.persistFlash();
          } catch (err) {
            this.setBanner(errorMessage(err), "error");
          }
        });
        actions.appendChild(btnImport);
      }

      const btnDl = document.createElement("button");
      btnDl.type = "button";
      btnDl.className = "btn sm";
      btnDl.textContent = "Export";
      btnDl.title = `Download ${f.name}`;
      btnDl.addEventListener("click", () => {
        try {
          const bytes = this.emu.fls0_read_file(f.name);
          triggerDownload(f.name, bytes);
        } catch (err) {
          this.setBanner(errorMessage(err), "error");
        }
      });
      actions.appendChild(btnDl);

      const btnDel = document.createElement("button");
      btnDel.type = "button";
      btnDel.className = "btn sm danger";
      btnDel.textContent = "Delete";
      btnDel.title = `Delete ${f.name} from Storage Memory`;
      btnDel.addEventListener("click", () => {
        if (!window.confirm(`Delete ${f.name} from Storage Memory?`)) return;
        try {
          this.emu.fls0_delete_file(f.name);
          this.setBanner(`Deleted ${f.name}. Reset to refresh the Main Menu.`, "ok");
          this.refresh();
          void this.cb.persistFlash();
        } catch (err) {
          this.setBanner(errorMessage(err), "error");
        }
      });
      actions.appendChild(btnDel);

      row.appendChild(lead);
      row.appendChild(info);
      row.appendChild(actions);
      this.listEl.appendChild(row);
    }
  }
}
