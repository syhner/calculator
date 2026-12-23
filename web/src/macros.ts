/**
 * Keystroke Macros & Replay:
 * - Single-source-of-truth text DSL parser, formatter, and key-event recorder
 * - Deterministic async playback engine with speed control and looping
 * - Modal UI with presets, localStorage library, and .txt import/export
 */

import { ALL_KEYS, type CalcKey } from "./keypad";
import "./macros.css";

export const DEFAULT_TAP_HOLD_MS = 70;
export const DEFAULT_TAP_GAP_MS = 110;
export const DEFAULT_HOLD_GAP_MS = 90;

const RECORD_HOLD_THRESHOLD_MS = 350;
const RECORD_WAIT_THRESHOLD_MS = 200;
const RECORD_CHORD_WAIT_THRESHOLD_MS = 40;
const MAX_WAIT_MS = 60_000;
const LOOP_PAUSE_MS = 250;
const STORAGE_KEY = "sh7305-macros-v1";

export type MacroStep =
  | { kind: "tap"; key: CalcKey; holdMs: number; gapMs: number }
  | { kind: "hold"; key: CalcKey; holdMs: number; gapMs: number }
  | { kind: "down"; key: CalcKey }
  | { kind: "up"; key: CalcKey }
  | { kind: "wait"; ms: number };

export interface MacroParseError {
  line: number;
  message: string;
}

export interface MacroParseResult {
  steps: MacroStep[];
  errors: MacroParseError[];
}

export interface RecordedKeyEvent {
  row: number;
  col: number;
  pressed: boolean;
  timeMs: number;
}

export interface SavedMacro {
  id: string;
  name: string;
  script: string;
  updatedAt: number;
}

export interface MacroPreset {
  id: string;
  name: string;
  script: string;
}

export interface MacrosModalCallbacks {
  setKey: (row: number, col: number, pressed: boolean) => void;
  clearKeys: () => void;
  showToast: (message: string, variant?: "ok" | "error") => void;
  onStateChange?: (state: { recording: boolean; playing: boolean }) => void;
}

export const MACRO_PRESETS: readonly MacroPreset[] = [
  {
    id: "open-run-mat",
    name: "Open RUN-MAT",
    script: ["# Open RUN-MAT from main menu", "tap MENU", "wait 300ms", "tap 1"].join("\n"),
  },
  {
    id: "open-prgm",
    name: "Open PRGM",
    script: ["# Open Program (PRGM) from main menu", "tap MENU", "wait 300ms", "tap B"].join("\n"),
  },
  {
    id: "open-link-recv",
    name: "Open LINK RECV",
    script: [
      "# Open LINK menu and press F2 (RECV)",
      "tap MENU",
      "wait 300ms",
      "tap D",
      "wait 300ms",
      "tap F2",
    ].join("\n"),
  },
  {
    id: "compute-12x34",
    name: "Compute 12×34",
    script: ["# Type and evaluate 12*34", 'type "12*34"', "tap EXE"].join("\n"),
  },
];

// ── Key lookup tables built from ALL_KEYS ─────────────────────────────────

const KEY_BY_ID = new Map<string, CalcKey>();
const KEY_BY_LABEL = new Map<string, CalcKey>();
const KEY_BY_ALPHA = new Map<string, CalcKey>();
const KEY_BY_COORD = new Map<string, CalcKey>();

for (const key of ALL_KEYS) {
  KEY_BY_ID.set(key.id.toUpperCase(), key);
  KEY_BY_LABEL.set(key.label.toUpperCase(), key);
  if (key.alphaLabel) {
    KEY_BY_ALPHA.set(key.alphaLabel.toUpperCase(), key);
  }
  KEY_BY_COORD.set(`${key.row}:${key.col}`, key);
}

