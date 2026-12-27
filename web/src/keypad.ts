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

export type DpadDirection = "up" | "down" | "left" | "right";

/**
 * Resolves a pointer offset `(dx, dy)` relative to the center of the circular REPLAY D-pad
 * into one of the four cardinal directions, with a small center deadzone.
 */
export function resolveDpadDirection(
  dx: number,
  dy: number,
  radius: number,
): DpadDirection | null {
  if (!(radius > 0)) return null;
  if (Math.hypot(dx, dy) < radius * 0.16) return null;
  if (Math.abs(dx) >= Math.abs(dy)) {
    return dx >= 0 ? "right" : "left";
  }
  return dy >= 0 ? "down" : "up";
}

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
  return `<svg class="dpad-arrow" viewBox="0 0 12 12" aria-hidden="true"><polygon points="6,2.2 10.2,9.2 1.8,9.2"${transform} fill="currentColor" /></svg>`;
}

/** Crisp Casio-authentic vector icons & math typography for primary key caps. */
const KEY_FACE_HTML: Record<string, string> = {
  sq: `<span class="math-var">x</span><sup class="math-sup">2</sup>`,
  pow: `<svg class="key-svg key-svg-pow" viewBox="0 0 20 14" aria-hidden="true"><path d="M4.2 11.4 L10 3.2 L15.8 11.4" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round"/></svg>`,
  xtt: `X,<span class="math-theta">θ</span>,T`,
  frac: `<span class="frac-a">a</span><span class="frac-b">b</span><span class="frac-slash">/</span><span class="frac-c">c</span>`,
  fd: `<span>F</span><svg class="key-svg key-svg-biarrow" viewBox="0 0 16 10" aria-hidden="true"><path d="M1.2 5 L5.2 1.6 L5.2 3.7 L10.8 3.7 L10.8 1.6 L14.8 5 L10.8 8.4 L10.8 6.3 L5.2 6.3 L5.2 8.4 Z" fill="currentColor"/></svg><span>D</span>`,
  comma: `<svg class="key-svg key-svg-comma" viewBox="0 0 12 14" aria-hidden="true"><circle cx="6.2" cy="5.4" r="2.2" fill="currentColor"/><path d="M8.1 5.6 C8.3 8.8 6.9 10.9 4.5 11.9 L3.8 10.6 C5.3 9.9 6.2 8.7 6.2 7.2" fill="currentColor"/></svg>`,
  arrow: `<svg class="key-svg key-svg-rarrow" viewBox="0 0 24 12" aria-hidden="true"><path d="M2.5 4.7 L14.5 4.7 L14.5 2.1 L21.5 6 L14.5 9.9 L14.5 7.3 L2.5 7.3 Z" fill="currentColor"/></svg>`,
  ac: `<span class="ac-main">AC</span><span class="ac-slash">/</span><span class="ac-on">ON</span>`,
  mul: `<svg class="key-svg key-svg-op" viewBox="0 0 20 20" aria-hidden="true"><path d="M5.2 5.2 L14.8 14.8 M14.8 5.2 L5.2 14.8" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round"/></svg>`,
  div: `<svg class="key-svg key-svg-op" viewBox="0 0 20 20" aria-hidden="true"><line x1="3.8" y1="10" x2="16.2" y2="10" stroke="currentColor" stroke-width="2.1" stroke-linecap="round"/><circle cx="10" cy="5.2" r="1.55" fill="currentColor"/><circle cx="10" cy="14.8" r="1.55" fill="currentColor"/></svg>`,
  add: `<svg class="key-svg key-svg-op" viewBox="0 0 20 20" aria-hidden="true"><path d="M10 4.2 L10 15.8 M4.2 10 L15.8 10" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round"/></svg>`,
  sub: `<svg class="key-svg key-svg-op" viewBox="0 0 20 20" aria-hidden="true"><line x1="4.4" y1="10" x2="15.6" y2="10" stroke="currentColor" stroke-width="2.1" stroke-linecap="round"/></svg>`,
  dot: `<svg class="key-svg key-svg-dot" viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="2.75" fill="currentColor"/></svg>`,
  neg: `<span class="neg-paren">(</span><span class="neg-bar"></span><span class="neg-paren">)</span>`,
};

