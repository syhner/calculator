/**
 * Pure, DOM-free keystroke macro DSL parser, formatter, cycle-stamped compiler,
 * and deterministic worker playback runner.
 */

import { ALL_KEYS, type CalcKey } from "./keypad";

/** Default stock fx-9860GII SH7305 CPU frequency (29.4912 MHz). */
export const DEFAULT_CPU_HZ = 29_491_200;

export const DEFAULT_TAP_HOLD_MS = 70;
export const DEFAULT_TAP_GAP_MS = 110;
export const DEFAULT_HOLD_GAP_MS = 90;

const RECORD_HOLD_THRESHOLD_MS = 350;
const RECORD_WAIT_THRESHOLD_MS = 200;
const RECORD_CHORD_WAIT_THRESHOLD_MS = 40;
const MAX_WAIT_MS = 60_000;
const MAX_WAIT_CYCLES = 2_000_000_000;
export const LOOP_PAUSE_MS = 250;

export type MacroStep =
  | { kind: "tap"; key: CalcKey; holdMs: number; gapMs: number; holdCycles?: number }
  | { kind: "hold"; key: CalcKey; holdMs: number; gapMs: number; holdCycles?: number }
  | { kind: "down"; key: CalcKey }
  | { kind: "up"; key: CalcKey }
  | { kind: "wait"; ms: number; cycles?: number };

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
  /** Exact emulator CPU cycle stamp when recorded inside the worker. */
  cycles?: number;
}

export interface ScheduledMacroEvent {
  readonly stepIndex: number;
  readonly deltaCycles: number;
  readonly kind: "key" | "clearKeys" | "noop";
  readonly row?: number;
  readonly col?: number;
  readonly pressed?: boolean;
}

export interface MacroPlaybackStatus {
  readonly playing: boolean;
  readonly stepIndex: number;
  readonly totalSteps: number;
  readonly iteration: number;
  readonly done: boolean;
}

export interface MacroPreset {
  id: string;
  name: string;
  script: string;
}