const KEY_ALIASES: Record<string, string> = {
  ENTER: "exe",
  RETURN: "exe",
  CR: "exe",
  AC: "ac",
  ON: "ac",
  ACON: "ac",
  AC_ON: "ac",
  "AC-ON": "ac",
  "AC/ON": "ac",
  DEL: "del",
  DELETE: "del",
  BACKSPACE: "del",
  BS: "del",
  ESC: "exit",
  ESCAPE: "exit",
  UP: "up",
  ARROWUP: "up",
  DOWN: "down",
  ARROWDOWN: "down",
  LEFT: "left",
  ARROWLEFT: "left",
  RIGHT: "right",
  ARROWRIGHT: "right",
  PLUS: "add",
  ADD: "add",
  "+": "add",
  MINUS: "sub",
  SUB: "sub",
  "-": "sub",
  "−": "sub",
  MUL: "mul",
  MULT: "mul",
  MULTIPLY: "mul",
  TIMES: "mul",
  "*": "mul",
  "×": "mul",
  DIV: "div",
  DIVIDE: "div",
  "/": "div",
  "÷": "div",
  DOT: "dot",
  PERIOD: "dot",
  DECIMAL: "dot",
  ".": "dot",
  POW: "pow",
  CARET: "pow",
  "^": "pow",
  SQ: "sq",
  SQUARE: "sq",
  X2: "sq",
  "X^2": "sq",
  LPAREN: "lparen",
  "(": "lparen",
  RPAREN: "rparen",
  ")": "rparen",
  COMMA: "comma",
  ",": "comma",
  ARROW: "arrow",
  STO: "arrow",
  STORE: "arrow",
  "->": "arrow",
  "→": "arrow",
  NEG: "neg",
  NEGATE: "neg",
  CHS: "neg",
  "(-)": "neg",
  "(−)": "neg",
  FRAC: "frac",
  ABC: "frac",
  "AB/C": "frac",
  FD: "fd",
  "F<->D": "fd",
  "F↔D": "fd",
  XTT: "xtt",
  "X,T,T": "xtt",
  XTHETAT: "xtt",
  EE: "exp",
  E10: "exp",
};

const CANONICAL_TOKENS: Record<string, string> = {
  k0: "0",
  k1: "1",
  k2: "2",
  k3: "3",
  k4: "4",
  k5: "5",
  k6: "6",
  k7: "7",
  k8: "8",
  k9: "9",
  add: "+",
  sub: "-",
  mul: "*",
  div: "/",
  dot: ".",
  pow: "^",
  lparen: "(",
  rparen: ")",
  comma: ",",
};

function canonicalKeyToken(key: CalcKey): string {
  return CANONICAL_TOKENS[key.id] ?? key.id.toUpperCase();
}

function getRequiredKey(id: string): CalcKey {
  const found = KEY_BY_ID.get(id.toUpperCase());
  if (!found) {
    throw new Error(`Missing required keypad key "${id}"`);
  }
  return found;
}

const KEY_SHIFT = getRequiredKey("shift");
const KEY_ALPHA = getRequiredKey("alpha");
const KEY_DOT = getRequiredKey("dot");
const KEY_EXP = getRequiredKey("exp");
const KEY_ADD = getRequiredKey("add");
const KEY_SUB = getRequiredKey("sub");
const KEY_MUL = getRequiredKey("mul");
const KEY_DIV = getRequiredKey("div");
const KEY_POW = getRequiredKey("pow");
const KEY_LPAREN = getRequiredKey("lparen");
const KEY_RPAREN = getRequiredKey("rparen");
const KEY_COMMA = getRequiredKey("comma");
const KEY_EXE = getRequiredKey("exe");

function makeTap(key: CalcKey, holdMs = DEFAULT_TAP_HOLD_MS): MacroStep {
  return { kind: "tap", key, holdMs, gapMs: DEFAULT_TAP_GAP_MS };
}

/**
 * Resolves a macro `<KEY>` token (case-insensitive) to a `CalcKey` from `ALL_KEYS`.
 * Supports key IDs, display labels, common aliases (`ENTER`, `AC`, `UP`, `+`, `*`, etc.),
 * and alpha labels (`A`-`Z`, `SPACE`).
 */
