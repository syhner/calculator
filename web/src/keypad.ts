/**
 * Single source of truth for the 52-key monochrome graphing calculator keypad:
 * labels, hardware SH7305 KEYSC (row, col) coordinates, grid placement, and PC key bindings.
 *
 * Matrix coordinate formula matching `crates/sh7305/src/keysc.rs`:
 *   word = row >> 1
 *   bit  = col + ((row & 1) << 3)
 */

export type KeyVariant =
  | "fn"
  | "shift"
  | "alpha"
  | "ctrl"
  | "menu"
  | "nav"
  | "sci"
  | "num"
  | "op"
  | "ac"
  | "exe";

export interface CalcKey {
  id: string;
  label: string;
  shiftLabel?: string;
  alphaLabel?: string;
  row: number;
  col: number;
  variant: KeyVariant;
  /** CSS grid placement: [colStart, rowStart] (1-based) */
  gridCol: number;
  gridRow: number;
  pcKeys?: string[];
}

export const KEYPAD_ROWS: { section: "fn" | "top" | "sci" | "num"; keys: CalcKey[] }[] = [
  {
    section: "fn",
    keys: [
      { id: "f1", label: "F1", shiftLabel: "Trace", row: 9, col: 6, variant: "fn", gridCol: 1, gridRow: 1, pcKeys: ["F1"] },
      { id: "f2", label: "F2", shiftLabel: "Zoom", row: 9, col: 5, variant: "fn", gridCol: 2, gridRow: 1, pcKeys: ["F2"] },
      { id: "f3", label: "F3", shiftLabel: "V-Window", row: 9, col: 4, variant: "fn", gridCol: 3, gridRow: 1, pcKeys: ["F3"] },
      { id: "f4", label: "F4", shiftLabel: "Sketch", row: 9, col: 3, variant: "fn", gridCol: 4, gridRow: 1, pcKeys: ["F4"] },
      { id: "f5", label: "F5", shiftLabel: "G-Solv", row: 9, col: 2, variant: "fn", gridCol: 5, gridRow: 1, pcKeys: ["F5"] },
      { id: "f6", label: "F6", shiftLabel: "G↔T", row: 9, col: 1, variant: "fn", gridCol: 6, gridRow: 1, pcKeys: ["F6"] },
    ],
  },
  {
    section: "top",
    keys: [
      { id: "shift", label: "SHIFT", row: 8, col: 6, variant: "shift", gridCol: 1, gridRow: 1, pcKeys: ["s"] },
      { id: "optn", label: "OPTN", shiftLabel: "☀ LIGHT", row: 8, col: 5, variant: "ctrl", gridCol: 2, gridRow: 1, pcKeys: ["o"] },
      { id: "vars", label: "VARS", shiftLabel: "PRGM", row: 8, col: 4, variant: "ctrl", gridCol: 3, gridRow: 1, pcKeys: ["v"] },
      { id: "menu", label: "MENU", shiftLabel: "SET UP", row: 8, col: 3, variant: "menu", gridCol: 4, gridRow: 1, pcKeys: ["m"] },
      { id: "up", label: "▲", row: 8, col: 1, variant: "nav", gridCol: 5, gridRow: 1, pcKeys: ["ArrowUp"] },
      { id: "left", label: "◀", row: 8, col: 2, variant: "nav", gridCol: 6, gridRow: 1, pcKeys: ["ArrowLeft"] },

      { id: "alpha", label: "ALPHA", shiftLabel: "A-LOCK", row: 7, col: 6, variant: "alpha", gridCol: 1, gridRow: 2, pcKeys: ["a"] },
      { id: "sq", label: "x²", shiftLabel: "√", alphaLabel: "r", row: 7, col: 5, variant: "ctrl", gridCol: 2, gridRow: 2 },
      { id: "pow", label: "^", shiftLabel: "ˣ√", alphaLabel: "θ", row: 7, col: 4, variant: "ctrl", gridCol: 3, gridRow: 2, pcKeys: ["^"] },
      { id: "exit", label: "EXIT", shiftLabel: "QUIT", row: 7, col: 3, variant: "ctrl", gridCol: 4, gridRow: 2, pcKeys: ["Escape"] },
      { id: "down", label: "▼", row: 7, col: 2, variant: "nav", gridCol: 5, gridRow: 2, pcKeys: ["ArrowDown"] },
      { id: "right", label: "▶", row: 7, col: 1, variant: "nav", gridCol: 6, gridRow: 2, pcKeys: ["ArrowRight"] },
    ],
  },
  {
    section: "sci",
    keys: [
      { id: "xtt", label: "X,θ,T", shiftLabel: "∠", alphaLabel: "A", row: 6, col: 6, variant: "sci", gridCol: 1, gridRow: 1, pcKeys: ["x"] },
      { id: "log", label: "log", shiftLabel: "10ˣ", alphaLabel: "B", row: 6, col: 5, variant: "sci", gridCol: 2, gridRow: 1 },
      { id: "ln", label: "ln", shiftLabel: "eˣ", alphaLabel: "C", row: 6, col: 4, variant: "sci", gridCol: 3, gridRow: 1 },
      { id: "sin", label: "sin", shiftLabel: "sin⁻¹", alphaLabel: "D", row: 6, col: 3, variant: "sci", gridCol: 4, gridRow: 1 },
      { id: "cos", label: "cos", shiftLabel: "cos⁻¹", alphaLabel: "E", row: 6, col: 2, variant: "sci", gridCol: 5, gridRow: 1 },
      { id: "tan", label: "tan", shiftLabel: "tan⁻¹", alphaLabel: "F", row: 6, col: 1, variant: "sci", gridCol: 6, gridRow: 1 },

      { id: "frac", label: "a b/c", shiftLabel: "d/c", alphaLabel: "G", row: 5, col: 6, variant: "sci", gridCol: 1, gridRow: 2 },
      { id: "fd", label: "F↔D", shiftLabel: "a b/c↔d/c", alphaLabel: "H", row: 5, col: 5, variant: "sci", gridCol: 2, gridRow: 2 },
      { id: "lparen", label: "(", shiftLabel: "∛", alphaLabel: "I", row: 5, col: 4, variant: "sci", gridCol: 3, gridRow: 2, pcKeys: ["("] },
      { id: "rparen", label: ")", shiftLabel: "x⁻¹", alphaLabel: "J", row: 5, col: 3, variant: "sci", gridCol: 4, gridRow: 2, pcKeys: [")"] },
      { id: "comma", label: ",", alphaLabel: "K", row: 5, col: 2, variant: "sci", gridCol: 5, gridRow: 2, pcKeys: [","] },
      { id: "arrow", label: "→", alphaLabel: "L", row: 5, col: 1, variant: "sci", gridCol: 6, gridRow: 2 },
    ],
  },
  {
    section: "num",
    keys: [
      { id: "k7", label: "7", shiftLabel: "CAPTURE", alphaLabel: "M", row: 4, col: 6, variant: "num", gridCol: 1, gridRow: 1, pcKeys: ["7"] },
      { id: "k8", label: "8", shiftLabel: "CLIP", alphaLabel: "N", row: 4, col: 5, variant: "num", gridCol: 2, gridRow: 1, pcKeys: ["8"] },
      { id: "k9", label: "9", shiftLabel: "PASTE", alphaLabel: "O", row: 4, col: 4, variant: "num", gridCol: 3, gridRow: 1, pcKeys: ["9"] },
      { id: "del", label: "DEL", shiftLabel: "INS", alphaLabel: "UNDO", row: 4, col: 3, variant: "ac", gridCol: 4, gridRow: 1, pcKeys: ["Backspace"] },
      { id: "ac", label: "AC/ON", shiftLabel: "OFF", row: 0, col: 0, variant: "ac", gridCol: 5, gridRow: 1, pcKeys: ["Delete"] },

      { id: "k4", label: "4", shiftLabel: "CATALOG", alphaLabel: "P", row: 3, col: 6, variant: "num", gridCol: 1, gridRow: 2, pcKeys: ["4"] },
      { id: "k5", label: "5", alphaLabel: "Q", row: 3, col: 5, variant: "num", gridCol: 2, gridRow: 2, pcKeys: ["5"] },
      { id: "k6", label: "6", alphaLabel: "R", row: 3, col: 4, variant: "num", gridCol: 3, gridRow: 2, pcKeys: ["6"] },
      { id: "mul", label: "×", shiftLabel: "{", alphaLabel: "S", row: 3, col: 3, variant: "op", gridCol: 4, gridRow: 2, pcKeys: ["*"] },
      { id: "div", label: "÷", shiftLabel: "}", alphaLabel: "T", row: 3, col: 2, variant: "op", gridCol: 5, gridRow: 2, pcKeys: ["/"] },

      { id: "k1", label: "1", shiftLabel: "List", alphaLabel: "U", row: 2, col: 6, variant: "num", gridCol: 1, gridRow: 3, pcKeys: ["1"] },
      { id: "k2", label: "2", shiftLabel: "Mat", alphaLabel: "V", row: 2, col: 5, variant: "num", gridCol: 2, gridRow: 3, pcKeys: ["2"] },
      { id: "k3", label: "3", alphaLabel: "W", row: 2, col: 4, variant: "num", gridCol: 3, gridRow: 3, pcKeys: ["3"] },
      { id: "add", label: "+", shiftLabel: "[", alphaLabel: "X", row: 2, col: 3, variant: "op", gridCol: 4, gridRow: 3, pcKeys: ["+"] },
      { id: "sub", label: "−", shiftLabel: "]", alphaLabel: "Y", row: 2, col: 2, variant: "op", gridCol: 5, gridRow: 3, pcKeys: ["-"] },

      { id: "k0", label: "0", shiftLabel: "i", alphaLabel: "Z", row: 1, col: 6, variant: "num", gridCol: 1, gridRow: 4, pcKeys: ["0"] },
      { id: "dot", label: ".", shiftLabel: "=", alphaLabel: "SPACE", row: 1, col: 5, variant: "num", gridCol: 2, gridRow: 4, pcKeys: ["."] },
      { id: "exp", label: "EXP", shiftLabel: "π", alphaLabel: "\"", row: 1, col: 4, variant: "num", gridCol: 3, gridRow: 4, pcKeys: ["e"] },
      { id: "neg", label: "(−)", shiftLabel: "Ans", row: 1, col: 3, variant: "num", gridCol: 4, gridRow: 4, pcKeys: ["_"] },
      { id: "exe", label: "EXE", shiftLabel: "↵", row: 1, col: 2, variant: "exe", gridCol: 5, gridRow: 4, pcKeys: ["Enter"] },
    ],
  },
];

