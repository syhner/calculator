/**
 * Calculator Memory modal: Storage Memory (`fls0`) file manager, Casio BASIC editor,
 * `.g1a`/`.g1m` drop helpers, and live Direct Main Memory (`MCS`) inspector & `.g1m` exporter.
 */

import type { EmuClient } from "./emu-client";
import "./basic-editor.css";

export interface G1mProgramInfo {
  name: string;
  size: number;
  password_protected: boolean;
  base_mode: boolean;
  source: string;
}

const DEFAULT_BASIC_TEMPLATE = `ClrText
Locate 1,1,"HELLO CASIO"
For 1->I To 5
Locate 1,I+1,I*I
Next
"DONE"◢
`;

const BASIC_SNIPPETS: Array<{ label: string; insert: string; title: string }> = [
  { label: "->", insert: "->", title: "Assign (→)" },
  { label: "=>", insert: "=>", title: "Conditional jump (⇒)" },
  { label: "◢", insert: "◢", title: "Disp pause (0x0C)" },
  { label: "<=", insert: "<=", title: "Less than or equal (≤)" },
  { label: ">=", insert: ">=", title: "Greater than or equal (≥)" },
  { label: "<>", insert: "<>", title: "Not equal (≠)" },
  { label: "(-)", insert: "(-)", title: "Unary negative sign" },
  { label: "√", insert: "√", title: "Square root" },
  { label: "²", insert: "²", title: "Squared (x²)" },
  { label: "π", insert: "π", title: "Pi" },
  { label: "θ", insert: "θ", title: "Theta" },
  { label: "If..IfEnd", insert: "If \nThen \nElse \nIfEnd\n", title: "Insert If/Then/Else/IfEnd block" },
  { label: "For..Next", insert: "For 1->I To 10\n\nNext\n", title: "Insert For/To/Next loop" },
  { label: "Locate", insert: 'Locate 1,1,""', title: "Insert Locate statement" },
  { label: "Getkey", insert: "Getkey", title: "Insert Getkey poll" },
];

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

export type MainMemItemKind =
  | "program"
  | "list"
  | "matrix"
  | "alpha_var"
  | "vwin"
  | "ydata"
  | "picture"
  | "capture"
  | "stat"
  | "equation"
  | "other";

export interface MainMemEntry {
  dir: string;
  name: string;
  kind: MainMemItemKind;
  type_tag: number;
  size: number;
  ram_addr: number;
  dimensions: [number, number] | null;
  preview: string | null;
}