export function resolveKeyToken(token: string): CalcKey | null {
  const trimmed = token.trim();
  if (!trimmed) return null;

  const upper = trimmed.toUpperCase();

  const byId = KEY_BY_ID.get(upper);
  if (byId) return byId;

  const byLabel = KEY_BY_LABEL.get(upper);
  if (byLabel) return byLabel;

  const aliasId = KEY_ALIASES[upper];
  if (aliasId) {
    return KEY_BY_ID.get(aliasId.toUpperCase()) ?? null;
  }

  const byAlpha = KEY_BY_ALPHA.get(upper);
  if (byAlpha) return byAlpha;

  return null;
}

function expandSingleChar(ch: string): MacroStep[] | null {
  if (ch >= "0" && ch <= "9") {
    const k = KEY_BY_ID.get(`K${ch}`);
    return k ? [makeTap(k)] : null;
  }

  switch (ch) {
    case "+":
      return [makeTap(KEY_ADD)];
    case "-":
    case "−":
      return [makeTap(KEY_SUB)];
    case "*":
    case "×":
      return [makeTap(KEY_MUL)];
    case "/":
    case "÷":
      return [makeTap(KEY_DIV)];
    case ".":
      return [makeTap(KEY_DOT)];
    case "(":
      return [makeTap(KEY_LPAREN)];
    case ")":
      return [makeTap(KEY_RPAREN)];
    case ",":
      return [makeTap(KEY_COMMA)];
    case "^":
      return [makeTap(KEY_POW)];
    case "=":
      return [makeTap(KEY_SHIFT), makeTap(KEY_DOT)];
    case " ":
      return [makeTap(KEY_ALPHA), makeTap(KEY_DOT)];
    case '"':
      return [makeTap(KEY_ALPHA), makeTap(KEY_EXP)];
    case "[":
      return [makeTap(KEY_SHIFT), makeTap(KEY_ADD)];
    case "]":
      return [makeTap(KEY_SHIFT), makeTap(KEY_SUB)];
    case "{":
      return [makeTap(KEY_SHIFT), makeTap(KEY_MUL)];
    case "}":
      return [makeTap(KEY_SHIFT), makeTap(KEY_DIV)];
    case "\n":
      return [makeTap(KEY_EXE)];
  }

  const upper = ch.toUpperCase();
  if (upper >= "A" && upper <= "Z") {
    const letterKey = KEY_BY_ALPHA.get(upper);
    if (letterKey) {
      return [makeTap(KEY_ALPHA), makeTap(letterKey)];
    }
  }

  return null;
}

/**
 * Expands a printable string into calculator key `MacroStep` taps:
 * digits, operators, punctuation, `=` (`SHIFT` + `.`), space (`ALPHA` + `.`),
 * and `A`-`Z` (`ALPHA` + letter key).
 */
export function expandTypeText(text: string): MacroStep[] {
  const steps: MacroStep[] = [];
  for (const ch of text) {
    const expanded = expandSingleChar(ch);
    if (expanded) {
      steps.push(...expanded);
    }
  }
  return steps;
}

function parseDurationMs(raw: string): number | null {
  const m = /^(\d+(?:\.\d+)?)(ms|s)?$/i.exec(raw.trim());
  if (!m) return null;
  const value = Number.parseFloat(m[1]!);
  if (!Number.isFinite(value) || value < 0) return null;
  const unit = (m[2] ?? "ms").toLowerCase();
  const ms = unit === "s" ? value * 1000 : value;
  return Math.min(MAX_WAIT_MS, Math.round(ms));
}

function stripInlineComment(line: string): string {
  let inQuotes = false;
  let escaped = false;
  for (let i = 0; i < line.length; i++) {
    const ch = line[i]!;
    if (escaped) {
      escaped = false;
      continue;
    }
    if (inQuotes && ch === "\\") {
      escaped = true;
      continue;
    }
    if (ch === '"') {
      inQuotes = !inQuotes;
      continue;
    }
    if (!inQuotes && ch === "#") {
      return line.slice(0, i);
    }
  }
  return line;
}