export const MACRO_PRESETS: readonly MacroPreset[] = [
  {
    id: "open-run-mat",
    name: "Open RUN-MAT",
    script: ["# Open RUN-MAT from main menu", "tap MENU", "wait 300ms", "tap 1"].join("\n"),
  },
  {
    id: "open-prgm",
    name: "Open Program (PRGM)",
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
  "AC-ON": "ac",
  AC_ON: "ac",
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

export function msToCycles(ms: number, cpuHz = DEFAULT_CPU_HZ): number {
  if (!Number.isFinite(ms) || ms <= 0) return 0;
  return Math.max(0, Math.round((ms * Math.max(1, cpuHz)) / 1000));
}

export function cyclesToMs(cycles: number, cpuHz = DEFAULT_CPU_HZ): number {
  if (!Number.isFinite(cycles) || cycles <= 0) return 0;
  return (cycles * 1000) / Math.max(1, cpuHz);
}

/**
 * Resolves a macro `<KEY>` token (case-insensitive) to a `CalcKey` from `ALL_KEYS`.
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

interface ParsedDuration {
  readonly ms: number;
  readonly cycles?: number;
}

function parseDuration(raw: string): ParsedDuration | null {
  const m = /^(\d+(?:\.\d+)?)(ms|s|cycles|cyc|c)?$/i.exec(raw.trim());
  if (!m) return null;
  const value = Number.parseFloat(m[1]!);
  if (!Number.isFinite(value) || value < 0) return null;
  const unit = (m[2] ?? "ms").toLowerCase();
  if (unit === "c" || unit === "cyc" || unit === "cycles") {
    if (!Number.isInteger(value)) return null;
    const clampedCycles = Math.min(MAX_WAIT_CYCLES, Math.round(value));
    return {
      ms: Math.round(cyclesToMs(clampedCycles, DEFAULT_CPU_HZ)),
      cycles: clampedCycles,
    };
  }
  const ms = unit === "s" ? value * 1000 : value;
  return { ms: Math.min(MAX_WAIT_MS, Math.round(ms)) };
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

function parseQuotedString(
  raw: string,
): { ok: true; value: string } | { ok: false; error: string } {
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
          errors.push({ line: lineNo, message: "Usage: tap <KEY> [ms|cyc]" });
          continue;
        }
        const key = resolveKeyToken(parts[0]!);
        if (!key) {
          errors.push({ line: lineNo, message: `Unknown key "${parts[0]}".` });
          continue;
        }
        let holdMs = DEFAULT_TAP_HOLD_MS;
        let holdCycles: number | undefined;
        if (parts.length === 2) {
          const parsed = parseDuration(parts[1]!);
          if (parsed === null) {
            errors.push({ line: lineNo, message: `Invalid duration "${parts[1]}".` });
            continue;
          }
          holdMs = parsed.ms;
          holdCycles = parsed.cycles;
        }
        const step: MacroStep =
          holdCycles !== undefined
            ? { kind: "tap", key, holdMs, gapMs: DEFAULT_TAP_GAP_MS, holdCycles }
            : { kind: "tap", key, holdMs, gapMs: DEFAULT_TAP_GAP_MS };
        steps.push(step);
        break;
      }

      case "hold": {
        const parts = rest.split(/\s+/).filter(Boolean);
        if (parts.length !== 2) {
          errors.push({ line: lineNo, message: "Usage: hold <KEY> <ms|cyc>" });
          continue;
        }
        const key = resolveKeyToken(parts[0]!);
        if (!key) {
          errors.push({ line: lineNo, message: `Unknown key "${parts[0]}".` });
          continue;
        }
        const duration = parseDuration(parts[1]!);
        if (duration === null) {
          errors.push({ line: lineNo, message: `Invalid duration "${parts[1]}".` });
          continue;
        }
        const step: MacroStep =
          duration.cycles !== undefined
            ? {
                kind: "hold",
                key,
                holdMs: duration.ms,
                gapMs: DEFAULT_HOLD_GAP_MS,
                holdCycles: duration.cycles,
              }
            : { kind: "hold", key, holdMs: duration.ms, gapMs: DEFAULT_HOLD_GAP_MS };
        steps.push(step);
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
          errors.push({ line: lineNo, message: "Usage: wait <ms|s|cyc>" });
          continue;
        }
        const duration = parseDuration(parts[0]!);
        if (duration === null) {
          errors.push({ line: lineNo, message: `Invalid wait duration "${parts[0]}".` });
          continue;
        }
        const step: MacroStep =
          duration.cycles !== undefined
            ? { kind: "wait", ms: duration.ms, cycles: duration.cycles }
            : { kind: "wait", ms: duration.ms };
        steps.push(step);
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

export function formatMacroScript(steps: MacroStep[]): string {
  const lines: string[] = [];
  for (const step of steps) {
    switch (step.kind) {
      case "tap": {
        const token = canonicalKeyToken(step.key);
        if (step.holdCycles !== undefined) {
          lines.push(`tap ${token} ${Math.round(step.holdCycles)}cyc`);
        } else if (Math.round(step.holdMs) === DEFAULT_TAP_HOLD_MS) {
          lines.push(`tap ${token}`);
        } else {
          lines.push(`tap ${token} ${Math.round(step.holdMs)}ms`);
        }
        break;
      }
      case "hold":
        if (step.holdCycles !== undefined) {
          lines.push(`hold ${canonicalKeyToken(step.key)} ${Math.round(step.holdCycles)}cyc`);
        } else {
          lines.push(`hold ${canonicalKeyToken(step.key)} ${Math.round(step.holdMs)}ms`);
        }
        break;
      case "down":
        lines.push(`down ${canonicalKeyToken(step.key)}`);
        break;
      case "up":
        lines.push(`up ${canonicalKeyToken(step.key)}`);
        break;
      case "wait":
        if (step.cycles !== undefined) {
          lines.push(`wait ${Math.round(step.cycles)}cyc`);
        } else {
          lines.push(`wait ${Math.round(step.ms)}ms`);
        }
        break;
    }
  }
  return lines.join("\n");
}

/**
 * Converts recorded press/release key events into a readable macro script.
 * When events include exact emulator `cycles`, timing is derived from emulated CPU cycles
 * (immune to 2×/4×/max speed modes and browser timer jitter); otherwise falls back to `timeMs`.
 */
export function eventsToMacroScript(events: RecordedKeyEvent[], cpuHz = DEFAULT_CPU_HZ): string {
  const useCycles = events.length > 0 && events.every((ev) => typeof ev.cycles === "number");
  const resolved: Array<{ key: CalcKey; pressed: boolean; timeMs: number }> = [];
  for (const ev of events) {
    const key = KEY_BY_COORD.get(`${ev.row}:${ev.col}`);
    if (!key) continue;
    const timeMs = useCycles ? cyclesToMs(ev.cycles!, cpuHz) : ev.timeMs;
    resolved.push({ key, pressed: ev.pressed, timeMs });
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

/**
 * Compiles high-level `MacroStep[]` into a flat cycle-stamped event schedule so playback
 * fires every key transition on the exact same emulated CPU cycle regardless of speed mode
 * (`1x`, `2x`, `4x`, `max`) or browser timer jitter.
 */
export function compileMacroEvents(
  steps: readonly MacroStep[],
  cpuHz = DEFAULT_CPU_HZ,
  speed = 1,
): ScheduledMacroEvent[] {
  const safeSpeed = Math.max(0.1, speed);
  const scaleCycles = (raw: number): number =>
    raw <= 0 ? 0 : Math.max(1, Math.round(raw / safeSpeed));

  const out: ScheduledMacroEvent[] = [];
  for (let stepIndex = 0; stepIndex < steps.length; stepIndex++) {
    const step = steps[stepIndex]!;
    switch (step.kind) {
      case "tap":
      case "hold": {
        const holdRaw =
          step.holdCycles !== undefined ? step.holdCycles : msToCycles(step.holdMs, cpuHz);
        const gapRaw = msToCycles(step.gapMs, cpuHz);
        out.push({
          stepIndex,
          deltaCycles: 0,
          kind: "key",
          row: step.key.row,
          col: step.key.col,
          pressed: true,
        });
        out.push({
          stepIndex,
          deltaCycles: scaleCycles(holdRaw),
          kind: "key",
          row: step.key.row,
          col: step.key.col,
          pressed: false,
        });
        const gapCycles = scaleCycles(gapRaw);
        if (gapCycles > 0) {
          out.push({ stepIndex, deltaCycles: gapCycles, kind: "noop" });
        }
        break;
      }
      case "down":
        out.push({
          stepIndex,
          deltaCycles: 0,
          kind: "key",
          row: step.key.row,
          col: step.key.col,
          pressed: true,
        });
        break;
      case "up":
        out.push({
          stepIndex,
          deltaCycles: 0,
          kind: "key",
          row: step.key.row,
          col: step.key.col,
          pressed: false,
        });
        break;
      case "wait": {
        const waitRaw = step.cycles !== undefined ? step.cycles : msToCycles(step.ms, cpuHz);
        out.push({
          stepIndex,
          deltaCycles: scaleCycles(waitRaw),
          kind: "noop",
        });
        break;
      }
    }
  }
  return out;
}

/**
 * Deterministic cycle-clocked macro player used inside the emulator worker.
 * Splits any execution budget cleanly at scheduled event boundaries so key events fire
 * on the exact same CPU cycle regardless of frame chunking or speed mode.
 */
export class MacroRunner {
  private readonly events: readonly ScheduledMacroEvent[];
  private readonly totalSteps: number;
  private readonly loop: boolean;
  private readonly loopPauseCycles: number;

  private eventIdx = 0;
  private remainingCycles = 0;
  private inLoopPause = false;
  private iteration = 1;
  private currentStepIndex = 0;
  private finished = false;

  constructor(
    events: readonly ScheduledMacroEvent[],
    totalSteps: number,
    loop: boolean,
    loopPauseCycles: number,
  ) {
    this.events = events;
    this.totalSteps = Math.max(0, totalSteps);
    this.loop = loop;
    this.loopPauseCycles = Math.max(1, Math.round(loopPauseCycles));
    if (events.length === 0) {
      this.finished = true;
    } else {
      this.remainingCycles = Math.max(0, events[0]!.deltaCycles);
      this.currentStepIndex = events[0]!.stepIndex;
    }
  }

  isFinished(): boolean {
    return this.finished;
  }

  status(): MacroPlaybackStatus {
    return {
      playing: !this.finished,
      stepIndex: this.currentStepIndex,
      totalSteps: this.totalSteps,
      iteration: this.iteration,
      done: this.finished,
    };
  }

  /**
   * Advances emulation by up to `budgetCycles`, executing scheduled key events on their exact
   * cycle boundaries. `stepFn(cycles)` must return the actual cycles executed and stop early
   * (returning `<= 0` or `shouldStop()`) if a debugger pause occurs.
   */
  advance(
    budgetCycles: number,
    stepFn: (cycles: number) => number,
    onKey: (row: number, col: number, pressed: boolean) => void,
    onClearKeys: () => void,
    shouldStop?: () => boolean,
  ): void {
    let remainingBudget = Math.max(0, Math.floor(budgetCycles));

    while (!this.finished && remainingBudget > 0) {
      if (shouldStop?.()) break;

      this.fireDueEvents(onKey, onClearKeys);
      if (this.finished) break;

      const slice = Math.min(remainingBudget, Math.max(1, this.remainingCycles));
      const ran = stepFn(slice);
      if (ran <= 0) break;

      this.remainingCycles = Math.max(0, this.remainingCycles - ran);
      remainingBudget = Math.max(0, remainingBudget - ran);

      this.fireDueEvents(onKey, onClearKeys);
    }

    // If macro finished with leftover budget, run the rest normally.
    if (this.finished && remainingBudget > 0 && !shouldStop?.()) {
      stepFn(remainingBudget);
    }
  }

  private fireDueEvents(
    onKey: (row: number, col: number, pressed: boolean) => void,
    onClearKeys: () => void,
  ): void {
    while (!this.finished && this.remainingCycles <= 0) {
      if (this.inLoopPause) {
        this.inLoopPause = false;
        this.iteration++;
        this.eventIdx = 0;
        this.remainingCycles = Math.max(0, this.events[0]!.deltaCycles);
        this.currentStepIndex = this.events[0]!.stepIndex;
        continue;
      }

      const ev = this.events[this.eventIdx]!;
      this.currentStepIndex = ev.stepIndex;
      if (ev.kind === "key" && ev.row !== undefined && ev.col !== undefined && ev.pressed !== undefined) {
        onKey(ev.row, ev.col, ev.pressed);
      } else if (ev.kind === "clearKeys") {
        onClearKeys();
      }

      this.eventIdx++;
      if (this.eventIdx < this.events.length) {
        this.remainingCycles = Math.max(0, this.events[this.eventIdx]!.deltaCycles);
      } else if (this.loop) {
        onClearKeys();
        this.inLoopPause = true;
        this.remainingCycles = this.loopPauseCycles;
      } else {
        onClearKeys();
        this.finished = true;
      }
    }
  }
}

export function estimateDurationMs(
  steps: readonly MacroStep[],
  speed: number,
  cpuHz = DEFAULT_CPU_HZ,
): number {
  let total = 0;
  for (const step of steps) {
    if (step.kind === "tap" || step.kind === "hold") {
      const holdMs =
        step.holdCycles !== undefined ? cyclesToMs(step.holdCycles, cpuHz) : step.holdMs;
      total += holdMs + step.gapMs;
    } else if (step.kind === "wait") {
      total += step.cycles !== undefined ? cyclesToMs(step.cycles, cpuHz) : step.ms;
    }
  }
  return Math.round(total / Math.max(0.1, speed));
}
