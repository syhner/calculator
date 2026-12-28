import { describe, expect, it } from "vitest";
import { ALL_KEYS } from "../keypad";
import {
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
  type MacroStep,
  type RecordedKeyEvent,
} from "../macros";

function keyById(id: string) {
  const found = ALL_KEYS.find((k) => k.id === id);
  if (!found) throw new Error(`Missing test key "${id}"`);
  return found;
}

describe("resolveKeyToken (macros.ts)", () => {
  it("resolves key IDs, display labels, aliases, and alpha labels case-insensitively", () => {
    // Key IDs
    expect(resolveKeyToken("exe")?.id).toBe("exe");
    expect(resolveKeyToken("  EXE  ")?.id).toBe("exe");
    expect(resolveKeyToken("k7")?.id).toBe("k7");
    expect(resolveKeyToken("F1")?.id).toBe("f1");
    expect(resolveKeyToken("xtt")?.id).toBe("xtt");

    // Display labels
    expect(resolveKeyToken("0")?.id).toBe("k0");
    expect(resolveKeyToken("9")?.id).toBe("k9");
    expect(resolveKeyToken("AC/ON")?.id).toBe("ac");
    expect(resolveKeyToken("X,θ,T")?.id).toBe("xtt");
    expect(resolveKeyToken("F↔D")?.id).toBe("fd");
    expect(resolveKeyToken("a b/c")?.id).toBe("frac");
    expect(resolveKeyToken("×")?.id).toBe("mul");
    expect(resolveKeyToken("÷")?.id).toBe("div");
    expect(resolveKeyToken("−")?.id).toBe("sub");

    // Aliases
    expect(resolveKeyToken("ENTER")?.id).toBe("exe");
    expect(resolveKeyToken("return")?.id).toBe("exe");
    expect(resolveKeyToken("cr")?.id).toBe("exe");
    expect(resolveKeyToken("ac")?.id).toBe("ac");
    expect(resolveKeyToken("on")?.id).toBe("ac");
    expect(resolveKeyToken("ac-on")?.id).toBe("ac");
    expect(resolveKeyToken("backspace")?.id).toBe("del");
    expect(resolveKeyToken("bs")?.id).toBe("del");
    expect(resolveKeyToken("delete")?.id).toBe("del");
    expect(resolveKeyToken("esc")?.id).toBe("exit");
    expect(resolveKeyToken("escape")?.id).toBe("exit");
    expect(resolveKeyToken("ArrowUp")?.id).toBe("up");
    expect(resolveKeyToken("ArrowRight")?.id).toBe("right");
    expect(resolveKeyToken("+")?.id).toBe("add");
    expect(resolveKeyToken("plus")?.id).toBe("add");
    expect(resolveKeyToken("-")?.id).toBe("sub");
    expect(resolveKeyToken("*")?.id).toBe("mul");
    expect(resolveKeyToken("times")?.id).toBe("mul");
    expect(resolveKeyToken("/")?.id).toBe("div");
    expect(resolveKeyToken("^")?.id).toBe("pow");
    expect(resolveKeyToken("x^2")?.id).toBe("sq");
    expect(resolveKeyToken("->")?.id).toBe("arrow");
    expect(resolveKeyToken("sto")?.id).toBe("arrow");
    expect(resolveKeyToken("(-)")?.id).toBe("neg");
    expect(resolveKeyToken("ee")?.id).toBe("exp");

    // Alpha labels (A..Z, SPACE)
    expect(resolveKeyToken("A")?.id).toBe("xtt");
    expect(resolveKeyToken("b")?.id).toBe("log");
    expect(resolveKeyToken("m")?.id).toBe("k7");
    expect(resolveKeyToken("Z")?.id).toBe("k0");
    expect(resolveKeyToken("space")?.id).toBe("dot");
  });

  it("returns null for empty or unknown tokens", () => {
    expect(resolveKeyToken("")).toBeNull();
    expect(resolveKeyToken("   ")).toBeNull();
    expect(resolveKeyToken("F7")).toBeNull();
    expect(resolveKeyToken("NONEXISTENT")).toBeNull();
    expect(resolveKeyToken("10")).toBeNull();
  });
});

