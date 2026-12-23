import { describe, expect, it } from "vitest";
import {
  isElfBytes,
  parseElf32Symbols,
  parseMapSymbols,
  parseSymbols,
  SymbolTable,
} from "../symbols";

interface ElfSymSpec {
  name: string;
  value: number;
  size: number;
  type: number; // STT_NOTYPE=0, STT_OBJECT=1, STT_FUNC=2, STT_SECTION=3
  bind?: number; // STB_LOCAL=0, STB_GLOBAL=1
  shndx?: number; // 0 = SHN_UNDEF
}

const SHT_NULL = 0;
const SHT_SYMTAB = 2;
const SHT_STRTAB = 3;
const SHT_DYNSYM = 11;

const STT_NOTYPE = 0;
const STT_OBJECT = 1;
const STT_FUNC = 2;
const STT_SECTION = 3;

function buildElf32Fixture(
  symbols: ElfSymSpec[],
  options: { littleEndian?: boolean; sectionType?: number } = {},
): Uint8Array {
  const le = options.littleEndian ?? false;
  const symSectionType = options.sectionType ?? SHT_SYMTAB;
  const encoder = new TextEncoder();

  // Build .strtab starting with NUL byte
  const strChunks: Uint8Array[] = [new Uint8Array([0])];
  let strLen = 1;
  const nameOffsets: number[] = [];

  for (const sym of symbols) {
    if (!sym.name) {
      nameOffsets.push(0);
      continue;
    }
    nameOffsets.push(strLen);
    const encoded = encoder.encode(sym.name);
    const withNull = new Uint8Array(encoded.length + 1);
    withNull.set(encoded, 0);
    strChunks.push(withNull);
    strLen += withNull.length;
  }

  const strtab = new Uint8Array(strLen);
  let sp = 0;
  for (const c of strChunks) {
    strtab.set(c, sp);
    sp += c.length;
  }

  // Build .symtab (entry 0 is reserved STN_UNDEF)
  const symCount = symbols.length + 1;
  const symtab = new Uint8Array(symCount * 16);
  const symView = new DataView(symtab.buffer);
  for (let i = 0; i < symbols.length; i++) {
    const s = symbols[i];
    const off = (i + 1) * 16;
    const bind = s.bind ?? 1;
    const shndx = s.shndx ?? 1;
    symView.setUint32(off + 0, nameOffsets[i], le);
    symView.setUint32(off + 4, s.value >>> 0, le);
    symView.setUint32(off + 8, s.size >>> 0, le);
    symtab[off + 12] = ((bind & 0x0f) << 4) | (s.type & 0x0f);
    symtab[off + 13] = 0;
    symView.setUint16(off + 14, shndx, le);
  }

  const ehdrSize = 52;
  const strtabOff = ehdrSize;
  const symtabOff = (strtabOff + strtab.length + 3) & ~3;
  const shoff = (symtabOff + symtab.length + 3) & ~3;
  const shentsize = 40;
  const shnum = 3; // [0]=NULL, [1]=.strtab, [2]=.symtab/.dynsym
  const totalSize = shoff + shnum * shentsize;

  const buf = new Uint8Array(totalSize);
  const view = new DataView(buf.buffer);

  // ELF32 identification
  buf[0] = 0x7f;
  buf[1] = 0x45; // 'E'
  buf[2] = 0x4c; // 'L'
  buf[3] = 0x46; // 'F'
  buf[4] = 1; // ELFCLASS32
  buf[5] = le ? 1 : 2; // ELFDATA2LSB / ELFDATA2MSB
  buf[6] = 1; // EV_CURRENT

  view.setUint16(16, 2, le); // ET_EXEC
  view.setUint16(18, 42, le); // EM_SH (SuperH)
  view.setUint32(20, 1, le); // EV_CURRENT
  view.setUint32(32, shoff, le); // e_shoff
  view.setUint16(40, ehdrSize, le); // e_ehsize
  view.setUint16(46, shentsize, le); // e_shentsize
  view.setUint16(48, shnum, le); // e_shnum

  buf.set(strtab, strtabOff);
  buf.set(symtab, symtabOff);

  const writeSectionHeader = (
    index: number,
    type: number,
    offset: number,
    size: number,
    link: number,
    entsize: number,
  ) => {
    const off = shoff + index * shentsize;
    view.setUint32(off + 4, type, le);
    view.setUint32(off + 16, offset, le);
    view.setUint32(off + 20, size, le);
    view.setUint32(off + 24, link, le);
    view.setUint32(off + 36, entsize, le);
  };

  writeSectionHeader(0, SHT_NULL, 0, 0, 0, 0);
  writeSectionHeader(1, SHT_STRTAB, strtabOff, strtab.length, 0, 0);
  writeSectionHeader(2, symSectionType, symtabOff, symtab.length, 1, 16);

  return buf;
}

