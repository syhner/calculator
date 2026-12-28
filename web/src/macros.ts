/**
 * Keystroke Macros & Replay modal UI backed by deterministic cycle-stamped
 * playback and recording in the emulator Web Worker.
 */

import {
  compileMacroEvents,
  DEFAULT_CPU_HZ,
  estimateDurationMs,
  eventsToMacroScript,
  LOOP_PAUSE_MS,
  MACRO_PRESETS,
  msToCycles,
  parseMacroScript,
  type MacroParseResult,
  type MacroPlaybackStatus,
  type RecordedKeyEvent,
  type ScheduledMacroEvent,
} from "./macro-engine";
import "./macros.css";

export {
  compileMacroEvents,
  DEFAULT_CPU_HZ,
  DEFAULT_HOLD_GAP_MS,
  DEFAULT_TAP_GAP_MS,
  DEFAULT_TAP_HOLD_MS,
  eventsToMacroScript,
  expandTypeText,
  formatMacroScript,
  MACRO_PRESETS,
  MacroRunner,
  msToCycles,
  parseMacroScript,
  resolveKeyToken,
  type MacroParseError,
  type MacroParseResult,
  type MacroPlaybackStatus,
  type MacroPreset,
  type MacroStep,
  type RecordedKeyEvent,
  type ScheduledMacroEvent,
} from "./macro-engine";

const STORAGE_KEY = "sh7305-macros-v1";

export interface SavedMacro {
  id: string;
  name: string;
  script: string;
  updatedAt: number;
}

export interface MacrosModalCallbacks {
  getCpuHz: () => number;
  startMacro: (
    events: ScheduledMacroEvent[],
    totalSteps: number,
    loop: boolean,
    loopPauseCycles: number,
  ) => Promise<void>;
  stopMacro: () => Promise<void>;
  startMacroRecording: () => Promise<void>;
  stopMacroRecording: () => Promise<{ events: RecordedKeyEvent[]; cpuHz: number }>;
  onMacroStatus: (listener: (status: MacroPlaybackStatus) => void) => () => void;
  showToast: (message: string, variant?: "ok" | "error") => void;
  onStateChange?: (state: { recording: boolean; playing: boolean }) => void;
}

function formatDurationLabel(ms: number): string {
  if (ms >= 1000) return `${(ms / 1000).toFixed(1)}s`;
  return `${ms}ms`;
}