export interface MainMemListing {
  found: boolean;
  mcs_base: number;
  dir_table_addr: number;
  total_bytes: number;
  used_bytes: number;
  free_bytes: number;
  directories: string[];
  items: MainMemEntry[];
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

type MemoryTab = "fls0" | "mainmem";
type MainMemCategory = "all" | "program" | "list" | "matrix" | "other";

const MM_CATEGORIES: Array<{ id: MainMemCategory; label: string }> = [
  { id: "all", label: "All" },
  { id: "program", label: "Programs" },
  { id: "list", label: "Lists" },
  { id: "matrix", label: "Matrices" },
  { id: "other", label: "Other" },
];

const MM_KIND_LABEL: Record<MainMemItemKind, string> = {
  program: "PROGRAM",
  list: "LIST",
  matrix: "MATRIX",
  alpha_var: "ALPHA",
  vwin: "V-WIN",
  ydata: "Y-DATA",
  picture: "PICT",
  capture: "CAPTURE",
  stat: "STAT",
  equation: "EQUATION",
  other: "OTHER",
};

const MM_KIND_ORDER: Record<MainMemItemKind, number> = {
  program: 0,
  list: 1,
  matrix: 2,
  alpha_var: 3,
  vwin: 4,
  ydata: 5,
  picture: 6,
  capture: 7,
  equation: 8,
  stat: 9,
  other: 10,
};

const MM_UNAVAILABLE_MSG =
  "Load a Casio ROM and boot to Main Menu to inspect live Main Memory (MCS) in RAM.";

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

function formatRamAddr(addr: number): string {
  const hex = (addr >>> 0).toString(16).toUpperCase().padStart(8, "0");
  return `0x${hex.slice(0, 4)}_${hex.slice(4)}`;
}

function sanitizeExportFilename(name: string): string {
  const cleaned = name.replace(/[<>:"/\\|?*\x00-\x1f]/g, "_").trim();
  return cleaned || "ITEM";
}

function mainMemCategoryFor(kind: MainMemItemKind): Exclude<MainMemCategory, "all"> {
  if (kind === "program") return "program";
  if (kind === "list") return "list";
  if (kind === "matrix") return "matrix";
  return "other";
}

function formatDimensions(item: MainMemEntry): string | null {
  if (!item.dimensions) return null;
  const [rows, cols] = item.dimensions;
  if (item.kind === "list") {
    return `${rows} ${rows === 1 ? "item" : "items"}`;
  }
  return `${rows}×${cols}`;
}

function formatMainMemPreview(item: MainMemEntry): string | null {
  if (item.preview === null || item.preview.length === 0) return null;
  if (item.kind === "matrix" && item.preview.startsWith("[[")) {
    return item.preview.replace(/\], \[/g, "],\n [");
  }
  return item.preview;
}

async function copyTextToClipboard(text: string): Promise<void> {
  if (navigator.clipboard?.writeText) {
    await navigator.clipboard.writeText(text);
    return;
  }
  const ta = document.createElement("textarea");
  ta.value = text;
  ta.style.position = "fixed";
  ta.style.opacity = "0";
  document.body.appendChild(ta);
  ta.select();
  const ok = document.execCommand("copy");
  ta.remove();
  if (!ok) {
    throw new Error("Clipboard write is not supported in this browser.");
  }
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
  private emu: EmuClient;
  private cb: FilesModalCallbacks;

  private titleEl: HTMLElement | null;
  private footerHintEl: HTMLElement | null;
  private tabFlsBtn: HTMLButtonElement;
  private tabMmBtn: HTMLButtonElement;
  private flsPane: HTMLElement;
  private mmPane: HTMLElement;
  private activeTab: MemoryTab = "fls0";

  // Storage Memory (fls0) elements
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
  private btnNewBasic: HTMLButtonElement;
  private flsRefreshSeq = 0;

  // Main Memory (MCS) elements & state
  private mmWarnBanner: HTMLElement;
  private mmStatsEl: HTMLElement;
  private mmBarUsed: HTMLElement;
  private mmBtnRefresh: HTMLButtonElement;
  private mmBtnExportAll: HTMLButtonElement;
  private mmFilterBar: HTMLElement;
  private mmFilterBtns = new Map<MainMemCategory, HTMLButtonElement>();
  private mmStatusBanner: HTMLElement;
  private mmListEl: HTMLElement;
  private mmFilter: MainMemCategory = "all";
  private mmListing: MainMemListing | null = null;
  private mmRefreshSeq = 0;

  // Casio BASIC editor dialog state
  private basicDialog: HTMLDialogElement;
  private basicTitleEl: HTMLElement;
  private basicFilePill: HTMLElement;
  private basicProgSelect: HTMLSelectElement;
  private basicLockPill: HTMLElement;
  private basicNewRow: HTMLElement;
  private basicNameInput: HTMLInputElement;
  private basicFilePreview: HTMLElement;
  private basicBanner: HTMLElement;
  private basicTextarea: HTMLTextAreaElement;
  private basicStatsEl: HTMLElement;
  private basicBtnSave: HTMLButtonElement;
  private basicBtnSaveImport: HTMLButtonElement;

  private basicMode: "new" | "edit" = "new";
  private basicSourceFilename = "";
  private basicContainerBytes: Uint8Array | null = null;
  private basicPrograms: G1mProgramInfo[] = [];
  private basicActiveProgName = "";
  private basicCleanSource = "";

  constructor(
    dialog: HTMLDialogElement,
    emu: EmuClient,
    callbacks: FilesModalCallbacks,
    signal: AbortSignal,
  ) {
    this.dialog = dialog;
    this.emu = emu;
    this.cb = callbacks;

    this.titleEl = dialog.querySelector("#files-modal-title");
    this.footerHintEl = dialog.querySelector(".fls-footer-hint");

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

    // Inject segmented Memory tab switcher + Main Memory (MCS) inspector pane inside .modal-body
    const modalBody = dialog.querySelector(".modal-body")!;
    const existingFlsNodes = Array.from(modalBody.childNodes);

    const tabs = document.createElement("div");
    tabs.className = "mem-tabs";
    tabs.setAttribute("role", "tablist");
    tabs.setAttribute("aria-label", "Calculator memory regions");

    this.tabFlsBtn = document.createElement("button");
    this.tabFlsBtn.type = "button";
    this.tabFlsBtn.className = "mem-tab-btn active";
    this.tabFlsBtn.setAttribute("role", "tab");
    this.tabFlsBtn.setAttribute("aria-selected", "true");
    this.tabFlsBtn.innerHTML = `Storage Memory <code>fls0</code>`;

    this.tabMmBtn = document.createElement("button");
    this.tabMmBtn.type = "button";
    this.tabMmBtn.className = "mem-tab-btn";
    this.tabMmBtn.setAttribute("role", "tab");
    this.tabMmBtn.setAttribute("aria-selected", "false");
    this.tabMmBtn.innerHTML = `Main Memory <code>MCS</code>`;

    tabs.append(this.tabFlsBtn, this.tabMmBtn);

    this.flsPane = document.createElement("div");
    this.flsPane.className = "mem-pane";
    this.flsPane.setAttribute("role", "tabpanel");
    for (const node of existingFlsNodes) {
      this.flsPane.appendChild(node);
    }

    const mmBuilt = this.buildMainMemPane(signal);
    this.mmPane = mmBuilt.pane;
    this.mmWarnBanner = mmBuilt.warnBanner;
    this.mmStatsEl = mmBuilt.statsEl;
    this.mmBarUsed = mmBuilt.barUsed;
    this.mmBtnRefresh = mmBuilt.btnRefresh;
    this.mmBtnExportAll = mmBuilt.btnExportAll;
    this.mmFilterBar = mmBuilt.filterBar;
    this.mmStatusBanner = mmBuilt.statusBanner;
    this.mmListEl = mmBuilt.listEl;

    modalBody.append(tabs, this.flsPane, this.mmPane);

    this.tabFlsBtn.addEventListener("click", () => this.setActiveTab("fls0"), { signal });
    this.tabMmBtn.addEventListener("click", () => this.setActiveTab("mainmem"), { signal });

    // Inject "+ New BASIC" button into Files modal toolbar without editing index.html
    this.btnNewBasic = document.createElement("button");
    this.btnNewBasic.type = "button";
    this.btnNewBasic.className = "btn basic-new-btn";
    this.btnNewBasic.textContent = "+ New BASIC";
    this.btnNewBasic.title = "Create a new Casio BASIC (.g1m) program";
    const footerActions = this.btnInstall.parentElement;
    if (footerActions) {
      footerActions.insertBefore(this.btnNewBasic, this.btnInstall);
    }

    // Build Casio BASIC editor dialog dynamically
    const built = this.buildBasicEditorDialog(signal);
    this.basicDialog = built.dialog;
    this.basicTitleEl = built.titleEl;
    this.basicFilePill = built.filePill;
    this.basicProgSelect = built.progSelect;
    this.basicLockPill = built.lockPill;
    this.basicNewRow = built.newRow;
    this.basicNameInput = built.nameInput;
    this.basicFilePreview = built.filePreview;
    this.basicBanner = built.banner;
    this.basicTextarea = built.textarea;
    this.basicStatsEl = built.statsEl;
    this.basicBtnSave = built.btnSave;
    this.basicBtnSaveImport = built.btnSaveImport;

    this.btnNewBasic.addEventListener("click", () => this.openNewBasicEditor(), { signal });

    const close = () => this.dialog.close();
    dialog.querySelector("#fls-close")!.addEventListener("click", close, { signal });
    dialog.querySelector("#fls-done")!.addEventListener("click", close, { signal });

    const openPicker = () => {
      if (this.emu.isUsingTestRom()) return;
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
        if (!this.emu.isUsingTestRom()) {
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
      async () => {
        if (this.emu.isUsingTestRom()) return;
        this.btnOptimize.disabled = true;
        try {
          await this.emu.fls0_optimize();
          this.setBanner("Storage Memory optimized and deleted space reclaimed.", "ok");
          await this.refresh();
          void this.cb.persistFlash();
        } catch (err) {
          this.setBanner(errorMessage(err), "error");
        } finally {
          this.btnOptimize.disabled = false;
        }
      },
      { signal },
    );
  }

  open(): void {
    this.clearBanner();
    this.clearMainMemBanner();
    if (this.activeTab === "mainmem") {
      void this.refreshMainMem();
    } else {
      void this.refresh();
    }
    this.dialog.showModal();
  }

  private setActiveTab(tab: MemoryTab): void {
    this.activeTab = tab;
    const isFls = tab === "fls0";

    this.tabFlsBtn.classList.toggle("active", isFls);
    this.tabFlsBtn.setAttribute("aria-selected", String(isFls));
    this.tabMmBtn.classList.toggle("active", !isFls);
    this.tabMmBtn.setAttribute("aria-selected", String(!isFls));

    this.flsPane.classList.toggle("hidden", !isFls);
    this.mmPane.classList.toggle("hidden", isFls);
    this.btnInstall.classList.toggle("hidden", !isFls);
    this.btnNewBasic.classList.toggle("hidden", !isFls);

    if (this.titleEl) {
      this.titleEl.innerHTML = isFls
        ? "Storage Memory (<code>fls0</code>)"
        : "Main Memory (<code>MCS</code>)";
    }
    if (this.footerHintEl) {
      this.footerHintEl.innerHTML = isFls
        ? "Tip: drop <code>.g1a</code> or <code>.g1m</code> onto the calculator to install &amp; run"
        : "Live read-only snapshot of Casio Main Memory (<code>MCS</code>) in RAM";
    }

    if (isFls) {
      void this.refresh();
    } else {
      void this.refreshMainMem();
    }
  }

  private buildMainMemPane(signal: AbortSignal) {
    const pane = document.createElement("div");
    pane.className = "mem-pane mm-pane hidden";
    pane.setAttribute("role", "tabpanel");

    const warnBanner = document.createElement("div");
    warnBanner.className = "usb-banner warn hidden";
    warnBanner.textContent = MM_UNAVAILABLE_MSG;

    const summaryBox = document.createElement("div");
    summaryBox.className = "fls-storage-box mm-summary-box";

    const topRow = document.createElement("div");
    topRow.className = "mm-summary-row";

    const statsEl = document.createElement("span");
    statsEl.className = "fls-stats mm-stats";
    statsEl.textContent = "Inspecting Main Memory…";

    const summaryActions = document.createElement("div");
    summaryActions.className = "mm-summary-actions";

    const btnRefresh = document.createElement("button");
    btnRefresh.type = "button";
    btnRefresh.className = "btn sm";
    btnRefresh.textContent = "Refresh";
    btnRefresh.title = "Re-scan live Main Memory (MCS) in SH7305 RAM";

    const btnExportAll = document.createElement("button");
    btnExportAll.type = "button";
    btnExportAll.className = "btn sm primary";
    btnExportAll.textContent = "Export All (.g1m)";
    btnExportAll.title = "Export all Main Memory items into mainmem-backup.g1m";
    btnExportAll.disabled = true;

    summaryActions.append(btnRefresh, btnExportAll);
    topRow.append(statsEl, summaryActions);

    const bar = document.createElement("div");
    bar.className = "fls-bar";
    bar.setAttribute("aria-label", "Main Memory usage");
    const barUsed = document.createElement("div");
    barUsed.className = "mm-bar-used";
    bar.appendChild(barUsed);

    summaryBox.append(topRow, bar);

    const filterBar = document.createElement("div");
    filterBar.className = "mm-filter-bar";
    filterBar.setAttribute("role", "group");
    filterBar.setAttribute("aria-label", "Filter Main Memory items by category");

    for (const cat of MM_CATEGORIES) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = `mm-chip${cat.id === "all" ? " active" : ""}`;
      btn.dataset.category = cat.id;
      btn.textContent = `${cat.label} (0)`;
      btn.addEventListener(
        "click",
        () => {
          if (this.mmFilter === cat.id) return;
          this.mmFilter = cat.id;
          this.renderMainMemItems();
        },
        { signal },
      );
      this.mmFilterBtns.set(cat.id, btn);
      filterBar.appendChild(btn);
    }

    const statusBanner = document.createElement("div");
    statusBanner.className = "usb-banner hidden";

    const listEl = document.createElement("div");
    listEl.className = "mm-item-list";

    pane.append(warnBanner, summaryBox, filterBar, statusBanner, listEl);

    btnRefresh.addEventListener("click", () => void this.refreshMainMem(), { signal });
    btnExportAll.addEventListener("click", () => void this.exportAllMainMem(), { signal });

    return {
      pane,
      warnBanner,
      statsEl,
      barUsed,
      btnRefresh,
      btnExportAll,
      filterBar,
      statusBanner,
      listEl,
    };
  }

  private clearMainMemBanner(): void {
    this.mmStatusBanner.classList.add("hidden");
    this.mmStatusBanner.classList.remove("ok", "error");
    this.mmStatusBanner.textContent = "";
  }

  private setMainMemBanner(msg: string, variant: "ok" | "error"): void {
    this.mmStatusBanner.textContent = msg;
    this.mmStatusBanner.classList.remove("hidden", "ok", "error");
    this.mmStatusBanner.classList.add(variant);
  }

  private async exportAllMainMem(): Promise<void> {
    this.clearMainMemBanner();
    this.mmBtnExportAll.disabled = true;
    try {
      const bytes = await this.emu.mainmem_export_all_g1m();
      const filename = "mainmem-backup.g1m";
      triggerDownload(filename, bytes);
      const msg = `Exported ${filename} (${formatSize(bytes.length)})`;
      this.setMainMemBanner(msg, "ok");
      this.cb.showToast(msg, "ok");
    } catch (err) {
      const msg = errorMessage(err);
      this.setMainMemBanner(msg, "error");
      this.cb.showToast(msg, "error");
    } finally {
      const hasExportable =
        this.mmListing?.found === true && this.mmListing.items.some((it) => it.size > 0);
      this.mmBtnExportAll.disabled = !hasExportable;
    }
  }

  private async refreshMainMem(): Promise<void> {
    const seq = ++this.mmRefreshSeq;
    this.clearMainMemBanner();

    if (this.emu.isUsingTestRom() || this.emu.isHleMode()) {
      this.mmListing = null;
      this.renderMainMemUnavailable();
      return;
    }

    this.mmBtnRefresh.disabled = true;
    try {
      const raw = await this.emu.mainmem_list_json();
      if (seq !== this.mmRefreshSeq) return;
      const listing = JSON.parse(raw) as MainMemListing;
      this.mmListing = listing;

      if (!listing.found) {
        this.renderMainMemUnavailable();
        return;
      }

      this.mmWarnBanner.classList.add("hidden");
      this.mmFilterBar.classList.remove("hidden");
      this.mmListEl.classList.remove("hidden");

      const total = Math.max(1, listing.total_bytes);
      const usedPct = Math.min(100, (listing.used_bytes / total) * 100);
      this.mmBarUsed.style.width = `${usedPct.toFixed(2)}%`;

      const itemWord = listing.items.length === 1 ? "item" : "items";
      this.mmStatsEl.textContent = `${formatSize(listing.used_bytes)} used · ${formatSize(listing.free_bytes)} free (${formatSize(listing.total_bytes)} total) · ${listing.items.length} ${itemWord}`;

      const hasExportable = listing.items.some((it) => it.size > 0);
      this.mmBtnExportAll.disabled = !hasExportable;

      this.renderMainMemItems();
    } catch (err) {
      if (seq !== this.mmRefreshSeq) return;
      this.mmListing = null;
      this.mmBtnExportAll.disabled = true;
      this.mmStatsEl.textContent = "Failed to inspect Main Memory";
      this.mmBarUsed.style.width = "0%";
      this.setMainMemBanner(errorMessage(err), "error");
      this.mmListEl.innerHTML = "";
    } finally {
      if (seq === this.mmRefreshSeq) {
        this.mmBtnRefresh.disabled = false;
      }
    }
  }

  private renderMainMemUnavailable(): void {
    this.mmWarnBanner.textContent = MM_UNAVAILABLE_MSG;
    this.mmWarnBanner.classList.remove("hidden");
    this.mmStatsEl.textContent = "Main Memory (MCS) unavailable";
    this.mmBarUsed.style.width = "0%";
    this.mmBtnExportAll.disabled = true;
    this.mmFilterBar.classList.add("hidden");
    this.mmListEl.innerHTML = "";
    this.mmListEl.classList.add("hidden");
  }

  private renderMainMemItems(): void {
    const listing = this.mmListing;
    if (!listing || !listing.found) {
      this.renderMainMemUnavailable();
      return;
    }

    const counts: Record<MainMemCategory, number> = {
      all: listing.items.length,
      program: 0,
      list: 0,
      matrix: 0,
      other: 0,
    };
    for (const item of listing.items) {
      counts[mainMemCategoryFor(item.kind)]++;
    }

    for (const cat of MM_CATEGORIES) {
      const btn = this.mmFilterBtns.get(cat.id);
      if (!btn) continue;
      btn.classList.toggle("active", this.mmFilter === cat.id);
      btn.textContent = "";
      btn.append(document.createTextNode(cat.label));
      const countSpan = document.createElement("span");
      countSpan.className = "mm-chip-count";
      countSpan.textContent = String(counts[cat.id]);
      btn.appendChild(countSpan);
    }

    const filtered = listing.items.filter(
      (item) => this.mmFilter === "all" || mainMemCategoryFor(item.kind) === this.mmFilter,
    );

    this.mmListEl.innerHTML = "";
    if (listing.items.length === 0) {
      this.mmListEl.innerHTML = `<div class="fls-empty">Main Memory (MCS) is currently empty. Create a program, list, or matrix on the calculator, then click Refresh.</div>`;
      return;
    }
    if (filtered.length === 0) {
      const activeLabel =
        MM_CATEGORIES.find((c) => c.id === this.mmFilter)?.label.toLowerCase() ?? "matching";
      this.mmListEl.innerHTML = `<div class="fls-empty">No ${activeLabel} items in Main Memory.</div>`;
      return;
    }

    const sorted = [...filtered].sort((a, b) => {
      const kd = (MM_KIND_ORDER[a.kind] ?? 99) - (MM_KIND_ORDER[b.kind] ?? 99);
      if (kd !== 0) return kd;
      const dd = a.dir.localeCompare(b.dir);
      if (dd !== 0) return dd;
      return a.name.localeCompare(b.name);
    });

    for (const item of sorted) {
      this.mmListEl.appendChild(this.createMainMemCard(item));
    }
  }

  private createMainMemCard(item: MainMemEntry): HTMLElement {
    const card = document.createElement("div");
    card.className = "mm-card";

    const head = document.createElement("div");
    head.className = "mm-card-head";

    const meta = document.createElement("div");
    meta.className = "mm-card-meta";

    const kindPill = document.createElement("span");
    kindPill.className = `mm-kind-pill kind-${item.kind}`;
    kindPill.textContent = MM_KIND_LABEL[item.kind] ?? item.kind.toUpperCase();

    const nameEl = document.createElement("span");
    nameEl.className = "mm-item-name";
    nameEl.textContent = item.name;

    const dirBadge = document.createElement("span");
    dirBadge.className = "mm-dir-badge";
    dirBadge.textContent = item.dir;
    dirBadge.title = `MCS directory: ${item.dir}`;

    meta.append(kindPill, nameEl, dirBadge);

    const dimsText = formatDimensions(item);
    if (dimsText) {
      const dimBadge = document.createElement("span");
      dimBadge.className = "mm-dim-badge";
      dimBadge.textContent = dimsText;
      meta.appendChild(dimBadge);
    }

    const actions = document.createElement("div");
    actions.className = "mm-card-actions";

    if (item.kind === "program") {
      const btnCopy = document.createElement("button");
      btnCopy.type = "button";
      btnCopy.className = "btn sm";
      btnCopy.textContent = "Copy BASIC";
      btnCopy.title = `Copy detokenized Casio BASIC source of ${item.name}`;
      btnCopy.addEventListener("click", async () => {
        try {
          await copyTextToClipboard(item.preview ?? "");
          this.cb.showToast(`Copied ${item.name} BASIC source to clipboard`, "ok");
        } catch (err) {
          this.cb.showToast(`Copy failed: ${errorMessage(err)}`, "error");
        }
      });
      actions.appendChild(btnCopy);
    }

    const btnExport = document.createElement("button");
    btnExport.type = "button";
    btnExport.className = "btn sm primary";
    btnExport.textContent = "Export .g1m";
    btnExport.title = `Export ${item.dir}/${item.name} as a .g1m file`;
    btnExport.addEventListener("click", async () => {
      this.clearMainMemBanner();
      btnExport.disabled = true;
      try {
        const bytes = await this.emu.mainmem_export_item_g1m(item.dir, item.name);
        const filename = `${sanitizeExportFilename(item.name)}.g1m`;
        triggerDownload(filename, bytes);
        this.cb.showToast(`Exported ${filename} (${formatSize(bytes.length)})`, "ok");
      } catch (err) {
        const msg = errorMessage(err);
        this.setMainMemBanner(msg, "error");
        this.cb.showToast(msg, "error");
      } finally {
        btnExport.disabled = false;
      }
    });
    actions.appendChild(btnExport);

    head.append(meta, actions);

    const sub = document.createElement("div");
    sub.className = "mm-card-sub";
    sub.textContent = `${formatSize(item.size)} · ${formatRamAddr(item.ram_addr)}`;

    card.append(head, sub);

    const previewText = formatMainMemPreview(item);
    if (previewText !== null) {
      const previewWrap = document.createElement("div");
      previewWrap.className = "mm-preview-wrap";

      const pre = document.createElement("pre");
      pre.className = "mm-preview";
      pre.textContent = previewText;

      const lineCount = previewText.split("\n").length;
      const isLong = lineCount > 5 || previewText.length > 240;

      previewWrap.appendChild(pre);

      if (isLong) {
        pre.classList.add("collapsed");
        const toggleBtn = document.createElement("button");
        toggleBtn.type = "button";
        toggleBtn.className = "mm-preview-toggle";
        toggleBtn.textContent =
          lineCount > 5 ? `Show all ${lineCount} lines` : "Show full preview";
        toggleBtn.addEventListener("click", () => {
          const collapsed = pre.classList.toggle("collapsed");
          toggleBtn.textContent = collapsed
            ? lineCount > 5
              ? `Show all ${lineCount} lines`
              : "Show full preview"
            : "Collapse preview";
        });
        previewWrap.appendChild(toggleBtn);
      }

      card.appendChild(previewWrap);
    }

    return card;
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
   * When `autoRun` is true (e.g. dropped directly onto the calculator):
   *   - Single `.g1a`: installs, reboots, and immediately launches the add-in.
   *   - Single `.g1m`/`.g2m`: installs and imports into Main Memory (opening PRGM if applicable).
   *   - Multiple files: installs all and reboots to Main Menu so new add-ins appear.
   */
  async installFiles(files: FileList | File[], autoRun = false): Promise<void> {
    const fileArray = Array.from(files);
    if (this.emu.isUsingTestRom()) {
      const msg = "Load a calculator ROM first before installing .g1a or .g1m files.";
      if (this.dialog.open) this.setBanner(msg, "error");
      this.cb.showToast(msg, "error");
      return;
    }

    const installed: InstallResult[] = [];
    const errors: string[] = [];

    for (const file of fileArray) {
      try {
        const bytes = new Uint8Array(await file.arrayBuffer());
        const res = JSON.parse(await this.emu.fls0_write_file(file.name, bytes)) as InstallResult;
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
    if (autoRun && installed.length === 1) {
      const only = installed[0];
      if (only.kind === "g1a") {
        try {
          await this.runAddIn(only.filename);
          toastMsg = `Installed & launched ${only.filename}`;
        } catch (err) {
          await this.rebootToMainMenu();
          toastMsg = `Installed ${only.filename} (${errorMessage(err)})`;
        }
      } else if (only.kind === "g1m") {
        try {
          await this.importG1m(only.filename);
          toastMsg = `Installed & imported ${only.filename} to Main Memory`;
        } catch (err) {
          await this.rebootToMainMenu();
          toastMsg = `Installed ${only.filename} to fls0 (${errorMessage(err)})`;
        }
      } else {
        toastMsg = `Installed ${only.filename} (${formatSize(only.size)}) to Storage Memory`;
      }
    } else {
      const hasAddIn = installed.some((r) => r.kind === "g1a");
      if (autoRun && hasAddIn) {
        await this.rebootToMainMenu();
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
      await this.refresh();
    }
    this.cb.showToast(toastMsg, errors.length > 0 ? "error" : "ok");
    await this.cb.persistFlash();
  }

  private async rebootToMainMenu(): Promise<void> {
    await this.emu.reset();
    this.cb.syncRtc();
    await this.emu.boot_to_idle(240);
    this.cb.unpause();
    this.cb.syncBacklight(true);
    this.cb.refreshLcd(true);
    this.cb.onMachineReset();
  }

  private async runAddIn(filename: string): Promise<void> {
    await this.emu.launch_fls0_addin(filename);
    this.cb.syncRtc();
    this.cb.unpause();
    this.cb.syncBacklight(true);
    this.cb.refreshLcd(true);
    this.cb.onMachineReset();
  }

  private async importG1m(filename: string): Promise<void> {
    await this.emu.import_fls0_g1m(filename, true);
    this.cb.syncRtc();
    this.cb.unpause();
    this.cb.syncBacklight(true);
    this.cb.refreshLcd(true);
    this.cb.onMachineReset();
  }

  async refresh(): Promise<void> {
    const seq = ++this.flsRefreshSeq;
    const isTestRom = this.emu.isUsingTestRom();
    this.testRomBanner.classList.toggle("hidden", !isTestRom);
    this.btnInstall.disabled = isTestRom;
    this.dropzone.classList.toggle("disabled", isTestRom);

    if (isTestRom) {
      this.storageStats.textContent = "Unavailable on Test ROM";
      this.barUsed.style.width = "0%";
      this.barReclaim.style.width = "0%";
      this.btnOptimize.classList.add("hidden");
      this.listEl.innerHTML = `<div class="fls-empty">Load your fx-9860GII ROM to manage Storage Memory, or drop a <code>.g1a</code> add-in to run directly in HLE mode (no ROM required).</div>`;
      return;
    }

    let listing: Fls0Listing;
    try {
      listing = JSON.parse(await this.emu.fls0_list_json()) as Fls0Listing;
    } catch (err) {
      if (seq !== this.flsRefreshSeq) return;
      this.setBanner(errorMessage(err), "error");
      return;
    }
    if (seq !== this.flsRefreshSeq) return;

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
        btnRun.addEventListener("click", async () => {
          btnRun.disabled = true;
          try {
            await this.runAddIn(f.name);
            this.dialog.close();
            this.cb.showToast(`Launched ${f.name}`, "ok");
            void this.cb.persistFlash();
          } catch (err) {
            this.setBanner(errorMessage(err), "error");
          } finally {
            btnRun.disabled = false;
          }
        });
        actions.appendChild(btnRun);
      } else if (f.kind === "g1m" && f.folder === null) {
        const hasProgram = f.items.some((it) => it.type.toUpperCase() === "PROGRAM");
        if (hasProgram) {
          const btnEdit = document.createElement("button");
          btnEdit.type = "button";
          btnEdit.className = "btn sm";
          btnEdit.textContent = "Edit BASIC";
          btnEdit.title = `Edit Casio BASIC program inside ${f.name}`;
          btnEdit.addEventListener("click", () => void this.openEditBasicEditor(f.name));
          actions.appendChild(btnEdit);
        }

        const btnImport = document.createElement("button");
        btnImport.type = "button";
        btnImport.className = "btn sm primary";
        btnImport.textContent = "Import";
        btnImport.title = `Copy ${f.name} into calculator Main Memory`;
        btnImport.addEventListener("click", async () => {
          btnImport.disabled = true;
          try {
            await this.importG1m(f.name);
            this.dialog.close();
            this.cb.showToast(`Imported ${f.name} to Main Memory`, "ok");
            void this.cb.persistFlash();
          } catch (err) {
            this.setBanner(errorMessage(err), "error");
          } finally {
            btnImport.disabled = false;
          }
        });
        actions.appendChild(btnImport);
      } else if (
        f.kind === "g1m" &&
        f.items.some((it) => it.type.toUpperCase() === "PROGRAM")
      ) {
        const btnEdit = document.createElement("button");
        btnEdit.type = "button";
        btnEdit.className = "btn sm";
        btnEdit.textContent = "Edit BASIC";
        btnEdit.title = `Edit Casio BASIC program inside ${f.name}`;
        btnEdit.addEventListener("click", () => void this.openEditBasicEditor(f.name));
        actions.appendChild(btnEdit);
      }

      const btnDl = document.createElement("button");
      btnDl.type = "button";
      btnDl.className = "btn sm";
      btnDl.textContent = "Export";
      btnDl.title = `Download ${f.name}`;
      btnDl.addEventListener("click", async () => {
        btnDl.disabled = true;
        try {
          const bytes = await this.emu.fls0_read_file(f.name);
          triggerDownload(f.name, bytes);
        } catch (err) {
          this.setBanner(errorMessage(err), "error");
        } finally {
          btnDl.disabled = false;
        }
      });
      actions.appendChild(btnDl);

      const btnDel = document.createElement("button");
      btnDel.type = "button";
      btnDel.className = "btn sm danger";
      btnDel.textContent = "Delete";
      btnDel.title = `Delete ${f.name} from Storage Memory`;
      btnDel.addEventListener("click", async () => {
        if (!window.confirm(`Delete ${f.name} from Storage Memory?`)) return;
        btnDel.disabled = true;
        try {
          await this.emu.fls0_delete_file(f.name);
          this.setBanner(`Deleted ${f.name}. Reset to refresh the Main Menu.`, "ok");
          await this.refresh();
          void this.cb.persistFlash();
        } catch (err) {
          this.setBanner(errorMessage(err), "error");
        } finally {
          btnDel.disabled = false;
        }
      });
      actions.appendChild(btnDel);

      row.appendChild(lead);
      row.appendChild(info);
      row.appendChild(actions);
      this.listEl.appendChild(row);
    }
  }

  private buildBasicEditorDialog(signal: AbortSignal) {
    const dialog = document.createElement("dialog");
    dialog.id = "basic-editor-modal";
    dialog.className = "basic-modal";
    dialog.setAttribute("aria-label", "Casio BASIC Editor");

    const header = document.createElement("div");
    header.className = "modal-header";

    const headerLeft = document.createElement("div");
    headerLeft.className = "basic-header-left";

    const titleEl = document.createElement("h2");
    titleEl.textContent = "Casio BASIC Editor";

    const filePill = document.createElement("span");
    filePill.className = "basic-file-pill hidden";

    const progSelect = document.createElement("select");
    progSelect.className = "basic-prog-select hidden";
    progSelect.setAttribute("aria-label", "Select BASIC program");

    const lockPill = document.createElement("span");
    lockPill.className = "basic-lock-pill hidden";
    lockPill.textContent = "Password Protected";

    headerLeft.append(titleEl, filePill, progSelect, lockPill);

    const btnClose = document.createElement("button");
    btnClose.type = "button";
    btnClose.className = "icon-btn";
    btnClose.setAttribute("aria-label", "Close");
    btnClose.textContent = "×";
    header.append(headerLeft, btnClose);

    const body = document.createElement("div");
    body.className = "basic-body";

    const newRow = document.createElement("div");
    newRow.className = "basic-meta-row";

    const nameField = document.createElement("label");
    nameField.className = "basic-field";
    nameField.textContent = "Program name (1–8 chars):";

    const nameInput = document.createElement("input");
    nameInput.type = "text";
    nameInput.className = "basic-input";
    nameInput.maxLength = 8;
    nameInput.placeholder = "HELLO";
    nameInput.spellcheck = false;
    nameInput.autocomplete = "off";
    nameField.appendChild(nameInput);

    const filePreview = document.createElement("span");
    filePreview.className = "basic-filename-preview";
    newRow.append(nameField, filePreview);

    const tokenBar = document.createElement("div");
    tokenBar.className = "basic-token-bar";
    const tokLabel = document.createElement("span");
    tokLabel.className = "basic-token-label";
    tokLabel.textContent = "Insert";
    tokenBar.appendChild(tokLabel);

    for (const snip of BASIC_SNIPPETS) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "basic-tok-btn";
      btn.textContent = snip.label;
      btn.title = snip.title;
      btn.addEventListener("click", () => this.insertBasicSnippet(snip.insert), { signal });
      tokenBar.appendChild(btn);
    }

    const banner = document.createElement("div");
    banner.className = "usb-banner hidden";

    const editorWrap = document.createElement("div");
    editorWrap.className = "basic-editor-wrap";

    const textarea = document.createElement("textarea");
    textarea.className = "basic-textarea";
    textarea.spellcheck = false;
    textarea.autocapitalize = "off";
    textarea.setAttribute("aria-label", "Casio BASIC source code");

    const statsEl = document.createElement("div");
    statsEl.className = "basic-statusbar";

    editorWrap.append(textarea, statsEl);
    body.append(newRow, tokenBar, banner, editorWrap);

    const footer = document.createElement("div");
    footer.className = "basic-footer";

    const footerLeft = document.createElement("div");
    footerLeft.className = "basic-footer-left";
    const btnDownload = document.createElement("button");
    btnDownload.type = "button";
    btnDownload.className = "btn";
    btnDownload.textContent = "Download .g1m";
    footerLeft.appendChild(btnDownload);

    const footerActions = document.createElement("div");
    footerActions.className = "basic-footer-actions";
    const btnCancel = document.createElement("button");
    btnCancel.type = "button";
    btnCancel.className = "btn";
    btnCancel.textContent = "Cancel";

    const btnSave = document.createElement("button");
    btnSave.type = "button";
    btnSave.className = "btn primary";
    btnSave.textContent = "Save to fls0";

    const btnSaveImport = document.createElement("button");
    btnSaveImport.type = "button";
    btnSaveImport.className = "btn";
    btnSaveImport.textContent = "Save & Import";
    btnSaveImport.title = "Save to fls0 and copy into calculator Main Memory (PRGM)";

    footerActions.append(btnCancel, btnSaveImport, btnSave);
    footer.append(footerLeft, footerActions);

    dialog.append(header, body, footer);
    document.body.appendChild(dialog);
    signal.addEventListener("abort", () => dialog.remove(), { once: true });

    const closeEditor = () => {
      if (this.isBasicDirty() && !window.confirm("Discard unsaved BASIC edits?")) {
        return;
      }
      dialog.close();
    };
    btnClose.addEventListener("click", closeEditor, { signal });
    btnCancel.addEventListener("click", closeEditor, { signal });

    nameInput.addEventListener(
      "input",
      () => {
        const cleaned = nameInput.value.toUpperCase().replace(/[^A-Z0-9_\-@$.~]/g, "").slice(0, 8);
        if (nameInput.value !== cleaned) nameInput.value = cleaned;
        this.updateBasicMetaUI();
      },
      { signal },
    );

    progSelect.addEventListener(
      "change",
      () => {
        const nextName = progSelect.value;
        if (nextName === this.basicActiveProgName) return;
        if (this.isBasicDirty() && !window.confirm("Discard unsaved changes to this program?")) {
          progSelect.value = this.basicActiveProgName;
          return;
        }
        void this.selectBasicProgram(nextName);
      },
      { signal },
    );

    textarea.addEventListener("input", () => this.updateBasicStats(), { signal });
    textarea.addEventListener(
      "keydown",
      (e) => {
        if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "s") {
          e.preventDefault();
          if (!this.basicBtnSave.disabled) {
            void this.saveBasicToFls0(false);
          }
        }
      },
      { signal },
    );

    btnDownload.addEventListener("click", () => void this.downloadBasicG1m(), { signal });
    btnSave.addEventListener("click", () => void this.saveBasicToFls0(false), { signal });
    btnSaveImport.addEventListener("click", () => void this.saveBasicToFls0(true), { signal });

    return {
      dialog,
      titleEl,
      filePill,
      progSelect,
      lockPill,
      newRow,
      nameInput,
      filePreview,
      banner,
      textarea,
      statsEl,
      btnSave,
      btnSaveImport,
    };
  }

  private isBasicDirty(): boolean {
    return this.basicTextarea.value !== this.basicCleanSource;
  }

  private clearBasicBanner(): void {
    this.basicBanner.classList.add("hidden");
    this.basicBanner.classList.remove("ok", "error", "warn");
    this.basicBanner.textContent = "";
  }

  private setBasicBanner(msg: string, variant: "ok" | "error" | "warn"): void {
    this.basicBanner.textContent = msg;
    this.basicBanner.classList.remove("hidden", "ok", "error", "warn");
    this.basicBanner.classList.add(variant);
  }

  private insertBasicSnippet(text: string): void {
    const ta = this.basicTextarea;
    const start = ta.selectionStart ?? ta.value.length;
    const end = ta.selectionEnd ?? ta.value.length;
    ta.setRangeText(text, start, end, "end");
    ta.focus();
    this.updateBasicStats();
  }

  private updateBasicMetaUI(): void {
    const isTestRom = this.emu.isUsingTestRom();
    this.basicBtnSave.disabled = isTestRom;
    this.basicBtnSaveImport.disabled = isTestRom;
    this.basicBtnSave.title = isTestRom
      ? "Load a calculator ROM to save into Storage Memory (fls0)"
      : "Save .g1m program to Storage Memory (fls0)";

    if (this.basicMode === "new") {
      const name = this.basicNameInput.value.trim().toUpperCase() || "UNTITLED";
      this.basicFilePreview.textContent = `Saves as ${name}.g1m`;
    }
  }

  private updateBasicStats(): void {
    const src = this.basicTextarea.value;
    const lines = src.length === 0 ? 0 : src.split(/\r?\n/).length;
    const dirtyTag = this.isBasicDirty() ? " · Modified" : "";
    this.basicStatsEl.textContent = `${lines} ${lines === 1 ? "line" : "lines"} · ${src.length} chars${dirtyTag}  (Ctrl/Cmd+S to save)`;
  }

  private openNewBasicEditor(): void {
    this.basicMode = "new";
    this.basicSourceFilename = "";
    this.basicContainerBytes = null;
    this.basicPrograms = [];
    this.basicActiveProgName = "";

    this.basicTitleEl.textContent = "New Casio BASIC Program";
    this.basicFilePill.classList.add("hidden");
    this.basicProgSelect.classList.add("hidden");
    this.basicLockPill.classList.add("hidden");
    this.basicNewRow.classList.remove("hidden");
    this.basicNameInput.value = "HELLO";

    this.basicTextarea.value = DEFAULT_BASIC_TEMPLATE;
    this.basicCleanSource = DEFAULT_BASIC_TEMPLATE;
    this.clearBasicBanner();
    this.updateBasicMetaUI();
    this.updateBasicStats();

    this.basicDialog.showModal();
    this.basicNameInput.focus();
    this.basicNameInput.select();
  }

  private async openEditBasicEditor(filename: string): Promise<void> {
    try {
      const bytes = await this.emu.fls0_read_file(filename);
      const programs = JSON.parse(
        await this.emu.g1m_list_programs_json(bytes),
      ) as G1mProgramInfo[];
      if (programs.length === 0) {
        this.setBanner(`No Casio BASIC PROGRAM objects found in ${filename}.`, "error");
        return;
      }

      this.basicMode = "edit";
      this.basicSourceFilename = filename;
      this.basicContainerBytes = bytes;
      this.basicPrograms = programs;

      this.basicTitleEl.textContent = "Edit BASIC";
      this.basicFilePill.textContent = filename;
      this.basicFilePill.classList.remove("hidden");
      this.basicNewRow.classList.add("hidden");

      this.basicProgSelect.innerHTML = "";
      for (const prog of programs) {
        const opt = document.createElement("option");
        opt.value = prog.name;
        opt.textContent = `${prog.name} (${prog.size} B)`;
        this.basicProgSelect.appendChild(opt);
      }
      this.basicProgSelect.classList.toggle("hidden", programs.length <= 1);
      if (programs.length === 1) {
        this.basicFilePill.textContent = `${filename} · ${programs[0].name}`;
      }

      this.clearBasicBanner();
      await this.selectBasicProgram(programs[0].name);
      this.updateBasicMetaUI();
      this.basicDialog.showModal();
      this.basicTextarea.focus();
    } catch (err) {
      this.setBanner(errorMessage(err), "error");
    }
  }

  private async selectBasicProgram(progName: string): Promise<void> {
    const info = this.basicPrograms.find((p) => p.name === progName);
    this.basicActiveProgName = progName;
    this.basicProgSelect.value = progName;
    this.basicLockPill.classList.toggle("hidden", !(info?.password_protected ?? false));

    try {
      const source = this.basicContainerBytes
        ? await this.emu.g1m_extract_program(this.basicContainerBytes, progName)
        : (info?.source ?? "");
      this.basicTextarea.value = source;
      this.basicCleanSource = source;
      this.clearBasicBanner();
      this.updateBasicStats();
    } catch (err) {
      this.setBasicBanner(errorMessage(err), "error");
    }
  }

  private async buildCurrentG1m(): Promise<{
    filename: string;
    progName: string;
    bytes: Uint8Array;
  }> {
    const source = this.basicTextarea.value;
    if (this.basicMode === "new") {
      const progName = this.basicNameInput.value.trim().toUpperCase();
      if (!progName) {
        throw new Error("Enter a program name (1–8 characters).");
      }
      const bytes = await this.emu.g1m_build_program(progName, source);
      return { filename: `${progName}.g1m`, progName, bytes };
    }

    if (!this.basicContainerBytes) {
      throw new Error("Original .g1m container bytes are missing.");
    }
    const bytes = await this.emu.g1m_replace_program(
      this.basicContainerBytes,
      this.basicActiveProgName,
      source,
    );
    return {
      filename: this.basicSourceFilename,
      progName: this.basicActiveProgName,
      bytes,
    };
  }

  private async downloadBasicG1m(): Promise<void> {
    try {
      const { filename, bytes } = await this.buildCurrentG1m();
      triggerDownload(filename, bytes);
      this.setBasicBanner(`Downloaded ${filename} (${formatSize(bytes.length)}).`, "ok");
    } catch (err) {
      this.setBasicBanner(errorMessage(err), "error");
    }
  }

  private async saveBasicToFls0(andImport: boolean): Promise<void> {
    if (this.emu.isUsingTestRom()) {
      this.setBasicBanner("Load a calculator ROM first to save into fls0.", "error");
      return;
    }
    try {
      const { filename, progName, bytes } = await this.buildCurrentG1m();
      const res = JSON.parse(await this.emu.fls0_write_file(filename, bytes)) as InstallResult;
      this.basicCleanSource = this.basicTextarea.value;

      if (this.basicMode === "edit") {
        this.basicContainerBytes = bytes;
        this.basicPrograms = JSON.parse(
          await this.emu.g1m_list_programs_json(bytes),
        ) as G1mProgramInfo[];
      }

      await this.refresh();
      await this.cb.persistFlash();

      if (andImport) {
        await this.importG1m(res.filename);
        this.basicDialog.close();
        this.dialog.close();
        this.cb.showToast(`Saved ${progName} to ${res.filename} & imported to PRGM`, "ok");
      } else {
        const msg = `Saved ${progName} to ${res.filename} (${formatSize(res.size)})`;
        this.basicDialog.close();
        this.setBanner(msg, "ok");
        this.cb.showToast(msg, "ok");
      }
    } catch (err) {
      this.setBasicBanner(errorMessage(err), "error");
    }
  }
}
