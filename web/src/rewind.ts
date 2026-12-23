/**
 * Rolling in-memory savestate ring buffer and display-change oscillation filter
 * for History / Undo / Time-Travel Rewind and Debugger Step-Back. Pure and
 * dependency-free so it can run inside the emulator Web Worker and be
 * unit-tested in isolation.
 */

export const DEFAULT_DISPLAY_HISTORY_SIZE = 4;

/**
 * Fast, deterministic 32-bit FNV-1a hash of a framebuffer byte slice.
 */
export function hashFramebuffer(framebuffer: Uint8Array): number {
  let hash = 0x811c9dc5;
  for (let i = 0; i < framebuffer.length; i++) {
    hash ^= framebuffer[i]!;
    hash = Math.imul(hash, 0x01000193);
  }
  return hash >>> 0;
}

/**
 * Tracks a small LRU window of recently seen framebuffer hashes to distinguish
 * genuine visual progress (animations, games, scrolling, graph renders) from
 * static screens, 2-frame blinking cursors (`A <-> B`), and 3-4 frame static
 * grayscale flicker (`A -> B -> C -> D -> A`).
 */
export class DisplayChangeTracker {
  private readonly windowSize: number;
  private recent: number[] = [];

  constructor(windowSize = DEFAULT_DISPLAY_HISTORY_SIZE) {
    this.windowSize = Math.max(1, Math.floor(windowSize));
  }

  /**
   * Clears history and optionally seeds the window with the current framebuffer
   * (e.g. after load, rewind, or keypress checkpoint) so that screen is treated
   * as already known.
   */
  reset(initialFramebuffer?: Uint8Array): void {
    this.recent = [];
    if (initialFramebuffer !== undefined) {
      this.recent.push(hashFramebuffer(initialFramebuffer));
    }
  }

  /**
   * Observes a framebuffer and returns `true` iff its hash was NOT present in
   * the recent-hash window.
   */
  observe(framebuffer: Uint8Array): boolean {
    return this.observeHash(hashFramebuffer(framebuffer));
  }

  /**
   * Observes a precomputed 32-bit hash and updates the LRU window.
   * Returns `true` iff `hash` was not already in the recent window.
   */
  observeHash(hash: number): boolean {
    const normalized = hash >>> 0;
    const idx = this.recent.indexOf(normalized);
    if (idx !== -1) {
      if (idx !== this.recent.length - 1) {
        this.recent.splice(idx, 1);
        this.recent.push(normalized);
      }
      return false;
    }

    if (this.recent.length >= this.windowSize) {
      this.recent.shift();
    }
    this.recent.push(normalized);
    return true;
  }

  size(): number {
    return this.recent.length;
  }

  capacity(): number {
    return this.windowSize;
  }
}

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
