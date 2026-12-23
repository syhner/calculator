/**
 * Pure-TypeScript ELF32 (SH big-endian + little-endian) and GNU ld `.map` / `nm` symbol parser.
 */

export type SymbolKind = "func" | "object" | "notype";

export interface SymbolEntry {
  name: string;
  addr: number;
  size: number;
  kind: SymbolKind;
}

export interface ResolvedSymbol {
  name: string;
  addr: number;
  offset: number;
}

export type SymbolFileFormat = "elf32-be" | "elf32-le" | "map";

export interface ParseSymbolsResult {
  table: SymbolTable;
  format: SymbolFileFormat;
}

const DEFAULT_MAX_OFFSET = 0x10000;

const KIND_PRIORITY: Record<SymbolKind, number> = {
  func: 3,
  object: 2,
  notype: 1,
};

function isBetterPrimary(candidate: SymbolEntry, current: SymbolEntry): boolean {
  const cp = KIND_PRIORITY[candidate.kind];
  const curP = KIND_PRIORITY[current.kind];
  if (cp !== curP) return cp > curP;

  const candDot = candidate.name.startsWith(".");
  const curDot = current.name.startsWith(".");
  if (candDot !== curDot) return !candDot;

  if (candidate.size !== current.size) return candidate.size > current.size;
  return candidate.name.length < current.name.length;
}

export class SymbolTable {
  private readonly allEntries: SymbolEntry[];
  private readonly sortedByAddr: SymbolEntry[];
  private readonly exactMap: Map<number, SymbolEntry>;
  private readonly nameMap: Map<string, number>;
  private readonly lowerNameMap: Map<string, number>;

  constructor(entries: SymbolEntry[] = []) {
    const exact = new Map<number, SymbolEntry>();
    const nameMap = new Map<string, number>();
    const lowerNameMap = new Map<string, number>();
    const deduped: SymbolEntry[] = [];
    const seenPairs = new Set<string>();

    for (const raw of entries) {
      const name = raw.name.trim();
      if (!name) continue;
      const addr = raw.addr >>> 0;
      const size = raw.size >>> 0;
      const pairKey = `${addr}:${name}`;
      if (seenPairs.has(pairKey)) continue;
      seenPairs.add(pairKey);

      const entry: SymbolEntry = { name, addr, size, kind: raw.kind };
      deduped.push(entry);

      if (!nameMap.has(name)) {
        nameMap.set(name, addr);
      }
      const lower = name.toLowerCase();
      if (!lowerNameMap.has(lower)) {
        lowerNameMap.set(lower, addr);
      }

      const prev = exact.get(addr);
      if (!prev || isBetterPrimary(entry, prev)) {
        exact.set(addr, entry);
      }
    }

    const sortedByAddr = Array.from(exact.values()).sort((a, b) => a.addr - b.addr);

    this.allEntries = deduped;
    this.sortedByAddr = sortedByAddr;
    this.exactMap = exact;
    this.nameMap = nameMap;
    this.lowerNameMap = lowerNameMap;
  }

  public get size(): number {
    return this.allEntries.length;
  }

  public get isEmpty(): boolean {
    return this.allEntries.length === 0;
  }

  public resolveExact(addr: number): SymbolEntry | null {
    return this.exactMap.get(addr >>> 0) ?? null;
  }

  public resolveNearest(addr: number, maxOffset = DEFAULT_MAX_OFFSET): ResolvedSymbol | null {
    const target = addr >>> 0;
    const arr = this.sortedByAddr;
    if (arr.length === 0) return null;

    let lo = 0;
    let hi = arr.length - 1;
    let best = -1;
    while (lo <= hi) {
      const mid = (lo + hi) >>> 1;
      const midAddr = arr[mid].addr;
      if (midAddr === target) {
        return { name: arr[mid].name, addr: midAddr, offset: 0 };
      }
      if (midAddr < target) {
        best = mid;
        lo = mid + 1;
      } else {
        hi = mid - 1;
      }
    }

    if (best < 0) return null;
    const sym = arr[best];
    const offset = (target - sym.addr) >>> 0;
    if (sym.size > 0) {
      if (offset >= sym.size) return null;
    } else if (offset > maxOffset) {
      return null;
    }
    return { name: sym.name, addr: sym.addr, offset };
  }

  public formatAddr(addr: number, maxOffset = DEFAULT_MAX_OFFSET): string | null {
    const res = this.resolveNearest(addr, maxOffset);
    if (!res) return null;
    if (res.offset === 0) return res.name;
    return `${res.name}+0x${res.offset.toString(16).toUpperCase()}`;
  }

  public lookupByName(name: string): number | null {
    const trimmed = name.trim();
    if (!trimmed) return null;
    const exact = this.nameMap.get(trimmed);
    if (exact !== undefined) return exact;
    const lower = this.lowerNameMap.get(trimmed.toLowerCase());
    return lower !== undefined ? lower : null;
  }

