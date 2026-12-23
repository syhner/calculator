import { describe, expect, it } from "vitest";
import { RewindBuffer } from "../rewind";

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