describe("expandTypeText (macros.ts)", () => {
  it("expands digits, arithmetic operators, and unicode operator glyphs into taps", () => {
    const steps = expandTypeText("12+3−4*5×6/7÷8.9(0),^");
    expect(steps.every((s) => s.kind === "tap" && s.holdMs === DEFAULT_TAP_HOLD_MS)).toBe(true);
    const ids = steps.map((s) => (s.kind === "tap" ? s.key.id : ""));
    expect(ids).toEqual([
      "k1",
      "k2",
      "add",
      "k3",
      "sub",
      "k4",
      "mul",
      "k5",
      "mul",
      "k6",
      "div",
      "k7",
      "div",
      "k8",
      "dot",
      "k9",
      "lparen",
      "k0",
      "rparen",
      "comma",
      "pow",
    ]);
  });

  it("expands uppercase and lowercase letters via ALPHA and special symbols via SHIFT/ALPHA", () => {
    const letterSteps = expandTypeText("AbZ");
    expect(letterSteps.map((s) => (s.kind === "tap" ? s.key.id : ""))).toEqual([
      "alpha",
      "xtt", // A
      "alpha",
      "log", // B
      "alpha",
      "k0", // Z
    ]);

    const specialSteps = expandTypeText('= "[]{}\n');
    expect(specialSteps.map((s) => (s.kind === "tap" ? s.key.id : ""))).toEqual([
      "shift",
      "dot", // =
      "alpha",
      "dot", // space
      "alpha",
      "exp", // "
      "shift",
      "add", // [
      "shift",
      "sub", // ]
      "shift",
      "mul", // {
      "shift",
      "div", // }
      "exe", // \n
    ]);

    // Unsupported characters are skipped by expandTypeText
    const skipped = expandTypeText("1@2");
    expect(skipped.map((s) => (s.kind === "tap" ? s.key.id : ""))).toEqual(["k1", "k2"]);
  });
});

describe("parseMacroScript & formatMacroScript (macros.ts)", () => {
  it("parses valid scripts with tap, hold, down, up, wait, type, units, and comments", () => {
    const script = [
      "# Full-line comment",
      "",
      "tap MENU # inline comment",
      "tap 1 120ms",
      "tap enter 0.2s",
      "hold UP 500ms",
      "hold down 1.5s",
      "down SHIFT",
      "up SHIFT",
      "wait 250",
      "wait 300ms",
      "wait 2.5s",
      "wait 999999ms", // clamped to MAX_WAIT_MS (60000)
      'type "12*A\\n\\"[]"', // escaped newline & quote
      'type "1+2" # trailing comment after quoted string',
    ].join("\r\n");

    const { steps, errors } = parseMacroScript(script);
    expect(errors).toEqual([]);

    expect(steps[0]).toEqual({
      kind: "tap",
      key: keyById("menu"),
      holdMs: DEFAULT_TAP_HOLD_MS,
      gapMs: DEFAULT_TAP_GAP_MS,
    });
    expect(steps[1]).toEqual({
      kind: "tap",
      key: keyById("k1"),
      holdMs: 120,
      gapMs: DEFAULT_TAP_GAP_MS,
    });
    expect(steps[2]).toEqual({
      kind: "tap",
      key: keyById("exe"),
      holdMs: 200,
      gapMs: DEFAULT_TAP_GAP_MS,
    });
    expect(steps[3]).toEqual({
      kind: "hold",
      key: keyById("up"),
      holdMs: 500,
      gapMs: DEFAULT_HOLD_GAP_MS,
    });
    expect(steps[4]).toEqual({
      kind: "hold",
      key: keyById("down"),
      holdMs: 1500,
      gapMs: DEFAULT_HOLD_GAP_MS,
    });
    expect(steps[5]).toEqual({ kind: "down", key: keyById("shift") });
    expect(steps[6]).toEqual({ kind: "up", key: keyById("shift") });
    expect(steps[7]).toEqual({ kind: "wait", ms: 250 });
    expect(steps[8]).toEqual({ kind: "wait", ms: 300 });
    expect(steps[9]).toEqual({ kind: "wait", ms: 2500 });
    expect(steps[10]).toEqual({ kind: "wait", ms: 60_000 });

    // Remaining steps are from the two `type` commands
    const typedIds = steps.slice(11).map((s) => (s.kind === "tap" ? s.key.id : ""));
    expect(typedIds).toEqual([
      "k1",
      "k2",
      "mul",
      "alpha",
      "xtt", // A
      "exe", // \n
      "alpha",
      "exp", // \"
      "shift",
      "add", // [
      "shift",
      "sub", // ]
      "k1",
      "add",
      "k2",
    ]);
  });

  it("parses all built-in MACRO_PRESETS cleanly with zero errors", () => {
    expect(MACRO_PRESETS.length).toBeGreaterThan(0);
    for (const preset of MACRO_PRESETS) {
      const res = parseMacroScript(preset.script);
      expect(res.errors, `preset "${preset.id}" had parse errors`).toEqual([]);
      expect(res.steps.length, `preset "${preset.id}" had no steps`).toBeGreaterThan(0);
    }
  });

  it("reports accurate 1-based line numbers for syntax, key, duration, and type errors", () => {
    const badScript = [
      "tap MENU", // line 1: valid
      "bogus 123", // line 2: unknown command
      "tap", // line 3: missing arg
      "tap NOPE", // line 4: unknown key
      "tap 1 badtime", // line 5: invalid duration
      "hold UP", // line 6: missing duration
      "hold NOPE 100ms", // line 7: unknown key
      "hold UP -5ms", // line 8: invalid duration
      "down", // line 9: missing key
      "up NOPE", // line 10: unknown key
      "wait 100ms extra", // line 11: extra arg
      "wait forever", // line 12: invalid wait duration
      "type unquoted", // line 13: missing quotes
      'type "unterminated', // line 14: unterminated string
      'type "12" trailing', // line 15: unexpected trailing text
      'type "1@2$"', // line 16: unsupported characters
    ].join("\n");

    const { steps, errors } = parseMacroScript(badScript);
    expect(steps).toHaveLength(1);
    expect(errors.map((e) => e.line)).toEqual([
      2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16,
    ]);
    expect(errors[0]!.message).toContain('Unknown command "bogus"'); // line 2
    expect(errors[2]!.message).toContain('Unknown key "NOPE"'); // line 4
    expect(errors[11]!.message).toContain("Expected a quoted string"); // line 13
    expect(errors[12]!.message).toContain("Unterminated string literal"); // line 14
    expect(errors[13]!.message).toContain('Unexpected trailing text "trailing"'); // line 15
    expect(errors[14]!.message).toContain('"@", "$"'); // line 16
  });

  it("round-trips MacroStep[] cleanly through formatMacroScript -> parseMacroScript", () => {
    const original: MacroStep[] = [
      { kind: "tap", key: keyById("menu"), holdMs: DEFAULT_TAP_HOLD_MS, gapMs: DEFAULT_TAP_GAP_MS },
      { kind: "tap", key: keyById("k1"), holdMs: 140, gapMs: DEFAULT_TAP_GAP_MS },
      { kind: "tap", key: keyById("add"), holdMs: DEFAULT_TAP_HOLD_MS, gapMs: DEFAULT_TAP_GAP_MS },
      { kind: "tap", key: keyById("mul"), holdMs: DEFAULT_TAP_HOLD_MS, gapMs: DEFAULT_TAP_GAP_MS },
      { kind: "hold", key: keyById("up"), holdMs: 600, gapMs: DEFAULT_HOLD_GAP_MS },
      { kind: "wait", ms: 350 },
      { kind: "down", key: keyById("shift") },
      { kind: "tap", key: keyById("k7"), holdMs: DEFAULT_TAP_HOLD_MS, gapMs: DEFAULT_TAP_GAP_MS },
      { kind: "up", key: keyById("shift") },
    ];

    const formatted = formatMacroScript(original);
    expect(formatted).toBe(
      [
        "tap MENU",
        "tap 1 140ms",
        "tap +",
        "tap *",
        "hold UP 600ms",
        "wait 350ms",
        "down SHIFT",
        "tap 7",
        "up SHIFT",
      ].join("\n"),
    );

    const reparsed = parseMacroScript(formatted);
    expect(reparsed.errors).toEqual([]);
    expect(reparsed.steps).toEqual(original);
  });
});