describe("GNU ld .map and nm symbol parsing (symbols.ts)", () => {
  it("parses GNU ld .map and nm lines, deduplicates entries, and ignores comments and linker noise", () => {
    const mapText = [
      "Archive member included to satisfy reference by file (symbol)",
      "",
      "Memory Configuration",
      "Name             Origin             Length             Attributes",
      "rom              0x00300000         0x00100000         xr",
      "",
      ".text           0x00300000      0x200",
      "                0x00300000                .Lentry",
      "00300000 T main",
      "                0x00300000                main",
      "                0x00300000                main",
      "0x00300040 t draw_frame",
      "                0x00300080                render_hud",
      "                0x08100000                _bss_start = .",
      "                0x08100200                PROVIDE (_bss_end = .)",
      "                0x08100300                PROVIDE_HIDDEN (secret_end = .)",
      "08100010 D g_palette",
      "08100020 B g_framebuffer",
      "00000000 U external_undef",
      "                0x00000000                zero_addr_sym",
      "                0x003000c0                PROVIDE",
      "                0x003000d0                *fill*",
      "                0x003000e0                0x10",
      "                0x003000f0                .",
      "# comment line",
      "short",
    ].join("\n");

    const { table, format } = parseMapSymbols(mapText);
    expect(format).toBe("map");
    expect(table.isEmpty).toBe(false);

    // Primary symbol at 0x00300000 should be func `main` (preferred over notype `.Lentry`)
    const atMain = table.resolveExact(0x00300000);
    expect(atMain).toEqual({ name: "main", addr: 0x00300000, size: 0, kind: "func" });

    // `main` duplicate at same addr should only appear once in table
    expect(table.search("main").filter((s) => s.name === "main")).toHaveLength(1);

    expect(table.resolveExact(0x00300040)).toEqual({
      name: "draw_frame",
      addr: 0x00300040,
      size: 0,
      kind: "func",
    });
    expect(table.resolveExact(0x00300080)?.name).toBe("render_hud");
    expect(table.resolveExact(0x08100000)?.name).toBe("_bss_start");
    expect(table.resolveExact(0x08100200)?.name).toBe("_bss_end");
    expect(table.resolveExact(0x08100300)?.name).toBe("secret_end");
    expect(table.resolveExact(0x08100010)?.kind).toBe("object");
    expect(table.resolveExact(0x08100020)?.kind).toBe("object");

    // Undefined, zero-address, and linker noise lines are skipped
    expect(table.lookupByName("external_undef")).toBeNull();
    expect(table.lookupByName("zero_addr_sym")).toBeNull();
    expect(table.lookupByName("PROVIDE")).toBeNull();
    expect(table.lookupByName("*fill*")).toBeNull();
    expect(table.lookupByName(".")).toBeNull();

    // Nearest offset resolution & formatting
    expect(table.formatAddr(0x00300054)).toBe("draw_frame+0x14");
    expect(table.formatAddr(0x00300000)).toBe("main");
  });

  it("auto-detects text map input in parseSymbols()", () => {
    const bytes = new TextEncoder().encode("00300100 T boot_entry\n");
    expect(isElfBytes(bytes)).toBe(false);
    const res = parseSymbols(bytes);
    expect(res.format).toBe("map");
    expect(res.table.lookupByName("boot_entry")).toBe(0x00300100);
  });
});