function makeMacroId(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  return `macro-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
}

function loadSavedMacros(): SavedMacro[] {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw) as unknown;
    if (!Array.isArray(parsed)) return [];
    const out: SavedMacro[] = [];
    for (const item of parsed) {
      if (
        item &&
        typeof item === "object" &&
        typeof (item as SavedMacro).id === "string" &&
        typeof (item as SavedMacro).name === "string" &&
        typeof (item as SavedMacro).script === "string"
      ) {
        out.push({
          id: (item as SavedMacro).id,
          name: (item as SavedMacro).name,
          script: (item as SavedMacro).script,
          updatedAt:
            typeof (item as SavedMacro).updatedAt === "number"
              ? (item as SavedMacro).updatedAt
              : Date.now(),
        });
      }
    }
    return out;
  } catch {
    return [];
  }
}

function persistSavedMacros(macros: SavedMacro[]): boolean {
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(macros));
    return true;
  } catch {
    return false;
  }
}

function sanitizeFilename(name: string): string {
  const slug = name
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9_-]+/g, "-")
    .replace(/^-+|-+$/g, "");
  return `${slug || "calculator-macro"}.txt`;
}

// ── Macros Modal UI & Cycle-Stamped Playback Controller ───────────────────

export class MacrosModal {
  private readonly dialog: HTMLDialogElement;
  private readonly callbacks: MacrosModalCallbacks;

  private recording = false;
  private playing = false;
  private speed = 1;
  private loop = false;
  private savedMacros: SavedMacro[] = [];
  private lastParsed: MacroParseResult = { steps: [], errors: [] };

  // DOM elements
  private stateBadgeEl!: HTMLElement;
  private recordBtn!: HTMLButtonElement;
  private runBtn!: HTMLButtonElement;
  private speedSelectEl!: HTMLSelectElement;
  private loopCheckEl!: HTMLInputElement;
  private progressEl!: HTMLElement;
  private editorEl!: HTMLTextAreaElement;
  private validationEl!: HTMLElement;
  private presetsWrapEl!: HTMLElement;
  private nameInputEl!: HTMLInputElement;
  private saveBtn!: HTMLButtonElement;
  private importBtn!: HTMLButtonElement;
  private exportBtn!: HTMLButtonElement;
  private fileInputEl!: HTMLInputElement;
  private savedListEl!: HTMLElement;

  constructor(dialog: HTMLDialogElement, callbacks: MacrosModalCallbacks, signal: AbortSignal) {
    this.dialog = dialog;
    this.callbacks = callbacks;
    this.savedMacros = loadSavedMacros();

    this.dialog.classList.add("modal", "macros-dialog");
    this.buildDom();
    this.bindEvents(signal);
    this.renderPresets();
    this.renderSavedList();
    this.validateEditor();
    this.syncControlsUi();

    const unsub = this.callbacks.onMacroStatus((status) => {
      this.handleMacroStatus(status);
    });
    signal.addEventListener("abort", unsub, { once: true });
  }

  open(): void {
    this.savedMacros = loadSavedMacros();
    this.renderSavedList();
    this.validateEditor();
    this.syncControlsUi();
    if (!this.dialog.open) {
      this.dialog.showModal();
    }
  }

  close(): void {
    if (this.dialog.open) {
      this.dialog.close();
    }
  }

  isRecording(): boolean {
    return this.recording;
  }

  isPlaying(): boolean {
    return this.playing;
  }

  toggleRecording(): void {
    if (this.recording) {
      void this.stopRecording();
    } else {
      void this.startRecording();
    }
  }

  stopPlayback(): void {
    if (!this.playing) return;
    this.playing = false;
    void this.callbacks.stopMacro();
    this.progressEl.textContent = "Stopped";
    this.syncControlsUi();
    this.notifyStateChange();
  }

  private handleMacroStatus(status: MacroPlaybackStatus): void {
    if (!this.playing && !status.playing) return;
    if (status.playing) {
      this.playing = true;
      const loopPrefix = status.iteration > 1 ? `Loop ${status.iteration} · ` : "";
      this.progressEl.textContent = `${loopPrefix}Step ${status.stepIndex + 1} / ${status.totalSteps}`;
      this.syncControlsUi();
      return;
    }

    this.playing = false;
    this.progressEl.textContent = status.done
      ? `Done (${status.totalSteps} / ${status.totalSteps})`
      : "Stopped";
    this.syncControlsUi();
    this.notifyStateChange();
  }

  private async startRecording(): Promise<void> {
    this.stopPlayback();
    this.recording = true;
    await this.callbacks.startMacroRecording();
    this.syncControlsUi();
    this.notifyStateChange();
    this.close();
    this.callbacks.showToast(
      "Recording macro — press calculator keys, then stop recording to review",
      "ok",
    );
  }

  private async stopRecording(): Promise<void> {
    if (!this.recording) return;
    this.recording = false;
    const { events, cpuHz } = await this.callbacks.stopMacroRecording();
    const script = eventsToMacroScript(events, cpuHz || DEFAULT_CPU_HZ);

    if (script.length > 0) {
      this.editorEl.value = script;
      this.validateEditor();
      const count = this.lastParsed.steps.length;
      this.callbacks.showToast(`Captured ${count} macro step${count === 1 ? "" : "s"}`, "ok");
    } else {
      this.callbacks.showToast("Recording stopped — no calculator keys captured", "ok");
    }

    this.syncControlsUi();
    this.notifyStateChange();
    this.open();
  }

  private startPlayback(): void {
    if (this.recording) {
      this.recording = false;
      void this.callbacks.stopMacroRecording();
    }

    const parsed = parseMacroScript(this.editorEl.value);
    this.lastParsed = parsed;
    this.renderValidation(parsed);

    if (parsed.errors.length > 0) {
      const first = parsed.errors[0]!;
      this.callbacks.showToast(`Line ${first.line}: ${first.message}`, "error");
      return;
    }
    if (parsed.steps.length === 0) {
      this.callbacks.showToast("Macro script has no steps to run", "error");
      return;
    }

    const cpuHz = this.callbacks.getCpuHz() || DEFAULT_CPU_HZ;
    const events = compileMacroEvents(parsed.steps, cpuHz, this.speed);
    const loopPauseCycles = Math.max(
      1,
      Math.round(msToCycles(LOOP_PAUSE_MS, cpuHz) / Math.max(0.1, this.speed)),
    );

    this.playing = true;
    this.progressEl.textContent = `Step 1 / ${parsed.steps.length}`;
    this.syncControlsUi();
    this.notifyStateChange();

    void this.callbacks
      .startMacro(events, parsed.steps.length, this.loop, loopPauseCycles)
      .catch((err) => {
        this.playing = false;
        this.progressEl.textContent = "Error";
        this.syncControlsUi();
        this.notifyStateChange();
        this.callbacks.showToast(`Macro playback failed: ${String(err)}`, "error");
      });
  }

  private notifyStateChange(): void {
    this.callbacks.onStateChange?.({
      recording: this.recording,
      playing: this.playing,
    });
  }

  private buildDom(): void {
    this.dialog.innerHTML = `
      <div class="modal-header">
        <div class="macros-header-title">
          <h2>Keystroke Macros</h2>
          <span class="macros-state-badge hidden" data-macro="state-badge"></span>
        </div>
        <button class="icon-btn" type="button" data-macro="close" aria-label="Close">&times;</button>
      </div>

      <div class="modal-body macros-body">
        <div class="macros-toolbar">
          <div class="macros-toolbar-group">
            <button class="macros-btn macros-btn-rec" type="button" data-macro="record">
              <span class="macros-rec-dot" aria-hidden="true"></span>
              <span data-macro="record-label">Record</span>
            </button>
            <button class="macros-btn macros-btn-primary" type="button" data-macro="run">
              Run
            </button>
          </div>

          <div class="macros-toolbar-group">
            <label class="macros-field">
              Speed
              <select class="macros-select" data-macro="speed" aria-label="Playback speed">
                <option value="0.5">0.5×</option>
                <option value="1" selected>1×</option>
                <option value="2">2×</option>
              </select>
            </label>
            <label class="macros-check">
              <input type="checkbox" data-macro="loop" />
              Loop
            </label>
          </div>

          <span class="macros-progress" data-macro="progress" aria-live="polite">Idle</span>
        </div>

        <div class="macros-presets-row">
          <span class="macros-section-label">Presets</span>
          <div class="macros-presets" data-macro="presets"></div>
        </div>

        <div class="macros-editor-wrap">
          <div class="macros-editor-head">
            <span class="macros-section-label">Macro Script</span>
            <span class="macros-syntax-hint">
              tap &lt;KEY&gt; [ms|cyc] · hold &lt;KEY&gt; &lt;ms|cyc&gt; · down/up &lt;KEY&gt; · wait &lt;ms|s|cyc&gt; · type "text"
            </span>
          </div>
          <textarea
            class="macros-editor"
            data-macro="editor"
            rows="8"
            spellcheck="false"
            placeholder="# Example macro&#10;tap MENU&#10;wait 300ms&#10;tap 1&#10;type &quot;12*34&quot;&#10;tap EXE"
            aria-label="Macro script editor"
          ></textarea>
          <div class="macros-validation" data-macro="validation"></div>
        </div>

        <div class="macros-library">
          <form class="macros-save-row" data-macro="save-form">
            <input
              class="macros-input"
              type="text"
              maxlength="48"
              placeholder="Macro name…"
              data-macro="name-input"
              aria-label="Macro name"
            />
            <button class="macros-btn" type="submit" data-macro="save">Save</button>
            <button class="macros-btn" type="button" data-macro="import">Import .txt</button>
            <button class="macros-btn" type="button" data-macro="export">Export .txt</button>
            <input
              type="file"
              class="hidden"
              data-macro="file-input"
            />
          </form>

          <div class="macros-saved-list" data-macro="saved-list"></div>
        </div>
      </div>

      <div class="modal-footer">
        <span class="macros-footer-hint">
          Macros run locked to emulated CPU cycles so they stay identical at 1×, 2×, 4×, and Max speed.
        </span>
        <div class="modal-footer-actions">
          <button class="macros-btn" type="button" data-macro="done">Done</button>
        </div>
      </div>
    `;

    this.stateBadgeEl = this.dialog.querySelector('[data-macro="state-badge"]')!;
    this.recordBtn = this.dialog.querySelector('[data-macro="record"]')!;
    this.runBtn = this.dialog.querySelector('[data-macro="run"]')!;
    this.speedSelectEl = this.dialog.querySelector('[data-macro="speed"]')!;
    this.loopCheckEl = this.dialog.querySelector('[data-macro="loop"]')!;
    this.progressEl = this.dialog.querySelector('[data-macro="progress"]')!;
    this.editorEl = this.dialog.querySelector('[data-macro="editor"]')!;
    this.validationEl = this.dialog.querySelector('[data-macro="validation"]')!;
    this.presetsWrapEl = this.dialog.querySelector('[data-macro="presets"]')!;
    this.nameInputEl = this.dialog.querySelector('[data-macro="name-input"]')!;
    this.saveBtn = this.dialog.querySelector('[data-macro="save"]')!;
    this.importBtn = this.dialog.querySelector('[data-macro="import"]')!;
    this.exportBtn = this.dialog.querySelector('[data-macro="export"]')!;
    this.fileInputEl = this.dialog.querySelector('[data-macro="file-input"]')!;
    this.savedListEl = this.dialog.querySelector('[data-macro="saved-list"]')!;
  }

  private bindEvents(signal: AbortSignal): void {
    const close = () => this.close();
    this.dialog.querySelector('[data-macro="close"]')!.addEventListener("click", close, {
      signal,
    });
    this.dialog.querySelector('[data-macro="done"]')!.addEventListener("click", close, { signal });

    // Close on backdrop click
    this.dialog.addEventListener(
      "click",
      (e) => {
        if (e.target === this.dialog) this.close();
      },
      { signal },
    );

    this.recordBtn.addEventListener(
      "click",
      () => {
        this.toggleRecording();
      },
      { signal },
    );

    this.runBtn.addEventListener(
      "click",
      () => {
        if (this.playing) {
          this.stopPlayback();
        } else {
          this.startPlayback();
        }
      },
      { signal },
    );

    this.speedSelectEl.addEventListener(
      "change",
      () => {
        const parsed = Number.parseFloat(this.speedSelectEl.value);
        this.speed = parsed === 0.5 || parsed === 2 ? parsed : 1;
        this.renderValidation(this.lastParsed);
      },
      { signal },
    );

    this.loopCheckEl.addEventListener(
      "change",
      () => {
        this.loop = this.loopCheckEl.checked;
      },
      { signal },
    );

    this.editorEl.addEventListener(
      "input",
      () => {
        this.validateEditor();
        this.syncControlsUi();
      },
      { signal },
    );

    this.dialog.querySelector('[data-macro="save-form"]')!.addEventListener(
      "submit",
      (e) => {
        e.preventDefault();
        this.handleSaveMacro();
      },
      { signal },
    );

    this.importBtn.addEventListener(
      "click",
      () => {
        this.fileInputEl.click();
      },
      { signal },
    );

    this.fileInputEl.addEventListener(
      "change",
      () => {
        const file = this.fileInputEl.files?.[0];
        this.fileInputEl.value = "";
        if (!file) return;
        void file.text().then(
          (text) => {
            this.editorEl.value = text;
            const stem = file.name.replace(/\.[^.]+$/, "");
            if (stem && !this.nameInputEl.value.trim()) {
              this.nameInputEl.value = stem;
            }
            this.validateEditor();
            this.syncControlsUi();
            this.callbacks.showToast(`Imported ${file.name}`, "ok");
          },
          (err) => {
            this.callbacks.showToast(`Failed to import file: ${String(err)}`, "error");
          },
        );
      },
      { signal },
    );

    this.exportBtn.addEventListener(
      "click",
      () => {
        this.handleExportMacro();
      },
      { signal },
    );

    signal.addEventListener(
      "abort",
      () => {
        this.stopPlayback();
        if (this.recording) {
          this.recording = false;
          void this.callbacks.stopMacroRecording();
        }
      },
      { once: true },
    );
  }

  private renderPresets(): void {
    const frag = document.createDocumentFragment();
    for (const preset of MACRO_PRESETS) {
      const chip = document.createElement("button");
      chip.type = "button";
      chip.className = "macros-chip";
      chip.textContent = preset.name;
      chip.addEventListener("click", () => {
        if (this.playing) this.stopPlayback();
        this.editorEl.value = preset.script;
        this.nameInputEl.value = preset.name;
        this.validateEditor();
        this.syncControlsUi();
        this.progressEl.textContent = "Ready";
      });
      frag.appendChild(chip);
    }
    this.presetsWrapEl.replaceChildren(frag);
  }

  private validateEditor(): void {
    const parsed = parseMacroScript(this.editorEl.value);
    this.lastParsed = parsed;
    this.renderValidation(parsed);
  }

  private renderValidation(parsed: MacroParseResult): void {
    this.validationEl.className = "macros-validation";
    if (parsed.errors.length > 0) {
      const first = parsed.errors[0]!;
      const extra = parsed.errors.length > 1 ? ` (+${parsed.errors.length - 1} more)` : "";
      this.validationEl.classList.add("error");
      this.validationEl.textContent = `Line ${first.line}: ${first.message}${extra}`;
      return;
    }

    if (parsed.steps.length === 0) {
      this.validationEl.textContent =
        "0 steps · Pick a preset, record keys, or type commands above.";
      return;
    }

    const est = estimateDurationMs(parsed.steps, this.speed, this.callbacks.getCpuHz() || DEFAULT_CPU_HZ);
    this.validationEl.classList.add("ok");
    this.validationEl.textContent = `${parsed.steps.length} step${parsed.steps.length === 1 ? "" : "s"} valid · ~${formatDurationLabel(est)} at ${this.speed}×`;
  }

  private syncControlsUi(): void {
    const recLabel = this.recordBtn.querySelector('[data-macro="record-label"]');
    if (recLabel) {
      recLabel.textContent = this.recording ? "Stop Recording" : "Record";
    }
    this.recordBtn.classList.toggle("active", this.recording);

    this.runBtn.textContent = this.playing ? "Stop" : "Run";
    this.runBtn.className = this.playing
      ? "macros-btn macros-btn-danger"
      : "macros-btn macros-btn-primary";
    this.runBtn.disabled =
      !this.playing && (this.lastParsed.errors.length > 0 || this.lastParsed.steps.length === 0);

    this.saveBtn.disabled = this.editorEl.value.trim().length === 0;
    this.exportBtn.disabled = this.editorEl.value.trim().length === 0;

    if (this.recording) {
      this.stateBadgeEl.textContent = "REC";
      this.stateBadgeEl.className = "macros-state-badge rec";
    } else if (this.playing) {
      this.stateBadgeEl.textContent = "PLAYING";
      this.stateBadgeEl.className = "macros-state-badge playing";
    } else {
      this.stateBadgeEl.className = "macros-state-badge hidden";
    }
  }

  private handleSaveMacro(): void {
    const script = this.editorEl.value.trim();
    if (!script) {
      this.callbacks.showToast("Enter a macro script before saving", "error");
      return;
    }
    const name = this.nameInputEl.value.trim() || `Macro ${this.savedMacros.length + 1}`;
    this.nameInputEl.value = name;

    const existingIdx = this.savedMacros.findIndex(
      (m) => m.name.toLowerCase() === name.toLowerCase(),
    );
    if (existingIdx !== -1) {
      this.savedMacros[existingIdx] = {
        ...this.savedMacros[existingIdx]!,
        name,
        script,
        updatedAt: Date.now(),
      };
    } else {
      this.savedMacros.unshift({
        id: makeMacroId(),
        name,
        script,
        updatedAt: Date.now(),
      });
    }

    if (!persistSavedMacros(this.savedMacros)) {
      this.callbacks.showToast("Could not persist macro to localStorage", "error");
      return;
    }

    this.renderSavedList();
    this.callbacks.showToast(`Saved macro "${name}"`, "ok");
  }

  private handleExportMacro(): void {
    const script = this.editorEl.value;
    if (!script.trim()) return;
    const filename = sanitizeFilename(this.nameInputEl.value);
    const blob = new Blob([script.endsWith("\n") ? script : `${script}\n`], {
      type: "text/plain;charset=utf-8",
    });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = filename;
    document.body.appendChild(a);
    a.click();
    a.remove();
    window.setTimeout(() => URL.revokeObjectURL(url), 1000);
    this.callbacks.showToast(`Exported ${filename}`, "ok");
  }

  private renderSavedList(): void {
    if (this.savedMacros.length === 0) {
      this.savedListEl.innerHTML = `<div class="macros-saved-empty">No saved macros yet.</div>`;
      return;
    }

    const frag = document.createDocumentFragment();
    for (const macro of this.savedMacros) {
      const row = document.createElement("div");
      row.className = "macros-saved-row";

      const info = document.createElement("div");
      info.className = "macros-saved-info";

      const nameEl = document.createElement("span");
      nameEl.className = "macros-saved-name";
      nameEl.textContent = macro.name;

      const parsed = parseMacroScript(macro.script);
      const metaEl = document.createElement("span");
      metaEl.className = "macros-saved-meta";
      metaEl.textContent =
        parsed.errors.length > 0
          ? `${parsed.errors.length} syntax error${parsed.errors.length === 1 ? "" : "s"}`
          : `${parsed.steps.length} step${parsed.steps.length === 1 ? "" : "s"}`;

      info.append(nameEl, metaEl);

      const actions = document.createElement("div");
      actions.className = "macros-saved-actions";

      const loadBtn = document.createElement("button");
      loadBtn.type = "button";
      loadBtn.className = "macros-btn macros-btn-sm";
      loadBtn.textContent = "Load";
      loadBtn.addEventListener("click", () => {
        if (this.playing) this.stopPlayback();
        this.editorEl.value = macro.script;
        this.nameInputEl.value = macro.name;
        this.validateEditor();
        this.syncControlsUi();
        this.progressEl.textContent = "Ready";
      });

      const delBtn = document.createElement("button");
      delBtn.type = "button";
      delBtn.className = "macros-btn macros-btn-sm macros-btn-danger";
      delBtn.textContent = "Delete";
      delBtn.addEventListener("click", () => {
        this.savedMacros = this.savedMacros.filter((m) => m.id !== macro.id);
        persistSavedMacros(this.savedMacros);
        this.renderSavedList();
        this.callbacks.showToast(`Deleted "${macro.name}"`, "ok");
      });

      actions.append(loadBtn, delBtn);
      row.append(info, actions);
      frag.appendChild(row);
    }

    this.savedListEl.replaceChildren(frag);
  }
}