  public search(query: string, limit = 25): SymbolEntry[] {
    if (limit <= 0 || this.allEntries.length === 0) return [];
    const q = query.trim().toLowerCase();
    if (!q) {
      // Prefer functions first when listing defaults.
      return this.allEntries
        .slice()
        .sort((a, b) => KIND_PRIORITY[b.kind] - KIND_PRIORITY[a.kind] || a.addr - b.addr)
        .slice(0, limit);
    }

    const exact: SymbolEntry[] = [];
    const prefix: SymbolEntry[] = [];
    const substr: SymbolEntry[] = [];
    for (const sym of this.allEntries) {
      const lower = sym.name.toLowerCase();
      if (lower === q) {
        exact.push(sym);
      } else if (lower.startsWith(q)) {
        prefix.push(sym);
      } else if (lower.includes(q)) {
        substr.push(sym);
      }
    }

    const combined = [...exact, ...prefix, ...substr];
    return combined.slice(0, limit);
  }
}

export function isElfBytes(bytes: Uint8Array): boolean {
  return (
    bytes.length >= 4 &&
    bytes[0] === 0x7f &&
    bytes[1] === 0x45 &&
    bytes[2] === 0x4c &&
    bytes[3] === 0x46
  );
}

const SHT_SYMTAB = 2;
const SHT_STRTAB = 3;
const SHT_DYNSYM = 11;

const STT_NOTYPE = 0;
const STT_OBJECT = 1;
const STT_FUNC = 2;

const SHN_UNDEF = 0;

interface ElfSectionHeader {
  type: number;
  offset: number;
  size: number;
  link: number;
  entsize: number;
}

const utf8Decoder = new TextDecoder("utf-8", { fatal: false });

function readCString(bytes: Uint8Array, tableStart: number, tableSize: number, nameOff: number): string {
  if (nameOff >= tableSize) return "";
  const start = tableStart + nameOff;
  const endLimit = Math.min(bytes.length, tableStart + tableSize);
  let end = start;
  while (end < endLimit && bytes[end] !== 0) {
    end++;
  }
  if (end <= start) return "";
  return utf8Decoder.decode(bytes.subarray(start, end));
}

function extractElfSymtab(
  bytes: Uint8Array,
  view: DataView,
  le: boolean,
  sections: ElfSectionHeader[],
  symSec: ElfSectionHeader,
): SymbolEntry[] {
  const strSec = sections[symSec.link];
  if (!strSec || strSec.type !== SHT_STRTAB) return [];
  if (strSec.offset + strSec.size > bytes.length) return [];

  const entsize = symSec.entsize >= 16 ? symSec.entsize : 16;
  if (symSec.offset + symSec.size > bytes.length) return [];

  const count = Math.floor(symSec.size / entsize);
  const out: SymbolEntry[] = [];

  for (let i = 0; i < count; i++) {
    const off = symSec.offset + i * entsize;
    if (off + 16 > bytes.length) break;

    const stName = view.getUint32(off, le);
    const stValue = view.getUint32(off + 4, le);
    const stSize = view.getUint32(off + 8, le);
    const stInfo = bytes[off + 12];
    const stShndx = view.getUint16(off + 14, le);

    if (stName === 0 || stValue === 0 || stShndx === SHN_UNDEF) continue;

    const stType = stInfo & 0x0f;
    let kind: SymbolKind;
    if (stType === STT_FUNC) {
      kind = "func";
    } else if (stType === STT_OBJECT) {
      kind = "object";
    } else if (stType === STT_NOTYPE) {
      kind = "notype";
    } else {
      continue;
    }

    const name = readCString(bytes, strSec.offset, strSec.size, stName);
    if (!name || name.startsWith("$")) continue;

    out.push({
      name,
      addr: stValue >>> 0,
      size: stSize >>> 0,
      kind,
    });
  }

  return out;
}