describe("eventsToMacroScript (macros.ts)", () => {
  const ev = (id: string, pressed: boolean, timeMs: number): RecordedKeyEvent => {
    const k = keyById(id);
    return { row: k.row, col: k.col, pressed, timeMs };
  };

  it("merges non-overlapping press+release into tap or hold and emits idle wait gaps", () => {
    const events: RecordedKeyEvent[] = [
      // Short press (80ms < 350ms) -> tap MENU
      ev("menu", true, 100),
      ev("menu", false, 180),
      // Short gap (100ms < 200ms) -> no wait; long press (450ms >= 350ms) -> hold UP 450ms
      ev("up", true, 280),
      ev("up", false, 730),
      // Idle gap (320ms >= 200ms) -> wait 320ms; short press -> tap 1
      ev("k1", true, 1050),
      ev("k1", false, 1110),
    ];

    expect(eventsToMacroScript(events)).toBe(
      ["tap MENU", "hold UP 450ms", "wait 320ms", "tap 1"].join("\n"),
    );
  });

  it("emits down/up with chord waits for overlapping key combinations", () => {
    const events: RecordedKeyEvent[] = [
      ev("shift", true, 0),
      // 60ms >= 40ms chord wait threshold
      ev("k7", true, 60),
      // 20ms < 40ms chord wait threshold -> no wait
      ev("k7", false, 80),
      // 50ms >= 40ms chord wait threshold
      ev("shift", false, 130),
    ];

    expect(eventsToMacroScript(events)).toBe(
      ["down SHIFT", "wait 60ms", "down 7", "up 7", "wait 50ms", "up SHIFT"].join("\n"),
    );
  });

  it("releases dangling held keys, sorts out-of-order events, and ignores invalid coords & duplicate presses", () => {
    const events: RecordedKeyEvent[] = [
      // Invalid hardware coordinate ignored
      { row: 99, col: 99, pressed: true, timeMs: 10 },
      // Out-of-order events sorted by timestamp
      ev("k2", true, 200),
      // Duplicate press while shift is already held is deduplicated
      ev("shift", true, 120),
      ev("shift", true, 100),
      // Neither SHIFT nor 2 is released -> dangling keys get auto-released at end
    ];

    const script = eventsToMacroScript(events);
    expect(script).toBe(["down SHIFT", "wait 100ms", "down 2", "up SHIFT", "up 2"].join("\n"));

    // Generated script is always valid DSL
    const parsed = parseMacroScript(script);
    expect(parsed.errors).toEqual([]);
  });

  it("derives recorded wait/hold durations from exact emulator cycles when available", () => {
    const hz = DEFAULT_CPU_HZ;
    const events: RecordedKeyEvent[] = [
      // Wall-clock timeMs is intentionally bogus (e.g. 4x speed), while cycles are exact!
      { row: keyById("menu").row, col: keyById("menu").col, pressed: true, timeMs: 0, cycles: 1_000_000 },
      {
        row: keyById("menu").row,
        col: keyById("menu").col,
        pressed: false,
        timeMs: 10,
        cycles: 1_000_000 + msToCycles(80, hz),
      },
      {
        row: keyById("up").row,
        col: keyById("up").col,
        pressed: true,
        timeMs: 20,
        cycles: 1_000_000 + msToCycles(380, hz),
      },
      {
        row: keyById("up").row,
        col: keyById("up").col,
        pressed: false,
        timeMs: 30,
        cycles: 1_000_000 + msToCycles(880, hz),
      },
    ];

    expect(eventsToMacroScript(events, hz)).toBe(["tap MENU", "wait 300ms", "hold UP 500ms"].join("\n"));
  });
});