function parseQuotedString(raw: string): { ok: true; value: string } | { ok: false; error: string } {
  const trimmed = raw.trim();
  if (!trimmed.startsWith('"')) {
    return { ok: false, error: 'Expected a quoted string, e.g. type "12*34".' };
  }

  let out = "";
  let escaped = false;
  let closedAt = -1;
  for (let i = 1; i < trimmed.length; i++) {
    const ch = trimmed[i]!;
    if (escaped) {
      if (ch === "n") out += "\n";
      else if (ch === '"' || ch === "\\") out += ch;
      else out += ch;
      escaped = false;
      continue;
    }
    if (ch === "\\") {
      escaped = true;
      continue;
    }
    if (ch === '"') {
      closedAt = i;
      break;
    }
    out += ch;
  }

  if (closedAt === -1) {
    return { ok: false, error: "Unterminated string literal in type command." };
  }
  const trailing = trimmed.slice(closedAt + 1).trim();
  if (trailing.length > 0) {
    return { ok: false, error: `Unexpected trailing text "${trailing}" after string.` };
  }
  return { ok: true, value: out };
}

/**
 * Parses a keystroke macro script into executable `MacroStep[]` and line-numbered errors.
 */
export function parseMacroScript(script: string): MacroParseResult {
  const steps: MacroStep[] = [];
  const errors: MacroParseError[] = [];
  const lines = script.split(/\r?\n/);

  for (let idx = 0; idx < lines.length; idx++) {
    const lineNo = idx + 1;
    const cleaned = stripInlineComment(lines[idx]!).trim();
    if (!cleaned) continue;

    const firstSpace = cleaned.search(/\s/);
    const cmd = (firstSpace === -1 ? cleaned : cleaned.slice(0, firstSpace)).toLowerCase();
    const rest = firstSpace === -1 ? "" : cleaned.slice(firstSpace).trim();

    switch (cmd) {
      case "tap": {
        const parts = rest.split(/\s+/).filter(Boolean);
        if (parts.length < 1 || parts.length > 2) {
          errors.push({ line: lineNo, message: "Usage: tap <KEY> [holdMs]" });
          continue;
        }
        const key = resolveKeyToken(parts[0]!);
        if (!key) {
          errors.push({ line: lineNo, message: `Unknown key "${parts[0]}".` });
          continue;
        }
        let holdMs = DEFAULT_TAP_HOLD_MS;
        if (parts.length === 2) {
          const parsed = parseDurationMs(parts[1]!);
          if (parsed === null) {
            errors.push({ line: lineNo, message: `Invalid duration "${parts[1]}".` });
            continue;
          }
          holdMs = parsed;
        }
        steps.push({ kind: "tap", key, holdMs, gapMs: DEFAULT_TAP_GAP_MS });
        break;
      }

      case "hold": {
        const parts = rest.split(/\s+/).filter(Boolean);
        if (parts.length !== 2) {
          errors.push({ line: lineNo, message: "Usage: hold <KEY> <ms>" });
          continue;
        }
        const key = resolveKeyToken(parts[0]!);
        if (!key) {
          errors.push({ line: lineNo, message: `Unknown key "${parts[0]}".` });
          continue;
        }
        const duration = parseDurationMs(parts[1]!);
        if (duration === null) {
          errors.push({ line: lineNo, message: `Invalid duration "${parts[1]}".` });
          continue;
        }
        steps.push({ kind: "hold", key, holdMs: duration, gapMs: DEFAULT_HOLD_GAP_MS });
        break;
      }

      case "down":
      case "up": {
        const parts = rest.split(/\s+/).filter(Boolean);
        if (parts.length !== 1) {
          errors.push({ line: lineNo, message: `Usage: ${cmd} <KEY>` });
          continue;
        }
        const key = resolveKeyToken(parts[0]!);
        if (!key) {
          errors.push({ line: lineNo, message: `Unknown key "${parts[0]}".` });
          continue;
        }
        steps.push({ kind: cmd, key });
        break;
      }

      case "wait": {
        const parts = rest.split(/\s+/).filter(Boolean);
        if (parts.length !== 1) {
          errors.push({ line: lineNo, message: "Usage: wait <ms|s>" });
          continue;
        }
        const duration = parseDurationMs(parts[0]!);
        if (duration === null) {
          errors.push({ line: lineNo, message: `Invalid wait duration "${parts[0]}".` });
          continue;
        }
        steps.push({ kind: "wait", ms: duration });
        break;
      }

      case "type": {
        const parsed = parseQuotedString(rest);
        if (!parsed.ok) {
          errors.push({ line: lineNo, message: parsed.error });
          continue;
        }
        const unsupported: string[] = [];
        const lineSteps: MacroStep[] = [];
        for (const ch of parsed.value) {
          const expanded = expandSingleChar(ch);
          if (!expanded) {
            if (!unsupported.includes(ch)) unsupported.push(ch);
          } else {
            lineSteps.push(...expanded);
          }
        }
        if (unsupported.length > 0) {
          errors.push({
            line: lineNo,
            message: `Unsupported character(s) in type: ${unsupported.map((c) => `"${c}"`).join(", ")}`,
          });
          continue;
        }
        steps.push(...lineSteps);
        break;
      }

      default:
        errors.push({
          line: lineNo,
          message: `Unknown command "${cmd}". Expected tap, hold, down, up, wait, or type.`,
        });
        break;
    }
  }

  return { steps, errors };
}

