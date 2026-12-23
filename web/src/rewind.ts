/**
 * Rolling in-memory savestate ring buffer for Time-Travel / Rewind and
 * Debugger Step-Back. Pure and dependency-free so it can run inside the
 * emulator Web Worker and be unit-tested in isolation.
 */

export interface RewindEntry {
  readonly id: number;
  readonly state: Uint8Array;
  readonly cycles: number;
  readonly timestampMs: number;
  readonly label: string;
}

export interface RewindEntryMeta {
  readonly id: number;
  readonly index: number;
  readonly cycles: number;
  readonly timestampMs: number;
  readonly label: string;
  readonly bytes: number;
}

export interface RewindStatus {
  readonly count: number;
  readonly capacity: number;
  readonly totalBytes: number;
  readonly entries: RewindEntryMeta[];
}

export class RewindBuffer {
  private readonly maxCapacity: number;
  private entries: RewindEntry[] = [];
  private totalBytes = 0;
  private nextId = 0;

  constructor(capacity = 60) {
    this.maxCapacity = Math.max(1, Math.floor(capacity));
  }

  /**
   * Appends a snapshot, evicting the oldest entry if the buffer is at capacity.
   *
   * When `force` is false (default) and the newest entry has identical `cycles`,
   * the duplicate idle snapshot is skipped and the existing newest entry is returned.
   */
  push(
    state: Uint8Array,
    cycles: number,
    label = "auto",
    timestampMs = Date.now(),
    force = false,
  ): RewindEntry {
    if (!force && this.entries.length > 0) {
      const top = this.entries[this.entries.length - 1]!;
      if (top.cycles === cycles) {
        return top;
      }
    }

    while (this.entries.length >= this.maxCapacity) {
      const evicted = this.entries.shift();
      if (evicted) {
        this.totalBytes -= evicted.state.byteLength;
      }
    }

    const copy = state.slice();
    const entry: RewindEntry = {
      id: ++this.nextId,
      state: copy,
      cycles,
      timestampMs,
      label,
    };
    this.entries.push(entry);
    this.totalBytes += copy.byteLength;
    return entry;
  }

  /**
   * Removes and returns the newest snapshot, or `null` if the buffer is empty.
   */
  pop(): RewindEntry | null {
    const entry = this.entries.pop();
    if (!entry) return null;
    this.totalBytes -= entry.state.byteLength;
    return entry;
  }

  /**
   * Pops `steps` entries from the newest end and returns the last popped entry
   * as the restored target, keeping all earlier history prior to it.
   *
   * If `steps` exceeds the current buffer size, clamps to the oldest entry
   * (leaving the buffer empty and returning that oldest entry).
   */
  rewindBy(steps: number): RewindEntry | null {
    if (this.entries.length === 0) return null;
    const count = Math.floor(steps);
    if (count <= 0) return null;

    const popCount = Math.min(count, this.entries.length);
    let target: RewindEntry | null = null;
    for (let i = 0; i < popCount; i++) {
      target = this.pop();
    }
    return target;
  }

  /**
   * Jumps to the snapshot at `index` (`0` = oldest, `count - 1` = newest).
   *
   * Truncates all entries strictly after `index` (keeping `0..index` inclusive)
   * and returns `entries[index]`. Keeping `entries[index]` as the new head lets
   * timeline scrubbers display the active position and rewind further back to
   * `index - 1` on subsequent jumps or steps.
   */
  jumpTo(index: number): RewindEntry | null {
    if (!Number.isInteger(index) || index < 0 || index >= this.entries.length) {
      return null;
    }

    while (this.entries.length > index + 1) {
      const removed = this.entries.pop();
      if (removed) {
        this.totalBytes -= removed.state.byteLength;
      }
    }

    return this.entries[index] ?? null;
  }

  /**
   * Returns the newest entry without removing it, or `null` if empty.
   */
  peekLatest(): RewindEntry | null {
    return this.entries.length > 0 ? this.entries[this.entries.length - 1]! : null;
  }

  clear(): void {
    this.entries = [];
    this.totalBytes = 0;
  }

  size(): number {
    return this.entries.length;
  }

  capacity(): number {
    return this.maxCapacity;
  }

  status(): RewindStatus {
    return {
      count: this.entries.length,
      capacity: this.maxCapacity,
      totalBytes: this.totalBytes,
      entries: this.entries.map((e, index) => ({
        id: e.id,
        index,
        cycles: e.cycles,
        timestampMs: e.timestampMs,
        label: e.label,
        bytes: e.state.byteLength,
      })),
    };
  }
}
