/**
 * Clean-room synthetic Casio `.g1a` builder for Playwright E2E tests.
 *
 * Encodes a minimal SH-4A big-endian program that exercises HLE Casio OS syscalls
 * (`Bdisp_AllClr_VRAM`, `Cursor_SetPosition`, `Print`, `Bdisp_PutDisp_DD`, `GetKey`)
 * without any proprietary code or ROM data.
 */

const G1A_HEADER_SIZE = 0x200;
const G1A_ENTRY_VADDR = 0x0030_0200;
const CASIO_SYSCALL_DISPATCH = 0x8001_0070;
const HLE_KEY_OUT_ADDR = 0x0810_0100;

type PendingLit =
  | { pos: number; kind: "const"; value: number }
  | { pos: number; kind: "label"; label: string };

class Sh4aAsm {
  private readonly words: number[] = [];
  private readonly labels = new Map<string, number>();
  private readonly branch12Fixups: Array<{ pos: number; label: string }> = [];
  private readonly pendingLits: PendingLit[] = [];
  private readonly dataChunks: Array<{ label: string; bytes: Uint8Array }> = [];

  private pcOff(): number {
    return this.words.length * 2;
  }

  emit(op: number): void {
    this.words.push(op & 0xffff);
  }

  label(name: string): void {
    this.labels.set(name, this.pcOff());
  }

  nop(): void {
    this.emit(0x0009);
  }

  stsLPrPush(rn: number): void {
    this.emit(0x4022 | ((rn & 0xf) << 8));
  }

  movImm(rn: number, imm: number): void {
    this.emit(0xe000 | ((rn & 0xf) << 8) | (imm & 0xff));
  }

  jsr(rn: number): void {
    this.emit(0x400b | ((rn & 0xf) << 8));
  }

  bra(target: string): void {
    const pos = this.words.length;
    this.emit(0xa000);
    this.branch12Fixups.push({ pos, label: target });
  }

  movLLit(rn: number, value: number): void {
    const pos = this.words.length;
    this.emit(0xd000 | ((rn & 0xf) << 8));
    this.pendingLits.push({ pos, kind: "const", value: value >>> 0 });
  }

  movLLabel(rn: number, label: string): void {
    const pos = this.words.length;
    this.emit(0xd000 | ((rn & 0xf) << 8));
    this.pendingLits.push({ pos, kind: "label", label });
  }

  syscall(id: number): void {
    this.movLLit(2, CASIO_SYSCALL_DISPATCH);
    this.movLLit(0, id);
    this.jsr(2);
    this.nop();
  }

  cString(label: string, text: string): void {
    const bytes = new Uint8Array(text.length + 1);
    for (let i = 0; i < text.length; i++) {
      bytes[i] = text.charCodeAt(i) & 0x7f;
    }
    bytes[text.length] = 0;
    this.dataChunks.push({ label, bytes });
  }