/** Crisp Casio-authentic vector icons & math typography for SHIFT legends. */
const SHIFT_LEGEND_HTML: Record<string, string> = {
  f6: `G<svg class="leg-svg leg-svg-bi" viewBox="0 0 14 9" aria-hidden="true"><path d="M1 4.5 L4.5 1.5 L4.5 3.4 L9.5 3.4 L9.5 1.5 L13 4.5 L9.5 7.5 L9.5 5.6 L4.5 5.6 L4.5 7.5 Z" fill="currentColor"/></svg>T`,
  optn: `<span class="legend-light"><svg class="leg-svg leg-svg-lamp" viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="3" fill="currentColor"/><g stroke="currentColor" stroke-width="1.5" stroke-linecap="round"><line x1="8" y1="1.3" x2="8" y2="3.4"/><line x1="8" y1="12.6" x2="8" y2="14.7"/><line x1="1.3" y1="8" x2="3.4" y2="8"/><line x1="12.6" y1="8" x2="14.7" y2="8"/><line x1="3.3" y1="3.3" x2="4.8" y2="4.8"/><line x1="11.2" y1="11.2" x2="12.7" y2="12.7"/><line x1="12.7" y1="3.3" x2="11.2" y2="4.8"/><line x1="4.8" y1="11.2" x2="3.3" y2="12.7"/></g></svg><span class="legend-light-badge">LIGHT</span></span>`,
  alpha: `<span class="legend-alock-box">A</span>-LOCK`,
  sq: `<svg class="leg-svg leg-svg-sqrt" viewBox="0 0 16 12" aria-hidden="true"><path d="M1.2 6.8 L3.1 6.8 L5.3 10.6 L8.2 2.1 L14.8 2.1" fill="none" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"/></svg>`,
  pow: `<svg class="leg-svg leg-svg-xroot" viewBox="0 0 19 13" aria-hidden="true"><text x="1" y="6.8" fill="currentColor" font-family="Georgia, Times New Roman, serif" font-style="italic" font-size="7.6" font-weight="700">x</text><path d="M5 7.3 L6.6 7.3 L8.6 11.2 L11.3 2.5 L17.8 2.5" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"/></svg>`,
  xtt: `<svg class="leg-svg leg-svg-angle" viewBox="0 0 13 11" aria-hidden="true"><path d="M11 2 L2 9.4 L11.5 9.4" fill="none" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"/></svg>`,
  log: `10<sup class="leg-sup math-var">x</sup>`,
  ln: `<span class="math-var">e</span><sup class="leg-sup math-var">x</sup>`,
  sin: `sin<sup class="leg-sup">−1</sup>`,
  cos: `cos<sup class="leg-sup">−1</sup>`,
  tan: `tan<sup class="leg-sup">−1</sup>`,
  frac: `<svg class="leg-svg leg-svg-mfrac" viewBox="0 0 21 13" aria-hidden="true"><rect x="1" y="4.5" width="5.2" height="4" fill="currentColor" rx="0.4"/><line x1="8.2" y1="6.5" x2="19.5" y2="6.5" stroke="currentColor" stroke-width="1.35"/><rect x="10.2" y="1.1" width="7.2" height="3.6" fill="none" stroke="currentColor" stroke-width="1.2"/><rect x="10.2" y="8.3" width="7.2" height="3.6" fill="none" stroke="currentColor" stroke-width="1.2"/></svg>`,
  fd: `<svg class="leg-svg leg-svg-fconv" viewBox="0 0 34 14" aria-hidden="true"><text x="0.5" y="10" fill="currentColor" font-family="ui-sans-serif, system-ui, sans-serif" font-size="8.6" font-weight="700">a</text><text x="6.5" y="5.8" fill="currentColor" font-family="ui-sans-serif, system-ui, sans-serif" font-size="6.4" font-weight="700">b</text><line x1="6" y1="7.1" x2="11.8" y2="7.1" stroke="currentColor" stroke-width="1.1"/><text x="6.8" y="12.6" fill="currentColor" font-family="ui-sans-serif, system-ui, sans-serif" font-size="6.4" font-weight="700">c</text><path d="M13 7.1 L15.6 4.9 L15.6 6.3 L19.4 6.3 L19.4 4.9 L22 7.1 L19.4 9.3 L19.4 7.9 L15.6 7.9 L15.6 9.3 Z" fill="currentColor"/><text x="23.8" y="5.8" fill="currentColor" font-family="ui-sans-serif, system-ui, sans-serif" font-size="6.4" font-weight="700">d</text><line x1="23.3" y1="7.1" x2="29.3" y2="7.1" stroke="currentColor" stroke-width="1.1"/><text x="24.2" y="12.6" fill="currentColor" font-family="ui-sans-serif, system-ui, sans-serif" font-size="6.4" font-weight="700">c</text></svg>`,
  lparen: `<svg class="leg-svg leg-svg-cbrt" viewBox="0 0 18 13" aria-hidden="true"><text x="1" y="6.6" fill="currentColor" font-family="ui-sans-serif, system-ui, sans-serif" font-size="6.8" font-weight="700">3</text><path d="M4.8 7.3 L6.4 7.3 L8.4 11.2 L11.1 2.5 L17.2 2.5" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"/></svg>`,
  rparen: `<span class="math-var">x</span><sup class="leg-sup">−1</sup>`,
  comma: `<svg class="leg-svg leg-svg-jump" viewBox="0 0 22 13" aria-hidden="true"><rect x="1.2" y="5.2" width="6.8" height="6.2" fill="none" stroke="currentColor" stroke-width="1.2"/><rect x="12.6" y="5.2" width="7.2" height="6.2" fill="none" stroke="currentColor" stroke-width="1.65"/><path d="M5.2 4.4 C6.8 1.2 13.6 1.2 15.6 3.7" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/><polygon points="16.8,4.6 13.8,3.9 16,1.8" fill="currentColor"/></svg>`,
  arrow: `<svg class="leg-svg leg-svg-swap" viewBox="0 0 18 13" aria-hidden="true"><rect x="2" y="5.6" width="6.8" height="5.8" fill="none" stroke="currentColor" stroke-width="1.25"/><rect x="8.2" y="4.2" width="6.2" height="5.4" fill="currentColor" rx="0.4"/><path d="M12.2 3.4 C11 1 5.6 1 4.2 3.8" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/><polygon points="3.3,4.9 3.1,2 5.7,3.3" fill="currentColor"/></svg>`,
  k0: `<span class="math-var">i</span>`,
  exp: `<span class="math-pi">π</span>`,
  exe: `<svg class="leg-svg leg-svg-ret" viewBox="0 0 16 11" aria-hidden="true"><path d="M13 1.8 L13 6.8 L4.4 6.8" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/><polygon points="1.8,6.8 5.6,4.3 5.6,9.3" fill="currentColor"/></svg>`,
};

