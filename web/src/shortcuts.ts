/**
 * Dynamically generated keyboard shortcuts cheat sheet modal,
 * driven directly from KEYPAD_ROWS (single source of truth).
 */

import { KEYPAD_ROWS, type CalcKey } from "./keypad";

const SECTION_TITLES: Record<(typeof KEYPAD_ROWS)[number]["section"], string> = {
  fn: "Function Keys",
  top: "Control & Navigation",
  sci: "Scientific & Punctuation",
  num: "Numbers & Operators",
};

const PC_KEY_DISPLAY: Record<string, string> = {
  ArrowUp: "↑",
  ArrowDown: "↓",
  ArrowLeft: "←",
  ArrowRight: "→",
  Escape: "Esc",
  Backspace: "⌫ Backspace",
  Delete: "Del",
  Enter: "Enter",
};

const GLOBAL_SHORTCUTS: { keys: string[]; label: string }[] = [
  { keys: ["?"], label: "Toggle keyboard shortcuts" },
  { keys: ["Esc"], label: "Close open menu or dialog" },
  { keys: ["Alt", "←"], label: "Undo / Rewind" },
  { keys: ["⋯", "Macros"], label: "Record & replay keystroke macros" },
  { keys: ["⋯", "Virtual USB Host"], label: "Virtual VBUS, Protocol 7.00 & Mass Storage" },
  { keys: ["⋯", "Serial Link"], label: "SCIF0 tab-to-tab & WebSerial bridge" },
  { keys: ["⋯", "Screenshot"], label: "Save & copy 128×64 LCD PNG" },
  { keys: ["⋯", "Record GIF"], label: "Record animated 128×64 LCD GIF" },
  { keys: ["Drag & Drop"], label: "Load ROM, .g1a/.g1m, or .shstate" },
];

function formatPcKey(key: string): string {
  return PC_KEY_DISPLAY[key] ?? key;
}

function formatCalcKeyLabel(k: CalcKey): string {
  if (k.variant === "nav") {
    return `${k.label} (${k.id.toUpperCase()})`;
  }
  return k.label;
}

function renderShortcutRow(keys: string[], label: string, separator = "/"): HTMLElement {
  const row = document.createElement("div");
  row.className = "shortcut-row";

  const labelEl = document.createElement("span");
  labelEl.className = "shortcut-label";
  labelEl.textContent = label;

  const keysEl = document.createElement("span");
  keysEl.className = "shortcut-keys";
  keys.forEach((k, idx) => {
    if (idx > 0) {
      const sep = document.createElement("span");
      sep.className = "shortcut-sep";
      sep.textContent = separator;
      keysEl.appendChild(sep);
    }
    const kbd = document.createElement("kbd");
    kbd.className = "kbd";
    kbd.textContent = k;
    keysEl.appendChild(kbd);
  });

  row.append(labelEl, keysEl);
  return row;
}

export class ShortcutsModal {
  private dialog: HTMLDialogElement;
  private bodyEl: HTMLElement;
  private rendered = false;

  constructor(dialog: HTMLDialogElement, signal: AbortSignal) {
    this.dialog = dialog;
    this.bodyEl = dialog.querySelector<HTMLElement>("#shortcuts-body")!;

    dialog.querySelector<HTMLButtonElement>("#shortcuts-close")!.addEventListener(
      "click",
      () => this.dialog.close(),
      { signal },
    );
    dialog.querySelector<HTMLButtonElement>("#shortcuts-done")!.addEventListener(
      "click",
      () => this.dialog.close(),
      { signal },
    );
  }

  open(): void {
    if (!this.rendered) {
      this.render();
      this.rendered = true;
    }
    this.dialog.showModal();
  }

  toggle(): void {
    if (this.dialog.open) {
      this.dialog.close();
    } else {
      this.open();
    }
  }

  private render(): void {
    this.bodyEl.innerHTML = "";
    const grid = document.createElement("div");
    grid.className = "shortcuts-grid";

    // Emulator / global shortcuts section
    const globalSection = document.createElement("section");
    globalSection.className = "shortcuts-section";
    const globalHeading = document.createElement("h3");
    globalHeading.textContent = "Emulator";
    globalSection.appendChild(globalHeading);
    const globalList = document.createElement("div");
    globalList.className = "shortcuts-list";
    for (const item of GLOBAL_SHORTCUTS) {
      globalList.appendChild(renderShortcutRow(item.keys, item.label, "+"));
    }
    globalSection.appendChild(globalList);
    grid.appendChild(globalSection);

    // Keypad bindings dynamically derived from KEYPAD_ROWS
    for (const group of KEYPAD_ROWS) {
      const boundKeys = group.keys.filter((k) => k.pcKeys && k.pcKeys.length > 0);
      if (boundKeys.length === 0) continue;

      const section = document.createElement("section");
      section.className = "shortcuts-section";
      const heading = document.createElement("h3");
      heading.textContent = SECTION_TITLES[group.section];
      section.appendChild(heading);

      const list = document.createElement("div");
      list.className = "shortcuts-list";

      for (const k of boundKeys) {
        const displayKeys = k.pcKeys!.map(formatPcKey);
        list.appendChild(renderShortcutRow(displayKeys, formatCalcKeyLabel(k)));
      }

      section.appendChild(list);
      grid.appendChild(section);
    }

    this.bodyEl.appendChild(grid);
  }
}