export function parseElf32Symbols(bytes: Uint8Array): ParseSymbolsResult {
  if (!isElfBytes(bytes) || bytes.length < 52) {
    throw new Error("Invalid ELF header");
  }
  const eiClass = bytes[4];
  if (eiClass !== 1) {
    throw new Error(`Unsupported ELF class ${eiClass} (expected 32-bit ELFCLASS32)`);
  }
  const eiData = bytes[5];
  if (eiData !== 1 && eiData !== 2) {
    throw new Error(`Unsupported ELF endianness ${eiData}`);
  }
  const le = eiData === 1;
  const format: SymbolFileFormat = le ? "elf32-le" : "elf32-be";
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);

  const shoff = view.getUint32(32, le);
  const shentsize = view.getUint16(46, le);
  const shnum = view.getUint16(48, le);

  if (shoff === 0 || shnum === 0 || shentsize < 40) {
    throw new Error("ELF has no section header table");
  }
  if (shoff + shnum * shentsize > bytes.length) {
    throw new Error("ELF section header table is truncated");
  }

  const sections: ElfSectionHeader[] = [];
  for (let i = 0; i < shnum; i++) {
    const off = shoff + i * shentsize;
    sections.push({
      type: view.getUint32(off + 4, le),
      offset: view.getUint32(off + 16, le),
      size: view.getUint32(off + 20, le),
      link: view.getUint32(off + 24, le),
      entsize: view.getUint32(off + 36, le),
    });
  }

  const entries: SymbolEntry[] = [];
  for (const sec of sections) {
    if (sec.type === SHT_SYMTAB) {
      entries.push(...extractElfSymtab(bytes, view, le, sections, sec));
    }
  }
  if (entries.length === 0) {
    for (const sec of sections) {
      if (sec.type === SHT_DYNSYM) {
        entries.push(...extractElfSymtab(bytes, view, le, sections, sec));
      }
    }
  }

  return { table: new SymbolTable(entries), format };
}

const LINKER_KEYWORDS = new Set([
  "PROVIDE",
  "PROVIDE_HIDDEN",
  "LOAD",
  "ORIGIN",
  "LENGTH",
  "ASSERT",
  "FILL",
  "BYTE",
  "SHORT",
  "LONG",
  "QUAD",
  "ALIGN",
  "KEEP",
  "SORT",
  "CONSTRUCTORS",
  "*fill*",
  ".",
]);

// `00300000 T main` or `0x00300000 t helper`
const NM_LINE_RE = /^\s*(?:0x)?([0-9a-fA-F]{4,8})\s+([A-Za-z?])\s+([A-Za-z_.$@?][A-Za-z0-9_.$@?:]*)\s*$/;

// `0x00300000   PROVIDE (sym = ...)` or `0x00300000   sym = .`
const MAP_PROVIDE_RE =
  /^\s*0x([0-9a-fA-F]{4,8})\s+PROVIDE(?:_HIDDEN)?\s*\(\s*([A-Za-z_.$@?][A-Za-z0-9_.$@?:]*)\s*=/;

// `0x00300000                main` or `0x00300000 _bss_start = .`
const MAP_SYM_RE =
  /^\s*(?:0x)?([0-9a-fA-F]{4,8})\s+([A-Za-z_.$@?][A-Za-z0-9_.$@?:]*)(?:\s*=\s*.*)?\s*$/;

function nmKind(code: string): SymbolKind | null {
  switch (code) {
    case "T":
    case "t":
    case "W":
    case "w":
      return "func";
    case "D":
    case "d":
    case "B":
    case "b":
    case "R":
    case "r":
    case "G":
    case "g":
    case "S":
    case "s":
    case "C":
      return "object";
    case "U":
    case "u":
      return null;
    default:
      return "notype";
  }
}

export function parseMapSymbols(text: string): ParseSymbolsResult {
  const entries: SymbolEntry[] = [];
  const lines = text.split(/\r?\n/);

  for (const line of lines) {
    if (!line || line.length < 6) continue;

    const nmMatch = NM_LINE_RE.exec(line);
    if (nmMatch) {
      const addr = Number.parseInt(nmMatch[1], 16) >>> 0;
      const kind = nmKind(nmMatch[2]);
      const name = nmMatch[3];
      if (addr !== 0 && kind !== null && !LINKER_KEYWORDS.has(name)) {
        entries.push({ name, addr, size: 0, kind });
      }
      continue;
    }

    const provMatch = MAP_PROVIDE_RE.exec(line);
    if (provMatch) {
      const addr = Number.parseInt(provMatch[1], 16) >>> 0;
      const name = provMatch[2];
      if (addr !== 0 && !LINKER_KEYWORDS.has(name)) {
        entries.push({ name, addr, size: 0, kind: "notype" });
      }
      continue;
    }

    const mapMatch = MAP_SYM_RE.exec(line);
    if (mapMatch) {
      const addr = Number.parseInt(mapMatch[1], 16) >>> 0;
      const name = mapMatch[2];
      if (
        addr !== 0 &&
        !LINKER_KEYWORDS.has(name) &&
        !name.startsWith("0x") &&
        !name.startsWith("0X")
      ) {
        entries.push({ name, addr, size: 0, kind: "notype" });
      }
    }
  }

  return { table: new SymbolTable(entries), format: "map" };
}

export function parseSymbols(bytes: Uint8Array): ParseSymbolsResult {
  if (isElfBytes(bytes)) {
    return parseElf32Symbols(bytes);
  }
  const text = utf8Decoder.decode(bytes);
  return parseMapSymbols(text);
}