describe("ELF32 big-endian SH-4A binary parsing (symbols.ts)", () => {
  it("extracts STT_FUNC and STT_OBJECT symbols, resolves nearest offsets, and supports reverse lookup", () => {
    const elf = buildElf32Fixture(
      [
        { name: "_start", value: 0x00300000, size: 0, type: STT_NOTYPE },
        { name: "main", value: 0x00300000, size: 0x40, type: STT_FUNC },
        { name: "render_lcd", value: 0x00300040, size: 0x20, type: STT_FUNC },
        { name: "g_vram", value: 0x88001000, size: 0x400, type: STT_OBJECT },
        { name: "$d", value: 0x00300010, size: 0, type: STT_NOTYPE }, // mapping symbol ignored
        { name: "undef_sym", value: 0x00300100, size: 4, type: STT_FUNC, shndx: 0 }, // SHN_UNDEF ignored
        { name: ".text", value: 0x00300000, size: 0x100, type: STT_SECTION }, // STT_SECTION ignored
        { name: "null_addr", value: 0, size: 4, type: STT_OBJECT }, // value 0 ignored
      ],
      { littleEndian: false },
    );

    expect(isElfBytes(elf)).toBe(true);
    const { table, format } = parseSymbols(elf);
    expect(format).toBe("elf32-be");
    expect(table.size).toBe(4); // _start, main, render_lcd, g_vram

    // Primary at 0x00300000 prefers STT_FUNC `main` over STT_NOTYPE `_start`
    expect(table.resolveExact(0x00300000)).toEqual({
      name: "main",
      addr: 0x00300000,
      size: 0x40,
      kind: "func",
    });

    // Nearest offset resolution within symbol size
    expect(table.resolveNearest(0x00300014)).toEqual({
      name: "main",
      addr: 0x00300000,
      offset: 0x14,
    });
    expect(table.formatAddr(0x00300014)).toBe("main+0x14");
    expect(table.formatAddr(0x00300040)).toBe("render_lcd");

    // Offset at or beyond sym.size (0x00300040 + 0x20) should NOT resolve to render_lcd
    expect(table.resolveNearest(0x00300060)).toBeNull();
    expect(table.formatAddr(0x00300060)).toBeNull();

    // High-bit address (0x88001000, P1 cached RAM on SH-4A) handled as unsigned 32-bit
    expect(table.resolveExact(0x88001000)).toEqual({
      name: "g_vram",
      addr: 0x88001000,
      size: 0x400,
      kind: "object",
    });
    expect(table.formatAddr(0x88001120)).toBe("g_vram+0x120");

    // Reverse name-to-address lookup (exact, case-insensitive, trimmed, missing)
    expect(table.lookupByName("main")).toBe(0x00300000);
    expect(table.lookupByName("  MAIN  ")).toBe(0x00300000);
    expect(table.lookupByName("_start")).toBe(0x00300000);
    expect(table.lookupByName("g_vram")).toBe(0x88001000);
    expect(table.lookupByName("G_VRAM")).toBe(0x88001000);
    expect(table.lookupByName("nonexistent")).toBeNull();
    expect(table.lookupByName("   ")).toBeNull();

    // Filtered out symbols are absent
    expect(table.lookupByName("$d")).toBeNull();
    expect(table.lookupByName("undef_sym")).toBeNull();
    expect(table.lookupByName(".text")).toBeNull();
    expect(table.lookupByName("null_addr")).toBeNull();

    // Search ranking: empty query lists functions first; query ranks exact > prefix > substring
    const defaultList = table.search("", 2);
    expect(defaultList.map((s) => s.name)).toEqual(["main", "render_lcd"]);
    expect(table.search("vram").map((s) => s.name)).toEqual(["g_vram"]);
  });

  it("supports ELF32 little-endian binaries and .dynsym fallback when .symtab is absent", () => {
    const elfLe = buildElf32Fixture(
      [{ name: "dyn_helper", value: 0x00301000, size: 0x10, type: STT_FUNC }],
      { littleEndian: true, sectionType: SHT_DYNSYM },
    );

    const { table, format } = parseElf32Symbols(elfLe);
    expect(format).toBe("elf32-le");
    expect(table.lookupByName("dyn_helper")).toBe(0x00301000);
    expect(table.formatAddr(0x00301008)).toBe("dyn_helper+0x8");
  });
});

