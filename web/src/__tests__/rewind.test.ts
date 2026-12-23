import { describe, expect, it } from "vitest";
import {
  DEFAULT_DISPLAY_HISTORY_SIZE,
  DisplayChangeTracker,
  RewindBuffer,
  hashFramebuffer,
} from "../rewind";

function makeState(fill: number, length = 16): Uint8Array {
  const buf = new Uint8Array(length);
  buf.fill(fill & 0xff);
  return buf;
}

describe("RewindBuffer (rewind.ts)", () => {
  it("clamps capacity to at least 1 and floors fractional values", () => {
    expect(new RewindBuffer().capacity()).toBe(60);
    expect(new RewindBuffer(12.9).capacity()).toBe(12);
    expect(new RewindBuffer(0).capacity()).toBe(1);
    expect(new RewindBuffer(-10).capacity()).toBe(1);
  });

  it("defensively copies pushed Uint8Array snapshots", () => {
    const rb = new RewindBuffer(5);
    const src = new Uint8Array([1, 2, 3, 4]);
    const entry = rb.push(src, 100, "manual", 1000);

    // Mutate caller's source buffer after push
    src.fill(0xff);

    expect(entry.state).toEqual(new Uint8Array([1, 2, 3, 4]));
    expect(rb.peekLatest()?.state).toEqual(new Uint8Array([1, 2, 3, 4]));
  });

  it("skips duplicate cycle snapshots unless force is true", () => {
    const rb = new RewindBuffer(5);
    const first = rb.push(makeState(0xaa, 8), 500, "auto", 1000);
    const skipped = rb.push(makeState(0xbb, 16), 500, "idle", 1500);

    expect(skipped).toBe(first);
    expect(rb.size()).toBe(1);
    expect(rb.status().totalBytes).toBe(8);
    expect(rb.peekLatest()?.label).toBe("auto");

    // With force = true, identical cycles still appends a new entry
    const forced = rb.push(makeState(0xcc, 12), 500, "forced", 2000, true);
    expect(forced).not.toBe(first);
    expect(forced.id).toBe(first.id + 1);
    expect(rb.size()).toBe(2);
    expect(rb.status().totalBytes).toBe(20);
  });

  it("evicts oldest entries when capacity is exceeded and tracks totalBytes accurately", () => {
    const rb = new RewindBuffer(3);
    rb.push(makeState(1, 10), 100, "s1", 1000);
    rb.push(makeState(2, 20), 200, "s2", 2000);
    rb.push(makeState(3, 30), 300, "s3", 3000);
    expect(rb.size()).toBe(3);
    expect(rb.status().totalBytes).toBe(60);

    // Pushing 4th evicts s1 (10 bytes)
    rb.push(makeState(4, 40), 400, "s4", 4000);
    expect(rb.size()).toBe(3);
    expect(rb.status().totalBytes).toBe(90);
    expect(rb.status().entries.map((e) => e.label)).toEqual(["s2", "s3", "s4"]);
    expect(rb.status().entries.map((e) => e.index)).toEqual([0, 1, 2]);
  });

  it("supports pop(), peekLatest(), and clear()", () => {
    const rb = new RewindBuffer(4);
    expect(rb.peekLatest()).toBeNull();
    expect(rb.pop()).toBeNull();

    const e1 = rb.push(makeState(1, 8), 10, "a", 100);
    const e2 = rb.push(makeState(2, 12), 20, "b", 200);

    expect(rb.peekLatest()).toBe(e2);
    expect(rb.size()).toBe(2);

    expect(rb.pop()).toBe(e2);
    expect(rb.size()).toBe(1);
    expect(rb.status().totalBytes).toBe(8);
    expect(rb.peekLatest()).toBe(e1);

    rb.clear();
    expect(rb.size()).toBe(0);
    expect(rb.peekLatest()).toBeNull();
    expect(rb.status()).toEqual({
      count: 0,
      capacity: 4,
      totalBytes: 0,
      entries: [],
    });

    // Subsequent pushes continue with monotonically increasing IDs
    const e3 = rb.push(makeState(3, 4), 30, "c", 300);
    expect(e3.id).toBeGreaterThan(e2.id);
  });

  it("supports rewindBy(steps) including non-positive inputs and clamping to oldest", () => {
    const rb = new RewindBuffer(5);
    expect(rb.rewindBy(1)).toBeNull();

    const e0 = rb.push(makeState(0, 10), 100, "e0", 1000);
    const e1 = rb.push(makeState(1, 10), 200, "e1", 2000);
    const e2 = rb.push(makeState(2, 10), 300, "e2", 3000);
    rb.push(makeState(3, 10), 400, "e3", 4000);

    expect(rb.rewindBy(0)).toBeNull();
    expect(rb.rewindBy(-2)).toBeNull();
    expect(rb.size()).toBe(4);

    // Rewind 2 steps: pops e3 then e2, returning e2 and keeping [e0, e1]
    expect(rb.rewindBy(2.7)).toBe(e2);
    expect(rb.size()).toBe(2);
    expect(rb.peekLatest()).toBe(e1);
    expect(rb.status().totalBytes).toBe(20);

    // Rewind past available entries: clamps to oldest e0 and empties buffer
    expect(rb.rewindBy(10)).toBe(e0);
    expect(rb.size()).toBe(0);
    expect(rb.status().totalBytes).toBe(0);
  });

  it("supports jumpTo(index) truncation semantics and rejects invalid indices", () => {
    const rb = new RewindBuffer(5);
    const e0 = rb.push(makeState(0, 10), 100, "e0", 1000);
    const e1 = rb.push(makeState(1, 20), 200, "e1", 2000);
    rb.push(makeState(2, 30), 300, "e2", 3000);
    rb.push(makeState(3, 40), 400, "e3", 4000);

    expect(rb.jumpTo(-1)).toBeNull();
    expect(rb.jumpTo(4)).toBeNull();
    expect(rb.jumpTo(1.5)).toBeNull();
    expect(rb.jumpTo(Number.NaN)).toBeNull();
    expect(rb.size()).toBe(4);

    // Jump to index 1: keeps [e0, e1] inclusive and truncates e2, e3
    const target = rb.jumpTo(1);
    expect(target).toBe(e1);
    expect(rb.size()).toBe(2);
    expect(rb.peekLatest()).toBe(e1);
    expect(rb.status()).toEqual({
      count: 2,
      capacity: 5,
      totalBytes: 30,
      entries: [
        { id: e0.id, index: 0, cycles: 100, timestampMs: 1000, label: "e0", bytes: 10 },
        { id: e1.id, index: 1, cycles: 200, timestampMs: 2000, label: "e1", bytes: 20 },
      ],
    });

    // Can jump further back to index 0
    expect(rb.jumpTo(0)).toBe(e0);
    expect(rb.size()).toBe(1);
    expect(rb.status().totalBytes).toBe(10);
  });
});

