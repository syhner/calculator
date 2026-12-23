/**
 * Built-in open-source `.g1a` add-in catalog and launcher modal.
 *
 * All bundled binaries are open-source SH-4A `.g1a` add-ins that run directly in HLE mode
 * without a Casio ROM (or can be installed into `fls0` when a real ROM is loaded).
 */

import "./addins.css";

export type AddInCategory = "games" | "utilities";
export type AddInFilter = "all" | AddInCategory;

export interface BundledAddIn {
  readonly id: string;
  readonly name: string;
  readonly category: AddInCategory;
  /** Filename inside `public/addins/`. */
  readonly file: string;
  /** 8.3 uppercase filename for installing into Casio `fls0` Storage Memory. */
  readonly fls0Name: string;
  readonly size: number;
  readonly description: string;
  readonly author: string;
  readonly license: "MIT" | "Unlicense" | "GPL-2.0 / BSD-3-Clause";
  readonly repoUrl: string;
  /** Authentic 30×18 monochrome Casio `.g1a` icon rows (big-endian u32 per row). */
  readonly icon: readonly number[];
}

export const BUNDLED_ADDINS: readonly BundledAddIn[] = [
  {
    id: "doom",
    name: "DOOM (Freedoom E1M1)",
    category: "games",
    file: "doom.g1a",
    fls0Name: "DOOM.G1A",
    size: 785120,
    description:
      "3D Doom engine (E1M1) with Clear-3D outlines, Textured & Grayscale modes (F5), automap (F4) & mini-HUD (F6). Arrows move, SHIFT fires, EXE uses.",
    author: "id Software / PrBoom / GBADoom / LoopyDOOM / Freedoom",
    license: "GPL-2.0 / BSD-3-Clause",
    repoUrl: "https://github.com/freedoom/freedoom",
    icon: [
      0x00000000, 0xfc78f31c, 0x7efdfbb8, 0x66cd9bb8, 0x66cd9bf8, 0x66cd9bf8,
      0x66cd9b58, 0x66cd9b58, 0x66cd9b58, 0x66cd9b18, 0x6ecd9b18, 0x7ecd9b18,
      0x7cfdfb38, 0x7878f378, 0x70306238, 0x60000018, 0x40000008, 0x00000000,
    ],
  },
  {
    id: "chessos",
    name: "ChessOS",
    category: "games",
    file: "chessos.g1a",
    fls0Name: "CHESSOS.G1A",
    size: 27248,
    description: "Complete chess game with built-in AI and two-player play.",
    author: "Wildchiken",
    license: "Unlicense",
    repoUrl: "https://github.com/Wildchiken/ChessOS",
    icon: [
      0x00000000, 0x00018000, 0x00078000, 0x000fc000, 0x001ec000, 0x003fc000,
      0x0039c000, 0x0031c000, 0x0003c000, 0x00078000, 0x00078000, 0x00078000,
      0x001fe000, 0x003ff000, 0x003ff000, 0x00000000, 0x00000000, 0x00000000,
    ],
  },
  {
    id: "fx-mines",
    name: "fx-mines",
    category: "games",
    file: "fx-mines.g1a",
    fls0Name: "FXMINES.G1A",
    size: 40092,
    description: "Classic Minesweeper with mine counter and flagging.",
    author: "asherhe",
    license: "MIT",
    repoUrl: "https://github.com/asherhe/fx-mines",
    icon: [
      0x454b9c04, 0x6d6a2004, 0x555b9804, 0x454a0404, 0x454bb804, 0x00000004,
      0x00400004, 0x005c0004, 0x007f0004, 0x007fc004, 0x007fe004, 0x007981fc,
      0x006001fc, 0x004001fc, 0x004001fc, 0x004001fc, 0x000001fc, 0x00000000,
    ],
  },
  {
    id: "base-n",
    name: "Base-N",
    category: "utilities",
    file: "base-n.g1a",
    fls0Name: "BASEN.G1A",
    size: 39076,
    description: "Binary, octal, decimal, and hexadecimal converter.",
    author: "joserodpt",
    license: "MIT",
    repoUrl: "https://github.com/joserodpt/casioCalcApps",
    icon: [
      0x80000004, 0x80000004, 0x804e4e04, 0x80caca04, 0x804a4a04, 0x804a4a04,
      0x80eeee04, 0x80000004, 0x80000004, 0x80000004, 0x80e0ce04, 0x80aa2804,
      0x80a44c04, 0x80aa8804, 0x80e0e804, 0x80000004, 0x80000004, 0x00000000,
    ],
  },
  {
    id: "physics",
    name: "Physics",
    category: "utilities",
    file: "physics.g1a",
    fls0Name: "PHYSICS.G1A",
    size: 74388,
    description: "Physics formulas, physical constants, and solvers.",
    author: "joserodpt",
    license: "MIT",
    repoUrl: "https://github.com/joserodpt/casioCalcApps",
    icon: [
      0x00383800, 0x0026c800, 0x00238800, 0x00210800, 0x00228800, 0x003ff800,
      0x01f45f00, 0x031bb180, 0x021bb080, 0x031bb180, 0x01f45f00, 0x003ff800,
      0x00228800, 0x00210800, 0x00238800, 0x0026c800, 0x00383800, 0x00000000,
    ],
  },
  {
    id: "chemistry",
    name: "Chemistry",
    category: "utilities",
    file: "chemistry.g1a",
    fls0Name: "CHEMIST.G1A",
    size: 69228,
    description: "Periodic table reference and chemistry calculations.",
    author: "joserodpt",
    license: "MIT",
    repoUrl: "https://github.com/joserodpt/casioCalcApps",
    icon: [
      0x00044000, 0x00044000, 0x00044000, 0x00044000, 0x00044000, 0x00044000,
      0x00082000, 0x00082000, 0x00101000, 0x00200800, 0x003ff800, 0x005ff400,
      0x007fbc00, 0x00fbfe00, 0x017ffd00, 0x01feff00, 0x03ffff80, 0x00000000,
    ],
  },
  {
    id: "electronics",
    name: "Electronics",
    category: "utilities",
    file: "electronics.g1a",
    fls0Name: "ELECTRO.G1A",
    size: 100716,
    description: "Resistor color codes, Ohm's law, and circuit calculators.",
    author: "joserodpt",
    license: "MIT",
    repoUrl: "https://github.com/joserodpt/casioCalcApps",
    icon: [
      0x00000000, 0x00000000, 0x00000000, 0x00000000, 0x00fffc00, 0x0136d200,
      0x0136d200, 0x0136d200, 0xff36d3fc, 0x0136d200, 0x0136d200, 0x0136d200,
      0x00fffc00, 0x00000000, 0x00000000, 0x00000000, 0x00000000, 0x00000000,
    ],
  },
  {
    id: "timer",
    name: "Timer",
    category: "utilities",
    file: "timer.g1a",
    fls0Name: "TIMER.G1A",
    size: 40916,
    description: "Stopwatch and countdown timer.",
    author: "joserodpt",
    license: "MIT",
    repoUrl: "https://github.com/joserodpt/casioCalcApps",
    icon: [
      0x0007c000, 0x00010100, 0x000fe200, 0x00183000, 0x00311800, 0x00610c00,
      0x00c10600, 0x00810200, 0x00810200, 0x00a18a00, 0x00806200, 0x00800200,
      0x00c00600, 0x00600c00, 0x00311800, 0x00183000, 0x000fe000, 0x00000000,
    ],
  },
  {
    id: "ascii",
    name: "ASCII",
    category: "utilities",
    file: "ascii.g1a",
    fls0Name: "ASCII.G1A",
    size: 40892,
    description: "Interactive ASCII character code reference table.",
    author: "joserodpt",
    license: "MIT",
    repoUrl: "https://github.com/joserodpt/casioCalcApps",
    icon: [
      0x7ffc0000, 0x7ffc0000, 0x7ffc0000, 0x7c7c3700, 0x793c4400, 0x739c7600,
      0x739c5100, 0x67cc7600, 0x600c0000, 0x67cc0000, 0x4fe45200, 0x4fe45600,
      0x7ffc7200, 0x7ffc1200, 0x7ffc1700, 0x7ffc0000, 0x7ffc0000, 0x00000000,
    ],
  },
  {
    id: "nettools",
    name: "NetTools",
    category: "utilities",
    file: "nettools.g1a",
    fls0Name: "NETTOOL.G1A",
    size: 38488,
    description: "IPv4 subnetting and CIDR network calculator.",
    author: "joserodpt",
    license: "MIT",
    repoUrl: "https://github.com/joserodpt/casioCalcApps",
    icon: [
      0x00000000, 0x3b000e00, 0x12800e00, 0x13000e00, 0x12000a00, 0x3a000900,
      0x00001100, 0x00001080, 0x00002080, 0x00002040, 0x0b284070, 0x08a840f0,
      0x1139df70, 0x2209e000, 0x2389c000, 0x00000000, 0x00000000, 0x00000000,
    ],
  },
];