describe("cycle-stamped macro DSL & MacroRunner determinism", () => {
  it("parses and round-trips explicit cycle durations (cyc / c / cycles)", () => {
    const script = ["tap MENU 2000000cyc", "wait 500000c", "hold UP 10000000cycles"].join("\n");
    const { steps, errors } = parseMacroScript(script);
    expect(errors).toEqual([]);
    expect(steps[0]).toMatchObject({ kind: "tap", key: keyById("menu"), holdCycles: 2_000_000 });
    expect(steps[1]).toMatchObject({ kind: "wait", cycles: 500_000 });
    expect(steps[2]).toMatchObject({ kind: "hold", key: keyById("up"), holdCycles: 10_000_000 });

    const formatted = formatMacroScript(steps);
    expect(formatted).toBe(["tap MENU 2000000cyc", "wait 500000cyc", "hold UP 10000000cyc"].join("\n"));
    expect(parseMacroScript(formatted).steps).toEqual(steps);
  });

  it("fires every key event on the exact same CPU cycle regardless of frame chunk size or speed mode", () => {
    const { steps, errors } = parseMacroScript(
      ["tap MENU", "wait 250000cyc", "down SHIFT", "wait 50ms", "tap 7 100000cyc", "up SHIFT"].join("\n"),
    );
    expect(errors).toEqual([]);
    const compiled = compileMacroEvents(steps, DEFAULT_CPU_HZ, 1);

    const runWithBudgets = (budgets: number[]) => {
      const runner = new MacroRunner(compiled, steps.length, false, 100_000);
      let cycle = 0;
      const log: string[] = [];
      let i = 0;
      while (!runner.isFinished()) {
        const budget = budgets[i % budgets.length]!;
        i++;
        runner.advance(
          budget,
          (c) => {
            cycle += c;
            return c;
          },
          (row, col, pressed) => {
            log.push(`@${cycle}:${pressed ? "D" : "U"}:${row},${col}`);
          },
          () => {
            log.push(`@${cycle}:CLEAR`);
          },
        );
      }
      return log;
    };

    const at1x = runWithBudgets([491_520]); // 1x 60fps
    const at2x = runWithBudgets([983_040]); // 2x
    const at4x = runWithBudgets([1_966_080]); // 4x
    const atMax = runWithBudgets([15_000_000]); // huge max-speed chunks
    const jittery = runWithBudgets([1, 17, 4096, 123_456, 7, 999_999]);

    expect(at1x.length).toBeGreaterThan(4);
    expect(at2x).toEqual(at1x);
    expect(at4x).toEqual(at1x);
    expect(atMax).toEqual(at1x);
    expect(jittery).toEqual(at1x);
  });
});