function makeFb(seed: number, size = 1024): Uint8Array {
  const fb = new Uint8Array(size);
  for (let i = 0; i < size; i++) {
    fb[i] = (seed * 31 + i) & 0xff;
  }
  return fb;
}

describe("hashFramebuffer & DisplayChangeTracker (rewind.ts)", () => {
  it("produces deterministic unsigned 32-bit FNV-1a hashes sensitive to single-bit edits", () => {
    const empty = new Uint8Array(0);
    expect(hashFramebuffer(empty)).toBe(0x811c9dc5);

    const a = makeFb(1);
    const aCopy = a.slice();
    const b = a.slice();
    b[512] ^= 0x01;

    const hA = hashFramebuffer(a);
    expect(hA).toBe(hashFramebuffer(aCopy));
    expect(hA).toBeGreaterThanOrEqual(0);
    expect(hA).toBeLessThanOrEqual(0xffffffff);
    expect(hashFramebuffer(b)).not.toBe(hA);
  });

  it("clamps window size to at least 1 and defaults to 4", () => {
    expect(new DisplayChangeTracker().capacity()).toBe(DEFAULT_DISPLAY_HISTORY_SIZE);
    expect(new DisplayChangeTracker().capacity()).toBe(4);
    expect(new DisplayChangeTracker(2.8).capacity()).toBe(2);
    expect(new DisplayChangeTracker(0).capacity()).toBe(1);
    expect(new DisplayChangeTracker(-5).capacity()).toBe(1);
  });

  it("suppresses static screens and 2-frame blinking cursors (A <-> B) including uneven duty cycles", () => {
    const tracker = new DisplayChangeTracker();
    const cursorOn = makeFb(10);
    const cursorOff = cursorOn.slice();
    cursorOff[128] ^= 0xff; // toggle one cursor glyph cell

    // Seed with initial screen (e.g. right after keypress/boot)
    tracker.reset(cursorOn);
    expect(tracker.size()).toBe(1);

    // Repeating cursor-on is not novel
    expect(tracker.observe(cursorOn)).toBe(false);
    expect(tracker.observe(cursorOn)).toBe(false);

    // First blink-off warms the window
    expect(tracker.observe(cursorOff)).toBe(true);
    expect(tracker.size()).toBe(2);

    // Ongoing cursor blinking (even with uneven repeat counts) is never novel
    for (let i = 0; i < 20; i++) {
      expect(tracker.observe(cursorOn)).toBe(false);
      expect(tracker.observe(cursorOn)).toBe(false);
      expect(tracker.observe(cursorOn)).toBe(false);
      expect(tracker.observe(cursorOff)).toBe(false);
    }
  });

  it("suppresses static 3-frame and 4-frame grayscale flicker loops", () => {
    const tracker = new DisplayChangeTracker(4);
    const frames = [makeFb(1), makeFb(2), makeFb(3), makeFb(4)];

    // Initial 4-frame grayscale plane warm-up
    for (const f of frames) {
      expect(tracker.observe(f)).toBe(true);
    }
    expect(tracker.size()).toBe(4);

    // Repeating A -> B -> C -> D -> A forever produces zero novel events
    for (let cycle = 0; cycle < 10; cycle++) {
      for (const f of frames) {
        expect(tracker.observe(f)).toBe(false);
      }
    }

    // Also works for 3-frame flicker after a reset
    tracker.reset(frames[0]);
    expect(tracker.observe(frames[1]!)).toBe(true);
    expect(tracker.observe(frames[2]!)).toBe(true);
    for (let cycle = 0; cycle < 10; cycle++) {
      expect(tracker.observe(frames[0]!)).toBe(false);
      expect(tracker.observe(frames[1]!)).toBe(false);
      expect(tracker.observe(frames[2]!)).toBe(false);
    }
  });

  it("detects genuine animations and scrolling progress even after a static blink phase", () => {
    const tracker = new DisplayChangeTracker(4);
    const idleA = makeFb(1);
    const idleB = makeFb(2);
    tracker.reset(idleA);
    expect(tracker.observe(idleB)).toBe(true);
    expect(tracker.observe(idleA)).toBe(false);

    // Animation / graph plotting / game frames produce distinct hashes every step
    for (let step = 3; step <= 20; step++) {
      expect(tracker.observe(makeFb(step))).toBe(true);
    }
    expect(tracker.size()).toBe(4);

    // Returning to an old frame evicted from the 4-frame window counts as novel again
    expect(tracker.observe(idleA)).toBe(true);
  });

  it("resets history cleanly with or without a seed framebuffer", () => {
    const tracker = new DisplayChangeTracker(4);
    const f1 = makeFb(42);
    const f2 = makeFb(43);

    expect(tracker.observe(f1)).toBe(true);
    expect(tracker.observe(f1)).toBe(false);

    // Reset without seed clears history completely
    tracker.reset();
    expect(tracker.size()).toBe(0);
    expect(tracker.observe(f1)).toBe(true);

    // Reset with seed marks that screen as already known and forgets older ones
    tracker.observe(f2);
    tracker.reset(f1);
    expect(tracker.size()).toBe(1);
    expect(tracker.observe(f1)).toBe(false);
    expect(tracker.observe(f2)).toBe(true);
  });
});