export function addinAssetUrl(file: string): string {
  return `./addins/${file}`;
}

export function filterAddins(
  addins: readonly BundledAddIn[],
  filter: AddInFilter,
): BundledAddIn[] {
  if (filter === "all") return [...addins];
  return addins.filter((item) => item.category === filter);
}

function formatSize(bytes: number): string {
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(0)} KB`;
  return `${bytes} B`;
}

function renderAddInIcon(rows: readonly number[]): HTMLCanvasElement {
  const w = 30;
  const h = 18;
  const scale = 2;
  const canvas = document.createElement("canvas");
  canvas.width = w * scale;
  canvas.height = h * scale;
  canvas.className = "addin-icon";
  canvas.setAttribute("aria-hidden", "true");
  const ctx = canvas.getContext("2d");
  if (!ctx) return canvas;

  ctx.fillStyle = "#c2c9c6";
  ctx.fillRect(0, 0, canvas.width, canvas.height);
  ctx.fillStyle = "#12161a";

  for (let y = 0; y < Math.min(h, rows.length); y++) {
    const bits = (rows[y] ?? 0) >>> 0;
    for (let x = 0; x < w; x++) {
      if ((bits & (0x80000000 >>> x)) !== 0) {
        ctx.fillRect(x * scale, y * scale, scale, scale);
      }
    }
  }
  return canvas;
}

export interface AddinsModalCallbacks {
  runG1a: (bytes: Uint8Array, filename: string, displayName: string) => Promise<boolean>;
  installToFls0: (bytes: Uint8Array, filename: string) => Promise<void>;
  canInstallToFls0: () => boolean;
  openUploadG1a: () => void;
  showToast: (message: string, variant?: "ok" | "error") => void;
}

const FILTER_OPTIONS: ReadonlyArray<{ id: AddInFilter; label: string }> = [
  { id: "all", label: "All" },
  { id: "games", label: "Games" },
  { id: "utilities", label: "Utilities" },
];

export class AddinsModal {
  private dialog: HTMLDialogElement;
  private cb: AddinsModalCallbacks;
  private filter: AddInFilter = "all";
  private cache = new Map<string, Uint8Array>();
  private busy = false;

  private filterBtns = new Map<AddInFilter, HTMLButtonElement>();
  private countEl!: HTMLElement;
  private listEl!: HTMLElement;

  constructor(
    dialog: HTMLDialogElement,
    callbacks: AddinsModalCallbacks,
    signal: AbortSignal,
  ) {
    this.dialog = dialog;
    this.cb = callbacks;
    this.buildDom(signal);
  }

  open(): void {
    this.renderList();
    this.dialog.showModal();
  }

  async runBundledAddIn(id: string): Promise<boolean> {
    if (this.busy) return false;
    const item = BUNDLED_ADDINS.find((entry) => entry.id === id);
    if (!item) return false;
    this.busy = true;
    this.cb.showToast(`Loading ${item.name}…`, "ok");
    try {
      const bytes = await this.fetchAddInBytes(item);
      const ok = await this.cb.runG1a(bytes, item.fls0Name, item.name);
      if (ok && this.dialog.open) {
        this.dialog.close();
      }
      return ok;
    } catch (err) {
      this.cb.showToast(`Failed to load ${item.name}: ${String(err)}`, "error");
      return false;
    } finally {
      this.busy = false;
    }
  }

  private buildDom(signal: AbortSignal): void {
    this.dialog.innerHTML = "";

    const header = document.createElement("div");
    header.className = "modal-header";
    const title = document.createElement("h2");
    title.id = "addins-modal-title";
    title.textContent = "Built-in Add-ins";
    this.dialog.setAttribute("aria-labelledby", title.id);

    const closeBtn = document.createElement("button");
    closeBtn.id = "addins-close";
    closeBtn.type = "button";
    closeBtn.className = "icon-btn";
    closeBtn.setAttribute("aria-label", "Close");
    closeBtn.textContent = "×";
    closeBtn.addEventListener("click", () => this.dialog.close(), { signal });
    header.append(title, closeBtn);

    const body = document.createElement("div");
    body.className = "modal-body addins-body";

    const toolbar = document.createElement("div");
    toolbar.className = "addins-toolbar";

    const filters = document.createElement("div");
    filters.className = "addins-filters";
    filters.setAttribute("role", "tablist");
    filters.setAttribute("aria-label", "Filter add-ins by category");

    for (const opt of FILTER_OPTIONS) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = `addins-filter-btn${opt.id === this.filter ? " active" : ""}`;
      btn.setAttribute("role", "tab");
      btn.setAttribute("aria-selected", String(opt.id === this.filter));
      btn.dataset.filter = opt.id;
      btn.textContent = opt.label;
      btn.addEventListener(
        "click",
        () => {
          this.filter = opt.id;
          for (const [id, b] of this.filterBtns) {
            const active = id === this.filter;
            b.classList.toggle("active", active);
            b.setAttribute("aria-selected", String(active));
          }
          this.renderList();
        },
        { signal },
      );
      this.filterBtns.set(opt.id, btn);
      filters.appendChild(btn);
    }

    this.countEl = document.createElement("span");
    this.countEl.className = "addins-count";
    toolbar.append(filters, this.countEl);

    this.listEl = document.createElement("div");
    this.listEl.id = "addins-list";
    this.listEl.className = "addins-list";

    body.append(toolbar, this.listEl);

    const footer = document.createElement("div");
    footer.className = "modal-footer";

    const note = document.createElement("span");
    note.className = "addins-footer-note";
    note.innerHTML = `Runs via clean-room HLE (no ROM required) · <a href="./addins/LICENSES.md" target="_blank" rel="noopener noreferrer">Licenses</a>`;

    const actions = document.createElement("div");
    actions.className = "modal-footer-actions";

    const uploadBtn = document.createElement("button");
    uploadBtn.id = "addins-upload-btn";
    uploadBtn.type = "button";
    uploadBtn.className = "btn";
    uploadBtn.textContent = "Upload .g1a…";
    uploadBtn.addEventListener(
      "click",
      () => {
        this.dialog.close();
        this.cb.openUploadG1a();
      },
      { signal },
    );

    const doneBtn = document.createElement("button");
    doneBtn.id = "addins-done";
    doneBtn.type = "button";
    doneBtn.className = "btn";
    doneBtn.textContent = "Close";
    doneBtn.addEventListener("click", () => this.dialog.close(), { signal });

    actions.append(uploadBtn, doneBtn);
    footer.append(note, actions);

    this.dialog.append(header, body, footer);
  }

  private renderList(): void {
    const items = filterAddins(BUNDLED_ADDINS, this.filter);
    const canInstall = this.cb.canInstallToFls0();
    this.countEl.textContent = `${items.length} ${items.length === 1 ? "add-in" : "add-ins"}`;
    this.listEl.innerHTML = "";

    for (const item of items) {
      const card = document.createElement("div");
      card.className = "addin-card";
      card.dataset.addinId = item.id;

      const iconWrap = document.createElement("div");
      iconWrap.className = "addin-icon-wrap";
      iconWrap.appendChild(renderAddInIcon(item.icon));

      const info = document.createElement("div");
      info.className = "addin-info";

      const titleRow = document.createElement("div");
      titleRow.className = "addin-title-row";

      const nameEl = document.createElement("span");
      nameEl.className = "addin-name";
      nameEl.textContent = item.name;

      const pill = document.createElement("span");
      pill.className = `addin-pill ${item.category}`;
      pill.textContent = item.category === "games" ? "Game" : "Utility";

      const sizeEl = document.createElement("span");
      sizeEl.className = "addin-size";
      sizeEl.textContent = formatSize(item.size);

      titleRow.append(nameEl, pill, sizeEl);

      const desc = document.createElement("div");
      desc.className = "addin-desc";
      desc.textContent = item.description;

      const meta = document.createElement("div");
      meta.className = "addin-meta";
      const link = document.createElement("a");
      link.href = item.repoUrl;
      link.target = "_blank";
      link.rel = "noopener noreferrer";
      link.textContent = `${item.author} · ${item.license}`;
      meta.appendChild(link);

      info.append(titleRow, desc, meta);

      const actions = document.createElement("div");
      actions.className = "addin-actions";

      if (canInstall) {
        const installBtn = document.createElement("button");
        installBtn.type = "button";
        installBtn.className = "btn sm";
        installBtn.textContent = "Install";
        installBtn.title = `Install ${item.fls0Name} into Storage Memory (fls0)`;
        installBtn.addEventListener("click", () => void this.handleInstall(item, installBtn));
        actions.appendChild(installBtn);
      }

      const runBtn = document.createElement("button");
      runBtn.type = "button";
      runBtn.className = "btn primary sm";
      runBtn.textContent = "Run";
      runBtn.title = `Run ${item.name} directly via HLE (no ROM required)`;
      runBtn.addEventListener("click", () => void this.handleRun(item, runBtn));
      actions.appendChild(runBtn);

      card.append(iconWrap, info, actions);
      this.listEl.appendChild(card);
    }
  }

  private async fetchAddInBytes(item: BundledAddIn): Promise<Uint8Array> {
    const cached = this.cache.get(item.id);
    if (cached) return cached;

    const resp = await fetch(addinAssetUrl(item.file));
    if (!resp.ok) {
      throw new Error(`HTTP ${resp.status} loading ${item.file}`);
    }
    const bytes = new Uint8Array(await resp.arrayBuffer());
    this.cache.set(item.id, bytes);
    return bytes;
  }

  private async handleRun(item: BundledAddIn, btn: HTMLButtonElement): Promise<void> {
    if (this.busy) return;
    this.busy = true;
    const prevLabel = btn.textContent;
    btn.disabled = true;
    btn.textContent = "Loading…";
    try {
      const bytes = await this.fetchAddInBytes(item);
      const ok = await this.cb.runG1a(bytes, item.fls0Name, item.name);
      if (ok) {
        this.dialog.close();
      }
    } catch (err) {
      this.cb.showToast(`Failed to load ${item.name}: ${String(err)}`, "error");
    } finally {
      btn.disabled = false;
      btn.textContent = prevLabel;
      this.busy = false;
    }
  }

  private async handleInstall(item: BundledAddIn, btn: HTMLButtonElement): Promise<void> {
    if (this.busy) return;
    this.busy = true;
    const prevLabel = btn.textContent;
    btn.disabled = true;
    btn.textContent = "Installing…";
    try {
      const bytes = await this.fetchAddInBytes(item);
      await this.cb.installToFls0(bytes, item.fls0Name);
    } catch (err) {
      this.cb.showToast(`Failed to install ${item.name}: ${String(err)}`, "error");
    } finally {
      btn.disabled = false;
      btn.textContent = prevLabel;
      this.busy = false;
    }
  }
}