/** Italic math styling for specific ALPHA legends (`r`, `θ`). */
const ALPHA_LEGEND_HTML: Record<string, string> = {
  sq: `<span class="math-var">r</span>`,
  pow: `<span class="math-theta">θ</span>`,
};

function renderKeyButtonHtml(k: CalcKey, extraClass?: string): string {
  const cls = extraClass ? `key key-${k.variant} ${extraClass}` : `key key-${k.variant}`;
  const title = k.pcKeys ? `Shortcut: ${k.pcKeys.join(", ")}` : k.label;
  if (k.variant === "nav") {
    return `<button type="button" class="${cls}" data-key-id="${escapeHtml(k.id)}" aria-label="${escapeHtml(k.id)}" title="${escapeHtml(title)}">${renderNavArrowSvg(k.id)}</button>`;
  }
  const faceHtml = KEY_FACE_HTML[k.id] ?? escapeHtml(k.label);
  const keyClass = `${cls} key-id-${k.id}`;
  return `<button type="button" class="${keyClass}" data-key-id="${escapeHtml(k.id)}" title="${escapeHtml(title)}">${faceHtml}</button>`;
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
      const hasShift = Boolean(k.shiftLabel || SHIFT_LEGEND_HTML[k.id]);
      const hasAlpha = Boolean(k.alphaLabel);
      if (hasShift || hasAlpha) {
        const centered = hasShift && !hasAlpha;
        const cls = centered ? "key-legend centered" : "key-legend";
        const shiftInner = SHIFT_LEGEND_HTML[k.id] ?? escapeHtml(k.shiftLabel ?? "");
        const alphaInner = ALPHA_LEGEND_HTML[k.id] ?? escapeHtml(k.alphaLabel ?? "");
        const shiftSpan = `<span class="legend-shift">${shiftInner}</span>`;
        const alphaSpan = `<span class="legend-alpha">${alphaInner}</span>`;
        legendHtml = `<div class="${cls}">${centered ? shiftSpan : shiftSpan + alphaSpan}</div>`;
      } else {
        legendHtml = `<div class="key-legend empty" aria-hidden="true"></div>`;
      }
      cells.push(
        `<div class="key-cell key-cell-${k.variant}" style="grid-column:${k.gridCol};grid-row:${k.gridRow}">${legendHtml}${renderKeyButtonHtml(k)}</div>`,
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