export const ALL_KEYS: CalcKey[] = KEYPAD_ROWS.flatMap((g) => g.keys);

export function buildPcKeyMap(): Map<string, CalcKey> {
  const map = new Map<string, CalcKey>();
  for (const k of ALL_KEYS) {
    if (!k.pcKeys) continue;
    for (const pc of k.pcKeys) {
      map.set(pc, k);
    }
  }
  return map;
}

function escapeHtml(s: string): string {
  return s
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

const NAV_ARROW_ROTATION: Record<string, number> = {
  up: 0,
  right: 90,
  down: 180,
  left: 270,
};

function renderNavArrowSvg(id: string): string {
  const deg = NAV_ARROW_ROTATION[id] ?? 0;
  const transform = deg ? ` transform="rotate(${deg} 6 6)"` : "";
  return `<svg class="dpad-arrow" viewBox="0 0 12 12" aria-hidden="true"><polygon points="6,2.5 10.5,9.5 1.5,9.5"${transform} fill="currentColor" /></svg>`;
}

function renderKeyButtonHtml(k: CalcKey, extraClass?: string): string {
  const cls = extraClass ? `key key-${k.variant} ${extraClass}` : `key key-${k.variant}`;
  const title = k.pcKeys ? `Shortcut: ${k.pcKeys.join(", ")}` : k.label;
  if (k.variant === "nav") {
    return `<button type="button" class="${cls}" data-key-id="${escapeHtml(k.id)}" aria-label="${escapeHtml(k.id)}" title="${escapeHtml(title)}">${renderNavArrowSvg(k.id)}</button>`;
  }
  return `<button type="button" class="${cls}" data-key-id="${escapeHtml(k.id)}" title="${escapeHtml(title)}">${escapeHtml(k.label)}</button>`;
}

/**
 * Renders the upper and lower keypad HTML from KEYPAD_ROWS so Vite can inline it
 * into index.html before first paint (avoiding layout flash while WASM/IndexedDB load).
 */
export function renderKeypadHtml(): { upper: string; lower: string } {
  const upperParts: string[] = [];
  const lowerParts: string[] = [];

  for (const group of KEYPAD_ROWS) {
    // In the top control block, render the 4 arrow keys as an authentic REPLAY D-pad
    const navKeys = group.section === "top" ? group.keys.filter((k) => k.variant === "nav") : [];
    const regularKeys =
      group.section === "top" ? group.keys.filter((k) => k.variant !== "nav") : group.keys;

    const cells: string[] = [];
    for (const k of regularKeys) {
      let legendHtml = "";
      if (k.shiftLabel || k.alphaLabel) {
        const centered = Boolean(k.shiftLabel && !k.alphaLabel);
        const cls = centered ? "key-legend centered" : "key-legend";
        const shiftSpan = `<span class="legend-shift">${escapeHtml(k.shiftLabel ?? "")}</span>`;
        const alphaSpan = `<span class="legend-alpha">${escapeHtml(k.alphaLabel ?? "")}</span>`;
        legendHtml = `<div class="${cls}">${centered ? shiftSpan : shiftSpan + alphaSpan}</div>`;
      }
      cells.push(
        `<div class="key-cell" style="grid-column:${k.gridCol};grid-row:${k.gridRow}">${legendHtml}${renderKeyButtonHtml(k)}</div>`,
      );
    }

    if (navKeys.length === 4) {
      const navHtml = navKeys.map((k) => renderKeyButtonHtml(k, `dpad-${k.id}`)).join("");
      cells.push(
        `<div class="replay-dpad" aria-label="REPLAY directional pad"><span class="replay-center">REPLAY</span>${navHtml}</div>`,
      );
    }

    const sectionHtml = `<div class="key-grid key-grid-${group.section}">${cells.join("")}</div>`;
    if (group.section === "fn" || group.section === "top") {
      upperParts.push(sectionHtml);
    } else {
      lowerParts.push(sectionHtml);
    }
  }

  return { upper: upperParts.join(""), lower: lowerParts.join("") };
}