/**
 * Formats an array of `MacroStep` items back into clean, canonical DSL text.
 */
export function formatMacroScript(steps: MacroStep[]): string {
  const lines: string[] = [];
  for (const step of steps) {
    switch (step.kind) {
      case "tap": {
        const token = canonicalKeyToken(step.key);
        if (Math.round(step.holdMs) === DEFAULT_TAP_HOLD_MS) {
          lines.push(`tap ${token}`);
        } else {
          lines.push(`tap ${token} ${Math.round(step.holdMs)}ms`);
        }
        break;
      }
      case "hold":
        lines.push(`hold ${canonicalKeyToken(step.key)} ${Math.round(step.holdMs)}ms`);
        break;
      case "down":
        lines.push(`down ${canonicalKeyToken(step.key)}`);
        break;
      case "up":
        lines.push(`up ${canonicalKeyToken(step.key)}`);
        break;
      case "wait":
        lines.push(`wait ${Math.round(step.ms)}ms`);
        break;
    }
  }
  return lines.join("\n");
}

/**
 * Converts recorded press/release key events into a readable macro script.
 * Non-overlapping press+release pairs collapse into `tap` or `hold`, overlapping
 * key combos emit `down`/`up`, and idle pauses emit `wait`.
 */
export function eventsToMacroScript(events: RecordedKeyEvent[]): string {
  const resolved: Array<{ key: CalcKey; pressed: boolean; timeMs: number }> = [];
  for (const ev of events) {
    const key = KEY_BY_COORD.get(`${ev.row}:${ev.col}`);
    if (!key) continue;
    resolved.push({ key, pressed: ev.pressed, timeMs: ev.timeMs });
  }
  resolved.sort((a, b) => a.timeMs - b.timeMs);

  const steps: MacroStep[] = [];
  const held = new Map<string, CalcKey>();
  let prevTime: number | null = null;

  let i = 0;
  while (i < resolved.length) {
    const ev = resolved[i]!;
    const next = resolved[i + 1];

    // Collapse clean non-overlapping press + release of the same key into tap or hold.
    if (ev.pressed && held.size === 0 && next && !next.pressed && next.key.id === ev.key.id) {
      if (prevTime !== null) {
        const idleGap = Math.min(MAX_WAIT_MS, Math.max(0, Math.round(ev.timeMs - prevTime)));
        if (idleGap >= RECORD_WAIT_THRESHOLD_MS) {
          steps.push({ kind: "wait", ms: idleGap });
        }
      }

      const holdMs = Math.min(MAX_WAIT_MS, Math.max(0, Math.round(next.timeMs - ev.timeMs)));
      if (holdMs >= RECORD_HOLD_THRESHOLD_MS) {
        steps.push({ kind: "hold", key: ev.key, holdMs, gapMs: DEFAULT_HOLD_GAP_MS });
      } else {
        steps.push({
          kind: "tap",
          key: ev.key,
          holdMs: DEFAULT_TAP_HOLD_MS,
          gapMs: DEFAULT_TAP_GAP_MS,
        });
      }

      prevTime = next.timeMs;
      i += 2;
      continue;
    }

    if (ev.pressed && held.has(ev.key.id)) {
      i += 1;
      continue;
    }

    if (prevTime !== null) {
      const gap = Math.min(MAX_WAIT_MS, Math.max(0, Math.round(ev.timeMs - prevTime)));
      const threshold = held.size > 0 ? RECORD_CHORD_WAIT_THRESHOLD_MS : RECORD_WAIT_THRESHOLD_MS;
      if (gap >= threshold) {
        steps.push({ kind: "wait", ms: gap });
      }
    }

    if (ev.pressed) {
      held.set(ev.key.id, ev.key);
      steps.push({ kind: "down", key: ev.key });
    } else {
      held.delete(ev.key.id);
      steps.push({ kind: "up", key: ev.key });
    }
    prevTime = ev.timeMs;
    i += 1;
  }

  // Ensure any keys still held at end of recording are released cleanly.
  for (const key of held.values()) {
    steps.push({ kind: "up", key });
  }

  return formatMacroScript(steps);
}