  finish(baseAddr: number): Uint8Array {
    // Align literal pool to 4 bytes
    if (this.pcOff() % 4 !== 0) {
      this.nop();
    }

    // Emit literal pool with constant deduplication
    const constOffsets = new Map<number, number>();
    const labelLitWordPositions: Array<{ wordIndex: number; label: string }> = [];

    for (const lit of this.pendingLits) {
      let litOff: number;
      if (lit.kind === "const") {
        const existing = constOffsets.get(lit.value);
        if (existing !== undefined) {
          litOff = existing;
        } else {
          litOff = this.pcOff();
          this.emit((lit.value >>> 16) & 0xffff);
          this.emit(lit.value & 0xffff);
          constOffsets.set(lit.value, litOff);
        }
      } else {
        litOff = this.pcOff();
        const wordIndex = this.words.length;
        this.emit(0);
        this.emit(0);
        labelLitWordPositions.push({ wordIndex, label: lit.label });
      }

      const pc = lit.pos * 2;
      const disp = (litOff - ((pc + 4) & ~3)) / 4;
      if (!Number.isInteger(disp) || disp < 0 || disp > 255) {
        throw new Error(`MOV.L literal displacement out of range: ${disp}`);
      }
      this.words[lit.pos] |= disp;
    }

    // Emit NUL-terminated string data on 2-byte boundaries
    for (const chunk of this.dataChunks) {
      this.labels.set(chunk.label, this.pcOff());
      for (let i = 0; i < chunk.bytes.length; i += 2) {
        const hi = chunk.bytes[i]!;
        const lo = i + 1 < chunk.bytes.length ? chunk.bytes[i + 1]! : 0;
        this.emit((hi << 8) | lo);
      }
    }

    // Patch label-valued literals
    for (const fix of labelLitWordPositions) {
      const off = this.labels.get(fix.label);
      if (off === undefined) {
        throw new Error(`Unknown label: ${fix.label}`);
      }
      const vaddr = (baseAddr + off) >>> 0;
      this.words[fix.wordIndex] = (vaddr >>> 16) & 0xffff;
      this.words[fix.wordIndex + 1] = vaddr & 0xffff;
    }

    // Patch 12-bit branch displacements
    for (const fix of this.branch12Fixups) {
      const target = this.labels.get(fix.label);
      if (target === undefined) {
        throw new Error(`Unknown branch target: ${fix.label}`);
      }
      const pc = fix.pos * 2;
      const disp = (target - pc - 4) / 2;
      if (disp < -2048 || disp > 2047) {
        throw new Error(`BRA displacement out of range: ${disp}`);
      }
      this.words[fix.pos] |= disp & 0x0fff;
    }

    const out = new Uint8Array(this.words.length * 2);
    for (let i = 0; i < this.words.length; i++) {
      out[i * 2] = (this.words[i]! >>> 8) & 0xff;
      out[i * 2 + 1] = this.words[i]! & 0xff;
    }
    return out;
  }
}

function writeAscii(dst: Uint8Array, offset: number, text: string, maxLen: number): void {
  const len = Math.min(text.length, maxLen);
  for (let i = 0; i < len; i++) {
    dst[offset + i] = text.charCodeAt(i) & 0x7f;
  }
}

/**
 * Builds a valid clean-room `.g1a` image:
 * - Clears VRAM, prints `"OK"` at `(1, 1)`, flushes LCD (`Bdisp_PutDisp_DD`),
 * - Loops on `GetKey` and prints `"KEY"` at `(1, 2)` when a key is pressed.
 */
export function buildSyntheticG1a(internalName = "@E2ETEST"): Uint8Array {
  const asm = new Sh4aAsm();
  asm.stsLPrPush(15);

  asm.syscall(0x0143); // Bdisp_AllClr_VRAM
  asm.movImm(4, 1);
  asm.movImm(5, 1);
  asm.syscall(0x0138); // Cursor_SetPosition(1, 1)
  asm.movLLabel(4, "str_ok");
  asm.syscall(0x013c); // Print("OK")
  asm.syscall(0x0028); // Bdisp_PutDisp_DD

  asm.label("wait_key");
  asm.movLLit(4, HLE_KEY_OUT_ADDR);
  asm.syscall(0x090f); // GetKey(&key)
  asm.movImm(4, 1);
  asm.movImm(5, 2);
  asm.syscall(0x0138); // Cursor_SetPosition(1, 2)
  asm.movLLabel(4, "str_key");
  asm.syscall(0x013c); // Print("KEY")
  asm.syscall(0x0028); // Bdisp_PutDisp_DD
  asm.bra("wait_key");
  asm.nop();

  asm.cString("str_ok", "OK");
  asm.cString("str_key", "KEY");

  const code = asm.finish(G1A_ENTRY_VADDR);
  const totalSize = G1A_HEADER_SIZE + code.length;
  const g1a = new Uint8Array(totalSize);

  // Standard 32-byte bitwise-inverted Casio `.g1a` header prefix
  const hdr = new Uint8Array(32);
  writeAscii(hdr, 0, "USBPower", 8);
  hdr[8] = 0xf3;
  hdr[9] = 0x00;
  hdr[16] = (totalSize >>> 24) & 0xff;
  hdr[17] = (totalSize >>> 16) & 0xff;
  hdr[18] = (totalSize >>> 8) & 0xff;
  hdr[19] = totalSize & 0xff;
  for (let i = 0; i < 32; i++) {
    g1a[i] = hdr[i]! ^ 0xff;
  }

  writeAscii(g1a, 0x20, internalName, 10);
  writeAscii(g1a, 0x30, "01.00.0000", 10);
  writeAscii(g1a, 0x3c, "2026.0101.0000", 14);
  g1a.set(code, G1A_HEADER_SIZE);
  return g1a;
}