describe("Invalid and truncated symbol inputs (symbols.ts)", () => {
  it("rejects malformed or truncated ELF headers cleanly", () => {
    expect(() => parseElf32Symbols(new Uint8Array([]))).toThrow("Invalid ELF header");
    expect(() => parseElf32Symbols(new Uint8Array([0x7f, 0x45, 0x4c, 0x46, 1, 2]))).toThrow(
      "Invalid ELF header",
    );

    // ELF64 (eiClass = 2)
    const elf64 = new Uint8Array(64);
    elf64.set([0x7f, 0x45, 0x4c, 0x46, 2, 2, 1]);
    expect(() => parseElf32Symbols(elf64)).toThrow("Unsupported ELF class 2");

    // Invalid endianness (eiData = 3)
    const badEndian = new Uint8Array(64);
    badEndian.set([0x7f, 0x45, 0x4c, 0x46, 1, 3, 1]);
    expect(() => parseElf32Symbols(badEndian)).toThrow("Unsupported ELF endianness 3");

    // No section header table (shoff = 0)
    const noShdr = new Uint8Array(64);
    noShdr.set([0x7f, 0x45, 0x4c, 0x46, 1, 2, 1]);
    expect(() => parseElf32Symbols(noShdr)).toThrow("ELF has no section header table");

    // Truncated section header table
    const validElf = buildElf32Fixture([{ name: "foo", value: 0x00300000, size: 4, type: STT_FUNC }]);
    const truncated = validElf.subarray(0, validElf.length - 8);
    expect(() => parseElf32Symbols(truncated)).toThrow("ELF section header table is truncated");
  });

  it("handles truncated symtab/strtab offsets and garbage text without crashing", () => {
    const validElf = buildElf32Fixture([{ name: "foo", value: 0x00300000, size: 4, type: STT_FUNC }]);
    // Corrupt .symtab size to extend past EOF while keeping section headers intact
    const view = new DataView(validElf.buffer, validElf.byteOffset, validElf.byteLength);
    const shoff = view.getUint32(32, false);
    const symShdrOff = shoff + 2 * 40;
    view.setUint32(symShdrOff + 20, 0x00100000, false);

    const { table } = parseElf32Symbols(validElf);
    expect(table.isEmpty).toBe(true);

    // Random non-ELF binary garbage parsed via parseSymbols yields empty map table without throwing
    const garbage = new Uint8Array([0x00, 0xff, 0xfe, 0xab, 0xcd, 0x12]);
    const parsedGarbage = parseSymbols(garbage);
    expect(parsedGarbage.format).toBe("map");
    expect(parsedGarbage.table.isEmpty).toBe(true);

    // Empty SymbolTable operations return safe defaults
    const empty = new SymbolTable();
    expect(empty.resolveExact(0x00300000)).toBeNull();
    expect(empty.resolveNearest(0x00300000)).toBeNull();
    expect(empty.formatAddr(0x00300000)).toBeNull();
    expect(empty.lookupByName("main")).toBeNull();
    expect(empty.search("main")).toEqual([]);
  });
});