function estimateDurationMs(steps: MacroStep[], speed: number): number {
  let total = 0;
  for (const step of steps) {
    if (step.kind === "tap" || step.kind === "hold") {
      total += step.holdMs + step.gapMs;
    } else if (step.kind === "wait") {
      total += step.ms;
    }
  }
  return Math.round(total / Math.max(0.1, speed));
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

// ── Macros Modal UI & Playback Controller ─────────────────────────────────

export class MacrosModal {
  private readonly dialog: HTMLDialogElement;
  private readonly callbacks: MacrosModalCallbacks;

  private recording = false;
  private playing = false;
  private recordedEvents: RecordedKeyEvent[] = [];
  private speed = 1;
  private loop = false;
  private playRunId = 0;
  private cancelSleep: (() => void) | null = null;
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
      this.stopRecording();
    } else {
      this.startRecording();
    }
  }

  stopPlayback(): void {
    if (!this.playing) return;
    this.playRunId++;
    this.playing = false;
    this.cancelSleep?.();
    this.cancelSleep = null;
    this.callbacks.clearKeys();
    this.progressEl.textContent = "Stopped";
    this.syncControlsUi();
    this.notifyStateChange();
  }

  /** Called by `main.ts` whenever the user presses/releases a calculator key while recording. */
  recordKey(row: number, col: number, pressed: boolean): void {
    if (!this.recording) return;
    this.recordedEvents.push({
      row,
      col,
      pressed,
      timeMs: performance.now(),
    });
  }

  private startRecording(): void {
    this.stopPlayback();
    this.recordedEvents = [];
    this.recording = true;
    this.syncControlsUi();
    this.notifyStateChange();
    this.close();
    this.callbacks.showToast(
      "Recording macro — press calculator keys, then stop recording to review",
      "ok",
    );
  }

  private stopRecording(): void {
    if (!this.recording) return;
    this.recording = false;
    const script = eventsToMacroScript(this.recordedEvents);
    this.recordedEvents = [];

    if (script.length > 0) {
      this.editorEl.value = script;
      this.validateEditor();
      const count = this.lastParsed.steps.length;
      this.callbacks.showToast(
        `Captured ${count} macro step${count === 1 ? "" : "s"}`,
        "ok",
      );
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

    const runId = ++this.playRunId;
    this.playing = true;
    this.syncControlsUi();
    this.notifyStateChange();
    void this.runPlaybackLoop(parsed.steps, runId);
  }

  private async runPlaybackLoop(steps: MacroStep[], runId: number): Promise<void> {
    const total = steps.length;
    let iteration = 0;

    try {
      do {
        iteration++;
        for (let i = 0; i < total; i++) {
          if (this.playRunId !== runId || !this.playing) return;
          const step = steps[i]!;
          const loopPrefix = this.loop && iteration > 1 ? `Loop ${iteration} · ` : "";
          this.progressEl.textContent = `${loopPrefix}Step ${i + 1} / ${total}`;

          const scale = (ms: number): number =>
            ms <= 0 ? 0 : Math.max(10, Math.round(ms / this.speed));

          switch (step.kind) {
            case "tap":
            case "hold": {
              this.callbacks.setKey(step.key.row, step.key.col, true);
              if (!(await this.sleep(scale(step.holdMs), runId))) return;
              this.callbacks.setKey(step.key.row, step.key.col, false);
              if (!(await this.sleep(scale(step.gapMs), runId))) return;
              break;
            }
            case "down":
              this.callbacks.setKey(step.key.row, step.key.col, true);
              break;
            case "up":
              this.callbacks.setKey(step.key.row, step.key.col, false);
              break;
            case "wait":
              if (!(await this.sleep(scale(step.ms), runId))) return;
              break;
          }
        }

        if (this.loop && this.playRunId === runId && this.playing) {
          this.callbacks.clearKeys();
          if (!(await this.sleep(Math.max(40, Math.round(LOOP_PAUSE_MS / this.speed)), runId))) {
            return;
          }
        }
      } while (this.loop && this.playRunId === runId && this.playing);

      if (this.playRunId === runId) {
        this.playing = false;
        this.callbacks.clearKeys();
        this.progressEl.textContent = `Done (${total} / ${total})`;
        this.syncControlsUi();
        this.notifyStateChange();
      }
    } catch (err) {
      if (this.playRunId === runId) {
        this.playing = false;
        this.callbacks.clearKeys();
        this.progressEl.textContent = "Error";
        this.syncControlsUi();
        this.notifyStateChange();
        this.callbacks.showToast(`Macro playback failed: ${String(err)}`, "error");
      }
    }
  }

  private sleep(ms: number, runId: number): Promise<boolean> {
    if (ms <= 0) {
      return Promise.resolve(this.playRunId === runId && this.playing);
    }
    return new Promise<boolean>((resolve) => {
      const timer = window.setTimeout(() => {
        if (this.cancelSleep === cancel) {
          this.cancelSleep = null;
        }
        resolve(this.playRunId === runId && this.playing);
      }, ms);

      const cancel = () => {
        window.clearTimeout(timer);
        resolve(false);
      };
      this.cancelSleep = cancel;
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
              tap &lt;KEY&gt; [ms] · hold &lt;KEY&gt; &lt;ms&gt; · down/up &lt;KEY&gt; · wait &lt;ms|s&gt; · type "text"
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
              accept=".txt,.macro,text/plain"
              class="hidden"
              data-macro="file-input"
            />
          </form>

          <div class="macros-saved-list" data-macro="saved-list"></div>
        </div>
      </div>

      <div class="modal-footer">
        <span class="macros-footer-hint">
          Macros are stored locally in this browser. Recording closes this dialog so you can press keys directly.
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
          this.recordedEvents = [];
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
      const extra =
        parsed.errors.length > 1 ? ` (+${parsed.errors.length - 1} more)` : "";
      this.validationEl.classList.add("error");
      this.validationEl.textContent = `Line ${first.line}: ${first.message}${extra}`;
      return;
    }

    if (parsed.steps.length === 0) {
      this.validationEl.textContent = "0 steps · Pick a preset, record keys, or type commands above.";
      return;
    }

    const est = estimateDurationMs(parsed.steps, this.speed);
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
