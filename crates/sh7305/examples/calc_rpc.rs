//! SH7305 / fx-9860GII Resident USB RPC Add-in (`RPC.g1a`) & Host `libusb` Client.
//!
//! Launches once on the physical calculator (`@RPC`), opens Casio's native USB bulk
//! interface (`Comm_Open(0x0020)` -> `0x07CF:0x6101` CESG502), and serves live
//! `PING` / `INFO` / `READ_MEM` / `WRITE_MEM` / `EXEC` / `QUIT` commands over USB
//! with a safe `VBR` exception catcher so arbitrary hardware probes can be uploaded
//! and executed in RAM without touching NOR flash or manually copying `.g1a` files.
//!
//! Usage:
//!   cargo run --release -p sh7305 --example calc_rpc -- build <out.g1a>
//!   cargo run --release -p sh7305 --example calc_rpc -- emu-test <rom.bin>
//!   cargo run --release -p sh7305 --example calc_rpc -- ping
//!   cargo run --release -p sh7305 --example calc_rpc -- info
//!   cargo run --release -p sh7305 --example calc_rpc -- peek <hex_addr> [width=4] [count=1]
//!   cargo run --release -p sh7305 --example calc_rpc -- poke <hex_addr> <hex_val> [width=4]
//!   cargo run --release -p sh7305 --example calc_rpc -- selftest
//!   cargo run --release -p sh7305 --example calc_rpc -- quit

use std::collections::HashMap;
use std::env;
use std::ffi::{CStr, CString, c_char, c_int, c_uchar, c_uint, c_void};
use std::fs;
use std::process;

use sh7305::Machine;

// ---------------------------------------------------------------------------
// Wire protocol constants (big-endian)
// ---------------------------------------------------------------------------

const REQ_MAGIC: [u8; 4] = *b"SHRP";
const RESP_MAGIC: [u8; 4] = *b"SHOK";

const CMD_PING: u8 = 0x01;
const CMD_READ_MEM: u8 = 0x02;
const CMD_WRITE_MEM: u8 = 0x03;
const CMD_EXEC: u8 = 0x04;
const CMD_INFO: u8 = 0x05;
const CMD_QUIT: u8 = 0xFF;

const STATUS_OK: u8 = 0x00;
const STATUS_ERR: u8 = 0x01;
const STATUS_EXEC_EXCEPTION: u8 = 0x02;

const EXEC_FLAG_UNCACHED: u32 = 1 << 0;
const EXEC_FLAG_CATCH_EXC: u32 = 1 << 1;

const MAX_PAYLOAD: u32 = 14_000;
const MAX_OUT: u32 = 4096;

const G1A_CODE_VADDR: u32 = 0x0030_0200;

// ---------------------------------------------------------------------------
// Minimal SH-4A assembler (big-endian, automatic literal-pool flushing)
// ---------------------------------------------------------------------------

struct Fixup {
    pos: usize,
    target: String,
    kind: FixupKind,
}

enum FixupKind {
    Branch8,
    Branch12,
    DispL,
}

struct Asm {
    code: Vec<u16>,
    labels: HashMap<String, usize>,
    fixups: Vec<Fixup>,
    ptr_fixups: Vec<(usize, String)>,
    lits: Vec<(String, u32)>,
    uid_counter: usize,
}

#[allow(dead_code)]
impl Asm {
    fn new() -> Self {
        Self {
            code: Vec::new(),
            labels: HashMap::new(),
            fixups: Vec::new(),
            ptr_fixups: Vec::new(),
            lits: Vec::new(),
            uid_counter: 0,
        }
    }

    fn uid(&mut self, prefix: &str) -> String {
        let id = self.uid_counter;
        self.uid_counter += 1;
        format!("{prefix}_{id}")
    }

    fn label(&mut self, name: &str) {
        self.labels.insert(name.to_string(), self.code.len());
    }

    fn emit(&mut self, op: u16) {
        self.code.push(op);
    }

    fn emit_bytes_aligned(&mut self, data: &[u8]) {
        if !self.code.len().is_multiple_of(2) {
            self.emit(0x0009);
        }
        let mut i = 0;
        while i < data.len() {
            let hi = data[i];
            let lo = if i + 1 < data.len() { data[i + 1] } else { 0 };
            self.emit(u16::from_be_bytes([hi, lo]));
            i += 2;
        }
    }

    fn maybe_flush_lits(&mut self) {
        if self.lits.is_empty() {
            return;
        }
        let skip = self.uid("skip_lit");
        self.bra(&skip);
        self.nop();
        self.flush_lits_raw();
        self.label(&skip);
    }

    fn flush_lits_raw(&mut self) {
        if self.lits.is_empty() {
            return;
        }
        if !self.code.len().is_multiple_of(2) {
            self.emit(0x0009);
        }
        let pending = std::mem::take(&mut self.lits);
        for (name, val) in pending {
            if let Some(rest) = name.strip_prefix("@PTR:") {
                let (lit_lbl, target_lbl) = rest.split_once(':').unwrap();
                self.label(lit_lbl);
                self.ptr_fixups
                    .push((self.code.len(), target_lbl.to_string()));
                self.emit(0);
                self.emit(0);
            } else {
                self.label(&name);
                self.emit((val >> 16) as u16);
                self.emit((val & 0xFFFF) as u16);
            }
        }
    }

    fn mov_l_lit(&mut self, rn: u16, val: u32) {
        let lbl = self.uid("lit");
        self.lits.push((lbl.clone(), val));
        self.fixups.push(Fixup {
            pos: self.code.len(),
            target: lbl,
            kind: FixupKind::DispL,
        });
        self.emit(0xD000 | (rn << 8));
    }

    fn mov_l_label(&mut self, rn: u16, label: &str) {
        let lbl = self.uid("lblptr");
        self.lits.push((lbl.clone(), 0));
        self.fixups.push(Fixup {
            pos: self.code.len(),
            target: lbl.clone(),
            kind: FixupKind::DispL,
        });
        self.emit(0xD000 | (rn << 8));
        // Store a deferred marker resolved in `finish()` via special prefix
        self.lits.pop();
        self.lits.push((format!("@PTR:{lbl}:{label}"), 0));
    }

    fn nop(&mut self) {
        self.emit(0x0009);
    }
    fn rts(&mut self) {
        self.emit(0x000B);
    }
    fn rte(&mut self) {
        self.emit(0x002B);
    }
    fn synco(&mut self) {
        self.emit(0x00AB);
    }

    fn mov_imm(&mut self, rn: u16, imm: i8) {
        self.emit(0xE000 | (rn << 8) | (imm as u8 as u16));
    }
    fn mov_reg(&mut self, rm: u16, rn: u16) {
        self.emit(0x6003 | (rn << 8) | (rm << 4));
    }
    fn add_imm(&mut self, rn: u16, imm: i8) {
        self.emit(0x7000 | (rn << 8) | (imm as u8 as u16));
    }
    fn add_reg(&mut self, rm: u16, rn: u16) {
        self.emit(0x300C | (rn << 8) | (rm << 4));
    }
    fn sub_reg(&mut self, rm: u16, rn: u16) {
        self.emit(0x3008 | (rn << 8) | (rm << 4));
    }
    fn and_reg(&mut self, rm: u16, rn: u16) {
        self.emit(0x2009 | (rn << 8) | (rm << 4));
    }
    fn and_imm(&mut self, imm: u8) {
        self.emit(0xC900 | (imm as u16));
    }
    fn or_reg(&mut self, rm: u16, rn: u16) {
        self.emit(0x200B | (rn << 8) | (rm << 4));
    }
    fn tst_reg(&mut self, rm: u16, rn: u16) {
        self.emit(0x2008 | (rn << 8) | (rm << 4));
    }
    fn cmp_eq_imm(&mut self, imm: i8) {
        self.emit(0x8800 | (imm as u8 as u16));
    }
    fn cmp_eq(&mut self, rm: u16, rn: u16) {
        self.emit(0x3000 | (rn << 8) | (rm << 4));
    }
    fn cmp_hi(&mut self, rm: u16, rn: u16) {
        self.emit(0x3006 | (rn << 8) | (rm << 4));
    }
    fn cmp_hs(&mut self, rm: u16, rn: u16) {
        self.emit(0x3002 | (rn << 8) | (rm << 4));
    }
    fn cmp_ge(&mut self, rm: u16, rn: u16) {
        self.emit(0x3003 | (rn << 8) | (rm << 4));
    }
    fn dt(&mut self, rn: u16) {
        self.emit(0x4010 | (rn << 8));
    }
    fn extu_b(&mut self, rm: u16, rn: u16) {
        self.emit(0x600C | (rn << 8) | (rm << 4));
    }
    fn extu_w(&mut self, rm: u16, rn: u16) {
        self.emit(0x600D | (rn << 8) | (rm << 4));
    }
    fn shll(&mut self, rn: u16) {
        self.emit(0x4000 | (rn << 8));
    }
    fn shll2(&mut self, rn: u16) {
        self.emit(0x4008 | (rn << 8));
    }
    fn shll8(&mut self, rn: u16) {
        self.emit(0x4018 | (rn << 8));
    }
    fn shlr(&mut self, rn: u16) {
        self.emit(0x4001 | (rn << 8));
    }
    fn shlr2(&mut self, rn: u16) {
        self.emit(0x4009 | (rn << 8));
    }
    fn shlr8(&mut self, rn: u16) {
        self.emit(0x4019 | (rn << 8));
    }

    fn mov_b_load(&mut self, rm: u16, rn: u16) {
        self.emit(0x6000 | (rn << 8) | (rm << 4));
    }
    fn mov_w_load(&mut self, rm: u16, rn: u16) {
        self.emit(0x6001 | (rn << 8) | (rm << 4));
    }
    fn mov_l_load(&mut self, rm: u16, rn: u16) {
        self.emit(0x6002 | (rn << 8) | (rm << 4));
    }
    fn mov_b_load_postinc(&mut self, rm: u16, rn: u16) {
        self.emit(0x6004 | (rn << 8) | (rm << 4));
    }
    fn mov_w_load_postinc(&mut self, rm: u16, rn: u16) {
        self.emit(0x6005 | (rn << 8) | (rm << 4));
    }
    fn mov_l_load_postinc(&mut self, rm: u16, rn: u16) {
        self.emit(0x6006 | (rn << 8) | (rm << 4));
    }
    fn mov_b_store(&mut self, rm: u16, rn: u16) {
        self.emit(0x2000 | (rn << 8) | (rm << 4));
    }
    fn mov_w_store(&mut self, rm: u16, rn: u16) {
        self.emit(0x2001 | (rn << 8) | (rm << 4));
    }
    fn mov_l_store(&mut self, rm: u16, rn: u16) {
        self.emit(0x2002 | (rn << 8) | (rm << 4));
    }
    fn mov_l_push(&mut self, rm: u16, rn: u16) {
        self.emit(0x2006 | (rn << 8) | (rm << 4));
    }
    fn mov_l_load_disp(&mut self, rm: u16, disp4: u16, rn: u16) {
        self.emit(0x5000 | (rn << 8) | (rm << 4) | (disp4 & 0xF));
    }
    fn mov_l_store_disp(&mut self, rm: u16, rn: u16, disp4: u16) {
        self.emit(0x1000 | (rn << 8) | (rm << 4) | (disp4 & 0xF));
    }
    fn mov_b_load_disp_r0(&mut self, rm: u16, disp4: u16) {
        self.emit(0x8400 | (rm << 4) | (disp4 & 0xF));
    }
    fn mov_b_store_disp_r0(&mut self, rn: u16, disp4: u16) {
        self.emit(0x8000 | (rn << 4) | (disp4 & 0xF));
    }
    fn mov_w_store_disp_r0(&mut self, rn: u16, disp4: u16) {
        self.emit(0x8100 | (rn << 4) | (disp4 & 0xF));
    }
    fn mov_l_load_gbr(&mut self, disp8_words: u8) {
        self.emit(0xC600 | (disp8_words as u16));
    }
    fn mov_l_store_gbr(&mut self, disp8_words: u8) {
        self.emit(0xC200 | (disp8_words as u16));
    }

    fn sts_pr(&mut self, rn: u16) {
        self.emit(0x002A | (rn << 8));
    }
    fn lds_pr(&mut self, rn: u16) {
        self.emit(0x402A | (rn << 8));
    }
    fn sts_l_pr_push(&mut self, rn: u16) {
        self.emit(0x4022 | (rn << 8));
    }
    fn lds_l_pr_pop(&mut self, rn: u16) {
        self.emit(0x4026 | (rn << 8));
    }
    fn stc_sr(&mut self, rn: u16) {
        self.emit(0x0002 | (rn << 8));
    }
    fn stc_gbr(&mut self, rn: u16) {
        self.emit(0x0012 | (rn << 8));
    }
    fn stc_vbr(&mut self, rn: u16) {
        self.emit(0x0022 | (rn << 8));
    }
    fn stc_ssr(&mut self, rn: u16) {
        self.emit(0x0032 | (rn << 8));
    }
    fn stc_spc(&mut self, rn: u16) {
        self.emit(0x0042 | (rn << 8));
    }
    fn ldc_sr(&mut self, rn: u16) {
        self.emit(0x400E | (rn << 8));
    }
    fn ldc_gbr(&mut self, rn: u16) {
        self.emit(0x401E | (rn << 8));
    }
    fn ldc_vbr(&mut self, rn: u16) {
        self.emit(0x402E | (rn << 8));
    }
    fn ldc_ssr(&mut self, rn: u16) {
        self.emit(0x403E | (rn << 8));
    }
    fn ldc_spc(&mut self, rn: u16) {
        self.emit(0x404E | (rn << 8));
    }

    fn ocbp(&mut self, rn: u16) {
        self.emit(0x00A3 | (rn << 8));
    }
    fn icbi(&mut self, rn: u16) {
        self.emit(0x00E3 | (rn << 8));
    }

    fn jsr(&mut self, rn: u16) {
        self.emit(0x400B | (rn << 8));
    }
    fn jmp(&mut self, rn: u16) {
        self.emit(0x402B | (rn << 8));
    }
    fn bra(&mut self, target: &str) {
        self.fixups.push(Fixup {
            pos: self.code.len(),
            target: target.to_string(),
            kind: FixupKind::Branch12,
        });
        self.emit(0xA000);
    }
    fn bsr(&mut self, target: &str) {
        self.fixups.push(Fixup {
            pos: self.code.len(),
            target: target.to_string(),
            kind: FixupKind::Branch12,
        });
        self.emit(0xB000);
    }
    fn bt_far(&mut self, target: &str) {
        let skip = self.uid("bt_skip");
        self.bf(&skip);
        self.bra(target);
        self.nop();
        self.label(&skip);
    }
    fn bf_far(&mut self, target: &str) {
        let skip = self.uid("bf_skip");
        self.bt(&skip);
        self.bra(target);
        self.nop();
        self.label(&skip);
    }
    fn bt(&mut self, target: &str) {
        self.fixups.push(Fixup {
            pos: self.code.len(),
            target: target.to_string(),
            kind: FixupKind::Branch8,
        });
        self.emit(0x8900);
    }
    fn bf(&mut self, target: &str) {
        self.fixups.push(Fixup {
            pos: self.code.len(),
            target: target.to_string(),
            kind: FixupKind::Branch8,
        });
        self.emit(0x8B00);
    }

    /// Assembles into big-endian bytes, resolving `@PTR` label pointers against `base_vaddr`.
    fn finish(mut self, base_vaddr: u32) -> Vec<u8> {
        self.flush_lits_raw();
        let ptr_fixups = std::mem::take(&mut self.ptr_fixups);
        for (pos, target_lbl) in ptr_fixups {
            let t_idx = *self
                .labels
                .get(&target_lbl)
                .unwrap_or_else(|| panic!("unknown label pointer target: {target_lbl}"));
            let vaddr = base_vaddr + (t_idx as u32) * 2;
            self.code[pos] = (vaddr >> 16) as u16;
            self.code[pos + 1] = (vaddr & 0xFFFF) as u16;
        }

        for f in &self.fixups {
            let target_idx = *self
                .labels
                .get(&f.target)
                .unwrap_or_else(|| panic!("unknown label: {}", f.target));
            let pc = f.pos as isize * 2;
            let target = target_idx as isize * 2;
            match f.kind {
                FixupKind::Branch8 => {
                    let diff = (target - (pc + 4)) / 2;
                    assert!(
                        (-128..=127).contains(&diff),
                        "Branch8 out of range ({diff}) to {}",
                        f.target
                    );
                    self.code[f.pos] |= (diff as i8 as u8) as u16;
                }
                FixupKind::Branch12 => {
                    let diff = (target - (pc + 4)) / 2;
                    assert!(
                        (-2048..=2047).contains(&diff),
                        "Branch12 out of range ({diff}) to {}",
                        f.target
                    );
                    self.code[f.pos] |= (diff as u16) & 0x0FFF;
                }
                FixupKind::DispL => {
                    let base = (pc + 4) & !3;
                    assert_eq!(target % 4, 0, "literal {} not 4-byte aligned", f.target);
                    let disp = (target - base) / 4;
                    assert!(
                        (0..=255).contains(&disp),
                        "DispL out of range ({disp}) to {}",
                        f.target
                    );
                    self.code[f.pos] |= disp as u16;
                }
            }
        }

        let mut bytes = Vec::with_capacity(self.code.len() * 2);
        for w in self.code {
            bytes.extend_from_slice(&w.to_be_bytes());
        }
        bytes
    }
}

// ---------------------------------------------------------------------------
// 5x7 monochrome bitmap banner generator (128x8 = 128 bytes per status strip)
// ---------------------------------------------------------------------------

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0E],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        '=' => [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        _ => [0; 7],
    }
}

/// Renders centered text into an 8-row × 128-px monochrome strip (128 bytes).
fn render_strip(text: &str, invert: bool) -> [u8; 128] {
    let mut buf = [if invert { 0xFF } else { 0x00 }; 128];
    let width = text.len() * 6;
    let x0 = (128usize.saturating_sub(width)) / 2;
    for (ci, ch) in text.chars().enumerate() {
        let g = glyph_5x7(ch);
        for (ry, &bits) in g.iter().enumerate() {
            let y = ry + 1;
            if y >= 8 {
                continue;
            }
            for rx in 0..5 {
                if (bits & (0x10 >> rx)) != 0 {
                    let x = x0 + ci * 6 + rx;
                    if x < 128 {
                        let mask = 0x80 >> (x & 7);
                        if invert {
                            buf[y * 16 + (x >> 3)] &= !mask;
                        } else {
                            buf[y * 16 + (x >> 3)] |= mask;
                        }
                    }
                }
            }
        }
    }
    buf
}

// ---------------------------------------------------------------------------
// Build RPC.g1a
// ---------------------------------------------------------------------------

/// Builds the standalone SH-4A `RPC.g1a` add-in image.
fn build_rpc_g1a() -> Vec<u8> {
    // Workspace frame layout (FRAME_SIZE = 0x5800 allocated on SP, r14 = 64B-aligned base):
    //   0x0000..0x007F : exc_out & saved regs (accessed via P2 uncached exc_p2 = r14 | 0x2000_0000)
    //     [0..5]  : EXPEVT, TEA, SPC, SSR, TRA
    //     [5]     : RESUME_PC (exec_fault_ret)
    //     [6]     : CLEAN_SR (MD=1, RB=0, BL=0, IMASK=15)
    //     [7]     : FAULT_FLAG (0=ok, 1=fault)
    //     [8..16] : saved r15, r14, r13, r12, r11, r10, r9, r8
    //     [16..20]: saved pr, gbr, vbr, sr
    //   0x0080..0x008F : req_hdr (5 bytes: cmd + payload_len_be)
    //   0x0090..0x009F : resp_hdr (16 bytes: "SHOK", status, cmd, 0, 0, ret, len)
    //   0x00A0..0x00A3 : rx_byte scratch
    //   0x00A4..0x00A7 : saved out_len for EXEC
    //   0x00A8..0x00AB : saved flags for EXEC
    //   0x0100..0x07FF : P2 uncached VBR table (vbr_p2 = (r14 + 0x0100) | 0x2000_0000)
    //   0x0800..0x17FF : out_buf (4096 bytes)
    //   0x1800..0x1FFF : scratch_buf (2048 bytes, passed in r6 to EXEC snippets)
    //   0x2000..0x56FF : code_buf / rx_buf (14080 bytes)
    const FRAME_SIZE: u32 = 0x5800;
    const OFF_REQ_HDR: u32 = 0x0080;
    const OFF_RESP_HDR: u32 = 0x0090;
    const OFF_RX_BYTE: u32 = 0x00A0;
    const OFF_OUT_LEN: u32 = 0x00A4;
    const OFF_FLAGS: u32 = 0x00A8;
    const OFF_VBR_BASE: u32 = 0x0100;
    const OFF_OUT_BUF: u32 = 0x0800;
    const OFF_SCRATCH_BUF: u32 = 0x1800;
    const OFF_CODE_BUF: u32 = 0x2000;

    // Tiny P2 uncached exception handler copied to vbr_p2 + 0x100 and vbr_p2 + 0x400.
    // Runs in Bank 1 with GBR = exc_p2; zero stack use, restores clean privileged SR & jumps to RESUME_PC.
    let exc_handler_bytes: Vec<u8> = {
        let mut h = Asm::new();
        h.mov_l_lit(1, 0xFF00_0024); // EXPEVT
        h.mov_l_load(1, 0);
        h.mov_l_store_gbr(0);
        h.mov_l_lit(1, 0xFF00_000C); // TEA
        h.mov_l_load(1, 0);
        h.mov_l_store_gbr(1);
        h.stc_spc(0);
        h.mov_l_store_gbr(2);
        h.stc_ssr(0);
        h.mov_l_store_gbr(3);
        h.mov_l_lit(1, 0xFF00_0020); // TRA
        h.mov_l_load(1, 0);
        h.mov_l_store_gbr(4);
        h.mov_imm(0, 1);
        h.mov_l_store_gbr(7); // FAULT_FLAG = 1
        h.mov_l_load_gbr(5); // RESUME_PC
        h.ldc_spc(0);
        h.mov_l_load_gbr(6); // CLEAN_SR
        h.ldc_ssr(0);
        h.rte();
        h.nop();
        let mut bytes = h.finish(0);
        while !bytes.len().is_multiple_of(4) {
            bytes.push(0);
        }
        bytes
    };

    let mut a = Asm::new();

    // ---- Entry at 0x0030_0200 ----
    a.sts_l_pr_push(15);
    for r in 8..=14 {
        a.mov_l_push(r, 15);
    }
    a.mov_l_lit(0, FRAME_SIZE);
    a.sub_reg(0, 15);
    // r14 = (r15 + 0x3F) & !0x3F  (64-byte aligned workspace base inside our stack frame)
    a.mov_reg(15, 14);
    a.add_imm(14, 0x3F);
    a.mov_l_lit(0, !0x3Fu32);
    a.and_reg(0, 14);

    // Flush D-cache over 0x0000..0x0800 (exc_out + VBR table) so P2 writes never alias dirty cache lines
    a.mov_reg(14, 1);
    a.mov_l_lit(2, 0x0800 / 32);
    a.label("ocbp_init");
    a.ocbp(1);
    a.add_imm(1, 32);
    a.dt(2);
    a.bf("ocbp_init");
    a.synco();

    // Copy exception handler to vbr_p2 + 0x100 and vbr_p2 + 0x400
    a.mov_l_lit(8, OFF_VBR_BASE);
    a.add_reg(14, 8);
    a.mov_l_lit(0, 0x2000_0000);
    a.or_reg(0, 8); // r8 = vbr_p2
    a.maybe_flush_lits();

    for &vec_off in &[0x100u32, 0x400u32] {
        a.mov_l_lit(1, vec_off);
        a.add_reg(8, 1);
        a.mov_l_label(2, "exc_handler_blob");
        a.mov_l_lit(3, (exc_handler_bytes.len() / 4) as u32);
        let lp = a.uid("cp_exc");
        a.label(&lp);
        a.mov_l_load_postinc(2, 0);
        a.mov_l_store(0, 1);
        a.add_imm(1, 4);
        a.dt(3);
        a.bf(&lp);
    }
    a.maybe_flush_lits();

    // Initial LCD chrome: clear VRAM, draw top title + bottom exit hint
    a.bsr("sys_all_clr_vram");
    a.nop();
    a.mov_l_label(4, "banner_title");
    a.mov_imm(5, 0); // row 0 (y=0..7)
    a.bsr("draw_banner");
    a.nop();
    a.mov_l_label(4, "banner_hint");
    a.mov_imm(5, 56); // row 56 (y=56..63)
    a.bsr("draw_banner");
    a.nop();

    // ---- USB Connect Loop ----
    a.label("usb_connect");
    a.mov_l_label(4, "banner_wait");
    a.mov_imm(5, 24);
    a.bsr("draw_banner");
    a.nop();
    a.bsr("sys_put_disp_dd");
    a.nop();

    a.mov_imm(4, 0x20); // Comm_Open(0x0020) -> USB CESG502
    a.bsr("sys_comm_open");
    a.nop();
    a.extu_w(0, 0);
    a.cmp_eq_imm(0);
    a.bt("rpc_connected");
    a.cmp_eq_imm(10); // AC/ON pressed
    a.bt_far("rpc_exit");
    a.cmp_eq_imm(4); // already open
    a.bf("usb_connect");
    a.mov_imm(4, 1);
    a.bsr("sys_comm_close");
    a.nop();
    a.bra("usb_connect");
    a.nop();
    a.maybe_flush_lits();

    // ---- Connected & Ready ----
    a.label("rpc_connected");
    a.mov_l_label(4, "banner_ready");
    a.mov_imm(5, 24);
    a.bsr("draw_banner");
    a.nop();
    a.bsr("sys_put_disp_dd");
    a.nop();

    // ---- Command Sync Loop (scan for 4-byte magic "SHRP") ----
    a.label("rpc_sync");
    a.mov_imm(8, 0); // r8 = rolling 4-byte magic shift register

    a.label("sync_byte");
    a.mov_l_lit(4, OFF_RX_BYTE);
    a.add_reg(14, 4);
    a.bsr("sys_comm_read1");
    a.nop();
    a.extu_w(0, 0);
    a.cmp_eq_imm(0);
    a.bt("sync_got_byte");
    a.cmp_eq_imm(8); // 1s timeout -> keep waiting
    a.bt("sync_byte");
    a.cmp_eq_imm(10); // AC/ON -> exit cleanly
    a.bt_far("rpc_close_and_exit");
    // Disconnected or link error -> close & reconnect
    a.mov_imm(4, 1);
    a.bsr("sys_comm_close");
    a.nop();
    a.bra("usb_connect");
    a.nop();

    a.label("sync_got_byte");
    a.mov_l_lit(1, OFF_RX_BYTE);
    a.add_reg(14, 1);
    a.mov_b_load(1, 0);
    a.extu_b(0, 0);
    a.shll8(8);
    a.or_reg(0, 8);
    a.mov_l_lit(1, u32::from_be_bytes(REQ_MAGIC));
    a.cmp_eq(1, 8);
    a.bf("sync_byte");

    // ---- Read 5-byte header: cmd(u8), payload_len(u32 BE) ----
    a.mov_l_lit(4, OFF_REQ_HDR);
    a.add_reg(14, 4);
    a.mov_imm(5, 5);
    a.bsr("sys_comm_readn");
    a.nop();
    a.extu_w(0, 0);
    a.cmp_eq_imm(0);
    a.bt("hdr_ok");
    a.cmp_eq_imm(10);
    a.bt_far("rpc_close_and_exit");
    a.mov_imm(4, 1);
    a.bsr("sys_comm_close");
    a.nop();
    a.bra("usb_connect");
    a.nop();
    a.maybe_flush_lits();

    a.label("hdr_ok");
    // r9 = cmd (u8), r10 = payload_len (u32 BE from bytes 1..5 of req_hdr)
    a.mov_l_lit(1, OFF_REQ_HDR);
    a.add_reg(14, 1);
    a.mov_b_load_postinc(1, 9);
    a.extu_b(9, 9);
    a.mov_imm(10, 0);
    for _ in 0..4 {
        a.mov_b_load_postinc(1, 0);
        a.extu_b(0, 0);
        a.shll8(10);
        a.or_reg(0, 10);
    }

    // Validate payload_len <= MAX_PAYLOAD
    a.mov_l_lit(1, MAX_PAYLOAD);
    a.cmp_hi(1, 10); // T=1 if r10 > MAX_PAYLOAD
    a.bf("payload_len_ok");
    a.mov_imm(4, STATUS_ERR as i8);
    a.mov_reg(9, 5);
    a.mov_imm(6, 0);
    a.mov_imm(7, 0);
    a.bsr("send_resp");
    a.nop();
    a.bra("rpc_sync");
    a.nop();

    a.label("payload_len_ok");
    a.tst_reg(10, 10);
    a.bt("dispatch_cmd");
    // Read r10 payload bytes into code_buf (r14 + OFF_CODE_BUF)
    a.mov_l_lit(4, OFF_CODE_BUF);
    a.add_reg(14, 4);
    a.mov_reg(10, 5);
    a.bsr("sys_comm_readn");
    a.nop();
    a.extu_w(0, 0);
    a.cmp_eq_imm(0);
    a.bt("dispatch_cmd");
    a.cmp_eq_imm(10);
    a.bt_far("rpc_close_and_exit");
    a.mov_imm(4, 1);
    a.bsr("sys_comm_close");
    a.nop();
    a.bra("usb_connect");
    a.nop();
    a.maybe_flush_lits();

    // ---- Command Dispatch (r9 = cmd, r10 = payload_len) ----
    a.label("dispatch_cmd");
    a.mov_reg(9, 0);
    a.cmp_eq_imm(CMD_PING as i8);
    a.bt_far("cmd_ping");
    a.cmp_eq_imm(CMD_READ_MEM as i8);
    a.bt_far("cmd_read_mem");
    a.cmp_eq_imm(CMD_WRITE_MEM as i8);
    a.bt_far("cmd_write_mem");
    a.cmp_eq_imm(CMD_EXEC as i8);
    a.bt_far("cmd_exec");
    a.cmp_eq_imm(CMD_INFO as i8);
    a.bt_far("cmd_info");
    a.mov_l_lit(1, CMD_QUIT as u32);
    a.cmp_eq(1, 9);
    a.bt_far("cmd_quit");

    // Unknown command
    a.mov_imm(4, STATUS_ERR as i8);
    a.mov_reg(9, 5);
    a.mov_imm(6, 0);
    a.mov_imm(7, 0);
    a.bsr("send_resp");
    a.nop();
    a.bra("rpc_sync");
    a.nop();

    // ---- CMD_PING (0x01) ----
    a.label("cmd_ping");
    a.mov_imm(4, STATUS_OK as i8);
    a.mov_imm(5, CMD_PING as i8);
    a.mov_l_lit(6, u32::from_be_bytes(*b"PONG"));
    a.mov_imm(7, 0);
    a.bsr("send_resp");
    a.nop();
    a.bra("rpc_sync");
    a.nop();

    // ---- CMD_QUIT (0xFF) ----
    a.label("cmd_quit");
    a.mov_imm(4, STATUS_OK as i8);
    a.mov_l_lit(5, CMD_QUIT as u32);
    a.mov_imm(6, 0);
    a.mov_imm(7, 0);
    a.bsr("send_resp");
    a.nop();
    a.bra("rpc_close_and_exit");
    a.nop();

    // ---- CMD_INFO (0x05) ----
    a.label("cmd_info");
    a.mov_l_lit(1, OFF_OUT_BUF);
    a.add_reg(14, 1);
    a.mov_imm(0, 1); // version = 1
    a.mov_l_store_disp(0, 1, 0);
    a.mov_l_lit(0, OFF_CODE_BUF);
    a.add_reg(14, 0);
    a.mov_l_store_disp(0, 1, 1); // code_buf
    a.mov_l_lit(0, OFF_OUT_BUF);
    a.add_reg(14, 0);
    a.mov_l_store_disp(0, 1, 2); // out_buf
    a.mov_l_lit(0, OFF_SCRATCH_BUF);
    a.add_reg(14, 0);
    a.mov_l_store_disp(0, 1, 3); // scratch_buf
    a.mov_l_store_disp(15, 1, 4); // current sp
    a.stc_vbr(0);
    a.mov_l_store_disp(0, 1, 5); // current vbr
    a.mov_imm(4, STATUS_OK as i8);
    a.mov_imm(5, CMD_INFO as i8);
    a.mov_imm(6, 0);
    a.mov_imm(7, 24);
    a.bsr("send_resp");
    a.nop();
    a.bra("rpc_sync");
    a.nop();
    a.maybe_flush_lits();

    // ---- CMD_READ_MEM (0x02): payload = addr(u32), width(u16), count(u16) ----
    a.label("cmd_read_mem");
    a.mov_l_lit(1, OFF_CODE_BUF);
    a.add_reg(14, 1);
    a.mov_l_load_disp(1, 0, 2); // r2 = addr
    a.add_imm(1, 4);
    a.mov_w_load_postinc(1, 3);
    a.extu_w(3, 3); // r3 = width (1/2/4)
    a.mov_w_load_postinc(1, 8);
    a.extu_w(8, 8); // r8 = count
    a.mov_l_lit(11, OFF_OUT_BUF);
    a.add_reg(14, 11); // r11 = dst cursor
    a.mov_imm(12, 0); // r12 = total bytes

    a.tst_reg(8, 8);
    a.bt("read_mem_done");

    a.mov_reg(3, 0);
    a.cmp_eq_imm(1);
    a.bt("read_mem_1");
    a.cmp_eq_imm(2);
    a.bt("read_mem_2");
    a.cmp_eq_imm(4);
    a.bt("read_mem_4");
    // Bad width
    a.mov_imm(4, STATUS_ERR as i8);
    a.mov_imm(5, CMD_READ_MEM as i8);
    a.mov_imm(6, 0);
    a.mov_imm(7, 0);
    a.bsr("send_resp");
    a.nop();
    a.bra("rpc_sync");
    a.nop();

    a.label("read_mem_1");
    a.mov_reg(8, 12);
    a.label("read_mem_1_lp");
    a.mov_b_load_postinc(2, 0);
    a.mov_b_store(0, 11);
    a.add_imm(11, 1);
    a.dt(8);
    a.bf("read_mem_1_lp");
    a.bra("read_mem_done");
    a.nop();

    a.label("read_mem_2");
    a.mov_reg(8, 12);
    a.shll(12);
    a.label("read_mem_2_lp");
    a.mov_w_load_postinc(2, 0);
    a.mov_w_store(0, 11);
    a.add_imm(11, 2);
    a.dt(8);
    a.bf("read_mem_2_lp");
    a.bra("read_mem_done");
    a.nop();

    a.label("read_mem_4");
    a.mov_reg(8, 12);
    a.shll2(12);
    a.label("read_mem_4_lp");
    a.mov_l_load_postinc(2, 0);
    a.mov_l_store(0, 11);
    a.add_imm(11, 4);
    a.dt(8);
    a.bf("read_mem_4_lp");

    a.label("read_mem_done");
    a.mov_imm(4, STATUS_OK as i8);
    a.mov_imm(5, CMD_READ_MEM as i8);
    a.mov_imm(6, 0);
    a.mov_reg(12, 7);
    a.bsr("send_resp");
    a.nop();
    a.bra("rpc_sync");
    a.nop();
    a.maybe_flush_lits();

    // ---- CMD_WRITE_MEM (0x03): payload = addr(u32), width(u16), count(u16), data... ----
    a.label("cmd_write_mem");
    a.mov_l_lit(1, OFF_CODE_BUF);
    a.add_reg(14, 1);
    a.mov_l_load_disp(1, 0, 2); // r2 = addr
    a.add_imm(1, 4);
    a.mov_w_load_postinc(1, 3);
    a.extu_w(3, 3); // r3 = width
    a.mov_w_load_postinc(1, 8);
    a.extu_w(8, 8); // r8 = count, r1 now points at data

    a.tst_reg(8, 8);
    a.bt("write_mem_done");
    a.mov_reg(3, 0);
    a.cmp_eq_imm(1);
    a.bt("write_mem_1");
    a.cmp_eq_imm(2);
    a.bt("write_mem_2");
    a.cmp_eq_imm(4);
    a.bt("write_mem_4");
    a.mov_imm(4, STATUS_ERR as i8);
    a.mov_imm(5, CMD_WRITE_MEM as i8);
    a.mov_imm(6, 0);
    a.mov_imm(7, 0);
    a.bsr("send_resp");
    a.nop();
    a.bra("rpc_sync");
    a.nop();

    a.label("write_mem_1");
    a.mov_b_load_postinc(1, 0);
    a.mov_b_store(0, 2);
    a.add_imm(2, 1);
    a.dt(8);
    a.bf("write_mem_1");
    a.bra("write_mem_done");
    a.nop();

    a.label("write_mem_2");
    a.mov_w_load_postinc(1, 0);
    a.mov_w_store(0, 2);
    a.add_imm(2, 2);
    a.dt(8);
    a.bf("write_mem_2");
    a.bra("write_mem_done");
    a.nop();

    a.label("write_mem_4");
    a.mov_l_load_postinc(1, 0);
    a.mov_l_store(0, 2);
    a.add_imm(2, 4);
    a.dt(8);
    a.bf("write_mem_4");

    a.label("write_mem_done");
    a.mov_imm(4, STATUS_OK as i8);
    a.mov_imm(5, CMD_WRITE_MEM as i8);
    a.mov_imm(6, 0);
    a.mov_imm(7, 0);
    a.bsr("send_resp");
    a.nop();
    a.bra("rpc_sync");
    a.nop();
    a.maybe_flush_lits();

    // ---- CMD_EXEC (0x04): payload = flags(u32), out_len(u32), code... ----
    a.label("cmd_exec");
    a.mov_l_label(4, "banner_exec");
    a.mov_imm(5, 24);
    a.bsr("draw_banner");
    a.nop();
    a.bsr("sys_put_disp_dd");
    a.nop();

    // Load flags and out_len (clamp out_len <= MAX_OUT)
    a.mov_l_lit(1, OFF_CODE_BUF);
    a.add_reg(14, 1);
    a.mov_l_load_disp(1, 0, 8); // r8 = flags
    a.mov_l_load_disp(1, 1, 9); // r9 = out_len
    a.mov_l_lit(2, MAX_OUT);
    a.cmp_hi(2, 9);
    a.bf("exec_outlen_ok");
    a.mov_reg(2, 9);
    a.label("exec_outlen_ok");
    // Save out_len and flags in workspace
    a.mov_l_lit(1, OFF_OUT_LEN);
    a.add_reg(14, 1);
    a.mov_l_store(9, 1);
    a.mov_l_lit(1, OFF_FLAGS);
    a.add_reg(14, 1);
    a.mov_l_store(8, 1);

    // Zero out_buf (4096 bytes = 1024 u32 words)
    a.mov_l_lit(1, OFF_OUT_BUF);
    a.add_reg(14, 1);
    a.mov_l_lit(2, MAX_OUT / 4);
    a.mov_imm(0, 0);
    a.label("exec_zero_out");
    a.mov_l_store(0, 1);
    a.add_imm(1, 4);
    a.dt(2);
    a.bf("exec_zero_out");

    // Flush D-cache (OCBP) over out_buf + scratch_buf + code_buf (0x0800..0x5700)
    // and invalidate I-cache (ICBI) over code_buf (0x2000..0x5700)
    a.mov_l_lit(1, OFF_OUT_BUF);
    a.add_reg(14, 1);
    a.mov_l_lit(2, (0x5700 - OFF_OUT_BUF) / 32);
    a.label("exec_ocbp");
    a.ocbp(1);
    a.add_imm(1, 32);
    a.dt(2);
    a.bf("exec_ocbp");

    a.mov_l_lit(1, OFF_CODE_BUF);
    a.add_reg(14, 1);
    a.mov_l_lit(2, (0x5700 - OFF_CODE_BUF) / 32);
    a.label("exec_icbi");
    a.icbi(1);
    a.add_imm(1, 32);
    a.dt(2);
    a.bf("exec_icbi");
    a.synco();

    // Pre-touch RPC.g1a's code page (0x0030_0000; entire add-in fits within 1x 4 KiB page)
    a.mov_l_lit(0, 0x0030_0000u32);
    a.mov_b_load(0, 1);
    a.maybe_flush_lits();

    // r11 = exc_p2 = r14 | 0x2000_0000
    a.mov_reg(14, 11);
    a.mov_l_lit(0, 0x2000_0000);
    a.or_reg(0, 11);

    // Clear exc_p2[0..5] and exc_p2[7] (FAULT_FLAG = 0)
    a.mov_imm(0, 0);
    for i in 0..5u16 {
        a.mov_l_store_disp(0, 11, i);
    }
    a.mov_l_store_disp(0, 11, 7);

    // Set exc_p2[5] = exec_fault_ret, exc_p2[6] = CLEAN_SR ((sr & !0x3000_0000) | 0x4000_00F0)
    a.mov_l_label(0, "exec_fault_ret");
    a.mov_l_store_disp(0, 11, 5);
    a.stc_sr(0);
    a.mov_l_lit(1, !0x3000_0000u32);
    a.and_reg(1, 0);
    a.mov_l_lit(1, 0x4000_00F0);
    a.or_reg(1, 0);
    a.mov_l_store_disp(0, 11, 6);

    // Save r15, r14..r8 into exc_p2[8..16], and pr, gbr, vbr, sr into exc_p2[16..20]
    a.mov_l_store_disp(15, 11, 8);
    a.mov_l_store_disp(14, 11, 9);
    a.mov_l_store_disp(13, 11, 10);
    a.mov_l_store_disp(12, 11, 11);
    a.mov_l_store_disp(11, 11, 12);
    a.mov_l_store_disp(10, 11, 13);
    a.mov_l_store_disp(9, 11, 14);
    a.mov_l_store_disp(8, 11, 15);
    // Use r1 = exc_p2 + 64 for [16..20]
    a.mov_reg(11, 1);
    a.add_imm(1, 64);
    a.sts_pr(0);
    a.mov_l_store_disp(0, 1, 0);
    a.stc_gbr(0);
    a.mov_l_store_disp(0, 1, 1);
    a.stc_vbr(0);
    a.mov_l_store_disp(0, 1, 2);
    a.stc_sr(0);
    a.mov_l_store_disp(0, 1, 3);
    a.maybe_flush_lits();

    // Compute code_entry in r7 = (r14 + OFF_CODE_BUF + 8) | (uncached ? 0x2000_0000 : 0)
    a.mov_l_lit(7, OFF_CODE_BUF + 8);
    a.add_reg(14, 7);
    a.mov_imm(0, EXEC_FLAG_UNCACHED as i8);
    a.tst_reg(8, 0);
    a.bt("exec_cached");
    a.mov_l_lit(0, 0x2000_0000);
    a.or_reg(0, 7);
    a.label("exec_cached");

    // Prepare call arguments: r4 = out_buf, r5 = out_len, r6 = scratch_buf, r7 = code_entry
    a.mov_l_lit(4, OFF_OUT_BUF);
    a.add_reg(14, 4);
    a.mov_reg(9, 5);
    a.mov_l_lit(6, OFF_SCRATCH_BUF);
    a.add_reg(14, 6);

    // If EXEC_FLAG_CATCH_EXC is set, install VBR = vbr_p2, GBR = exc_p2, SR = CLEAN_SR
    a.mov_imm(0, EXEC_FLAG_CATCH_EXC as i8);
    a.tst_reg(8, 0);
    a.bt("exec_call_now");
    a.mov_l_lit(2, OFF_VBR_BASE);
    a.add_reg(14, 2);
    a.mov_l_lit(0, 0x2000_0000);
    a.or_reg(0, 2); // r2 = vbr_p2
    a.mov_l_load_disp(11, 6, 3); // r3 = CLEAN_SR
    a.ldc_sr(3);
    a.ldc_vbr(2);
    a.ldc_gbr(11);

    a.label("exec_call_now");
    a.jsr(7);
    a.nop();

    // Normal return! Save r0 (snippet return value) in r2, locate exc_p2 via r11 (callee-saved)
    a.mov_reg(0, 2);
    a.mov_reg(11, 1);
    a.bra("exec_restore");
    a.nop();

    // Fault return via RTE! Only reachable when CATCH_EXC was active, so GBR == exc_p2!
    a.label("exec_fault_ret");
    a.stc_gbr(1); // r1 = exc_p2
    a.mov_imm(2, 0);

    // Restore SP, r8..r14, pr, gbr, vbr, sr from exc_p2 (r1)
    a.label("exec_restore");
    a.mov_l_load_disp(1, 8, 15);
    a.mov_l_load_disp(1, 9, 14);
    a.mov_l_load_disp(1, 10, 13);
    a.mov_l_load_disp(1, 11, 12);
    a.mov_l_load_disp(1, 12, 11);
    a.mov_l_load_disp(1, 13, 10);
    a.mov_l_load_disp(1, 14, 9);
    a.mov_l_load_disp(1, 15, 8);
    a.mov_reg(1, 3);
    a.add_imm(3, 64);
    a.mov_l_load_disp(3, 0, 0);
    a.lds_pr(0);
    a.mov_l_load_disp(3, 1, 0);
    a.ldc_gbr(0);
    a.mov_l_load_disp(3, 2, 0);
    a.ldc_vbr(0);
    a.mov_l_load_disp(3, 3, 0);
    a.ldc_sr(0);
    a.maybe_flush_lits();

    // Check FAULT_FLAG = exc_p2[7] (r1 still = exc_p2, r2 = snippet return value)
    a.mov_l_load_disp(1, 7, 0);
    a.tst_reg(0, 0);
    a.bf("exec_send_fault");

    // Normal EXEC completion: send out_buf[0..out_len]
    a.mov_reg(2, 12); // preserve ret_val across draw_banner/put_disp
    a.mov_l_label(4, "banner_ready");
    a.mov_imm(5, 24);
    a.bsr("draw_banner");
    a.nop();
    a.bsr("sys_put_disp_dd");
    a.nop();

    a.mov_l_lit(1, OFF_OUT_LEN);
    a.add_reg(14, 1);
    a.mov_l_load(1, 7); // r7 = out_len
    a.mov_imm(4, STATUS_OK as i8);
    a.mov_imm(5, CMD_EXEC as i8);
    a.mov_reg(12, 6); // ret_val
    a.bsr("send_resp");
    a.nop();
    a.bra("rpc_sync");
    a.nop();

    // Fault caught during EXEC: copy exc_p2[0..5] (20 bytes) to out_buf[0..20] and send STATUS_EXEC_EXCEPTION
    a.label("exec_send_fault");
    a.mov_l_lit(3, OFF_OUT_BUF);
    a.add_reg(14, 3);
    for i in 0..5u16 {
        a.mov_l_load_disp(1, i, 0);
        a.mov_l_store_disp(0, 3, i);
    }
    a.mov_l_load_disp(1, 0, 12); // r12 = EXPEVT
    a.mov_l_label(4, "banner_fault");
    a.mov_imm(5, 24);
    a.bsr("draw_banner");
    a.nop();
    a.bsr("sys_put_disp_dd");
    a.nop();

    a.mov_imm(4, STATUS_EXEC_EXCEPTION as i8);
    a.mov_imm(5, CMD_EXEC as i8);
    a.mov_reg(12, 6); // ret_val = EXPEVT
    a.mov_imm(7, 20); // 5 u32 words: EXPEVT, TEA, SPC, SSR, TRA
    a.bsr("send_resp");
    a.nop();
    a.bra("rpc_sync");
    a.nop();
    a.maybe_flush_lits();

    // ---- Clean Exit ----
    a.label("rpc_close_and_exit");
    a.mov_imm(4, 1);
    a.bsr("sys_comm_close");
    a.nop();

    a.label("rpc_exit");
    a.mov_l_lit(0, FRAME_SIZE);
    a.add_reg(0, 15);
    for r in (8..=14).rev() {
        a.mov_l_load_postinc(15, r);
    }
    a.lds_l_pr_pop(15);
    a.rts();
    a.nop();
    a.maybe_flush_lits();

    // ---- Helper: send_resp(r4=status, r5=cmd, r6=ret_val, r7=payload_len) ----
    // Sends 16-byte response header from r14+OFF_RESP_HDR, then payload_len bytes from r14+OFF_OUT_BUF.
    a.label("send_resp");
    a.sts_l_pr_push(15);
    a.mov_l_push(7, 15);
    a.mov_l_lit(1, OFF_RESP_HDR);
    a.add_reg(14, 1);
    a.mov_l_lit(0, u32::from_be_bytes(RESP_MAGIC));
    a.mov_l_store_disp(0, 1, 0); // "SHOK"
    a.mov_reg(4, 0);
    a.mov_b_store_disp_r0(1, 4); // status
    a.mov_reg(5, 0);
    a.mov_b_store_disp_r0(1, 5); // cmd
    a.mov_imm(0, 0);
    a.mov_w_store_disp_r0(1, 3); // reserved u16 at offset +6 (disp=3*2)
    a.mov_l_store_disp(6, 1, 2); // ret_val at +8
    a.mov_l_store_disp(7, 1, 3); // payload_len at +12
    a.mov_reg(1, 4);
    a.mov_imm(5, 16);
    a.bsr("sys_comm_writen");
    a.nop();
    a.mov_l_load_postinc(15, 7);
    a.tst_reg(7, 7);
    a.bt("send_resp_done");
    a.mov_l_lit(4, OFF_OUT_BUF);
    a.add_reg(14, 4);
    a.mov_reg(7, 5);
    a.bsr("sys_comm_writen");
    a.nop();
    a.label("send_resp_done");
    a.lds_l_pr_pop(15);
    a.rts();
    a.nop();
    a.maybe_flush_lits();

    // ---- Helper: draw_banner(r4=src_128B, r5=y_row) ----
    a.label("draw_banner");
    a.sts_l_pr_push(15);
    a.mov_l_push(4, 15);
    a.mov_l_push(5, 15);
    a.bsr("sys_get_vram");
    a.nop();
    a.mov_l_load_postinc(15, 5);
    a.mov_l_load_postinc(15, 4);
    // dst = vram + y_row * 16
    a.shll2(5);
    a.shll2(5);
    a.add_reg(5, 0); // r0 = dst
    a.mov_l_lit(2, 128);
    a.label("draw_banner_lp");
    a.mov_b_load_postinc(4, 1);
    a.mov_b_store(1, 0);
    a.add_imm(0, 1);
    a.dt(2);
    a.bf("draw_banner_lp");
    a.lds_l_pr_pop(15);
    a.rts();
    a.nop();
    a.maybe_flush_lits();

    // ---- Casio OS Syscall Trampolines (OS 02.09.0000 verified) ----
    a.flush_lits_raw();
    for &(label, syscall_id) in &[
        ("sys_put_disp_dd", 0x0028u32),
        ("sys_get_vram", 0x0135),
        ("sys_all_clr_vram", 0x0143),
        ("sys_comm_open", 0x028D),
        ("sys_comm_close", 0x028E),
        ("sys_comm_read1", 0x0290),
        ("sys_comm_readn", 0x0292),
        ("sys_comm_writen", 0x0293),
    ] {
        a.label(label);
        a.mov_l_lit(2, 0x8001_0070);
        a.mov_l_lit(0, syscall_id);
        a.jmp(2);
        a.nop();
        a.flush_lits_raw();
    }

    // ---- Static data blobs (exception handler + pre-rendered LCD status banners) ----
    a.label("exc_handler_blob");
    a.emit_bytes_aligned(&exc_handler_bytes);

    a.label("banner_title");
    a.emit_bytes_aligned(&render_strip("SH7305 USB RPC V1", true));
    a.label("banner_wait");
    a.emit_bytes_aligned(&render_strip("WAIT USB...", false));
    a.label("banner_ready");
    a.emit_bytes_aligned(&render_strip("READY (USB)", false));
    a.label("banner_exec");
    a.emit_bytes_aligned(&render_strip("EXECUTING...", false));
    a.label("banner_fault");
    a.emit_bytes_aligned(&render_strip("FAULT CAUGHT", false));
    a.label("banner_hint");
    a.emit_bytes_aligned(&render_strip("AC/ON = EXIT", false));

    let code = a.finish(G1A_CODE_VADDR);
    assert!(
        0x200 + code.len() <= 0x1000,
        "RPC.g1a exceeded 1x 4 KiB page ({} bytes); update page pre-touch loop",
        0x200 + code.len()
    );

    // ---- Build 512-byte G1A header + code ----
    let total_size = (0x200 + code.len()) as u32;
    let mut g1a = vec![0u8; 0x200 + code.len()];

    let mut hdr_inv = [0xFFu8; 0x20];
    hdr_inv[0..8].copy_from_slice(b"USBPower");
    hdr_inv[8..14].copy_from_slice(&[0xF3, 0x00, 0x10, 0x00, 0x10, 0x00]);
    hdr_inv[0x0E] = total_size.wrapping_add(0x41) as u8;
    hdr_inv[0x0F] = 0x01;
    hdr_inv[0x10..0x14].copy_from_slice(&total_size.to_be_bytes());
    hdr_inv[0x14] = total_size.wrapping_add(0xB8) as u8;
    for i in 0..0x20 {
        g1a[i] = hdr_inv[i] ^ 0xFF;
    }

    g1a[0x20..0x24].copy_from_slice(b"@RPC");
    g1a[0x2B] = 0x01;
    g1a[0x30..0x3A].copy_from_slice(b"01.00.0000");
    g1a[0x3C..0x4A].copy_from_slice(b"2026.1221.0000");
    // Crisp 30x18 icon (bordered "R" box)
    for row in 0..18usize {
        let off = 0x4C + row * 4;
        let bits: u32 = match row {
            0 | 17 => 0xFFFF_FFFC,
            1 | 16 => 0x8000_0004,
            4 | 5 => 0x83FF_0004,
            6..=8 => 0x8303_0004,
            9 | 10 => 0x83FF_0004,
            11 => 0x8330_0004,
            12 => 0x8318_0004,
            13 => 0x830C_0004,
            14 => 0x8306_0004,
            _ => 0x8000_0004,
        };
        g1a[off..off + 4].copy_from_slice(&bits.to_be_bytes());
    }
    g1a[0x1F0..0x1F4].copy_from_slice(&total_size.to_be_bytes());
    g1a[0x200..].copy_from_slice(&code);

    // G1A header checksum at 0x16..0x18 (inverted 16-bit BE sum of 0x300..0x310)
    if g1a.len() >= 0x310 {
        let sum: u16 = (0x300..0x310).step_by(2).fold(0u16, |acc, off| {
            acc.wrapping_add(u16::from_be_bytes([g1a[off], g1a[off + 1]]))
        });
        let raw_cksum = (!sum).to_be_bytes();
        g1a[0x16] = raw_cksum[0];
        g1a[0x17] = raw_cksum[1];
    }

    g1a
}

// ---------------------------------------------------------------------------
// Dynamic libusb-1.0 client (zero Cargo dependencies, works inside nix develop)
// ---------------------------------------------------------------------------

const CASIO_VID: u16 = 0x07CF;
const CASIO_PID: u16 = 0x6101;

#[repr(C)]
struct LibusbDeviceDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    bcd_usb: u16,
    b_device_class: u8,
    b_device_sub_class: u8,
    b_device_protocol: u8,
    b_max_packet_size0: u8,
    id_vendor: u16,
    id_product: u16,
    bcd_device: u16,
    i_manufacturer: u8,
    i_product: u8,
    i_serial_number: u8,
    b_num_configurations: u8,
}

#[repr(C)]
struct LibusbEndpointDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    b_endpoint_address: u8,
    bm_attributes: u8,
    w_max_packet_size: u16,
    b_interval: u8,
    b_refresh: u8,
    b_synch_address: u8,
    extra: *const u8,
    extra_length: c_int,
}

#[repr(C)]
struct LibusbInterfaceDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    b_interface_number: u8,
    b_alternate_setting: u8,
    b_num_endpoints: u8,
    b_interface_class: u8,
    b_interface_sub_class: u8,
    b_interface_protocol: u8,
    i_interface: u8,
    endpoint: *const LibusbEndpointDescriptor,
    extra: *const u8,
    extra_length: c_int,
}

#[repr(C)]
struct LibusbInterface {
    altsetting: *const LibusbInterfaceDescriptor,
    num_altsetting: c_int,
}

#[repr(C)]
struct LibusbConfigDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    w_total_length: u16,
    b_num_interfaces: u8,
    b_configuration_value: u8,
    i_configuration: u8,
    bm_attributes: u8,
    max_power: u8,
    interface: *const LibusbInterface,
    extra: *const u8,
    extra_length: c_int,
}

const RTLD_NOW: c_int = 2;

unsafe extern "C" {
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

struct LibusbApi {
    init: unsafe extern "C" fn(*mut *mut c_void) -> c_int,
    exit: unsafe extern "C" fn(*mut c_void),
    get_device_list: unsafe extern "C" fn(*mut c_void, *mut *mut *mut c_void) -> isize,
    free_device_list: unsafe extern "C" fn(*mut *mut c_void, c_int),
    get_device_descriptor: unsafe extern "C" fn(*mut c_void, *mut LibusbDeviceDescriptor) -> c_int,
    get_active_config_descriptor:
        unsafe extern "C" fn(*mut c_void, *mut *mut LibusbConfigDescriptor) -> c_int,
    free_config_descriptor: unsafe extern "C" fn(*mut LibusbConfigDescriptor),
    open: unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> c_int,
    close: unsafe extern "C" fn(*mut c_void),
    claim_interface: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    release_interface: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    control_transfer:
        unsafe extern "C" fn(*mut c_void, u8, u8, u16, u16, *mut c_uchar, u16, c_uint) -> c_int,
    bulk_transfer: unsafe extern "C" fn(
        *mut c_void,
        c_uchar,
        *mut c_uchar,
        c_int,
        *mut c_int,
        c_uint,
    ) -> c_int,
    error_name: unsafe extern "C" fn(c_int) -> *const c_char,
}

impl LibusbApi {
    fn load() -> Result<Self, String> {
        let mut candidates: Vec<String> = Vec::new();
        if let Ok(p) = env::var("LIBUSB_PATH") {
            candidates.push(p);
        }
        // Query pkg-config inside nix develop
        if let Ok(out) = process::Command::new("pkg-config")
            .args(["--variable=libdir", "libusb-1.0"])
            .output()
            && out.status.success()
        {
            let dir = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !dir.is_empty() {
                candidates.push(format!("{dir}/libusb-1.0.dylib"));
                candidates.push(format!("{dir}/libusb-1.0.0.dylib"));
                candidates.push(format!("{dir}/libusb-1.0.so.0"));
                candidates.push(format!("{dir}/libusb-1.0.so"));
            }
        }
        candidates.extend([
            "libusb-1.0.0.dylib".to_string(),
            "libusb-1.0.dylib".to_string(),
            "/opt/homebrew/lib/libusb-1.0.dylib".to_string(),
            "/usr/local/lib/libusb-1.0.dylib".to_string(),
            "libusb-1.0.so.0".to_string(),
            "libusb-1.0.so".to_string(),
        ]);

        let mut handle = std::ptr::null_mut();
        for c in &candidates {
            let Ok(cs) = CString::new(c.as_str()) else {
                continue;
            };
            let h = unsafe { dlopen(cs.as_ptr(), RTLD_NOW) };
            if !h.is_null() {
                handle = h;
                break;
            }
        }
        if handle.is_null() {
            return Err(
                "Could not load libusb-1.0 (run inside `nix develop` or set LIBUSB_PATH)"
                    .to_string(),
            );
        }

        macro_rules! sym {
            ($name:literal) => {{
                let cs = CString::new($name).unwrap();
                let ptr = unsafe { dlsym(handle, cs.as_ptr()) };
                if ptr.is_null() {
                    return Err(format!("missing libusb symbol: {}", $name));
                }
                #[allow(clippy::missing_transmute_annotations)]
                unsafe {
                    std::mem::transmute(ptr)
                }
            }};
        }

        Ok(Self {
            init: sym!("libusb_init"),
            exit: sym!("libusb_exit"),
            get_device_list: sym!("libusb_get_device_list"),
            free_device_list: sym!("libusb_free_device_list"),
            get_device_descriptor: sym!("libusb_get_device_descriptor"),
            get_active_config_descriptor: sym!("libusb_get_active_config_descriptor"),
            free_config_descriptor: sym!("libusb_free_config_descriptor"),
            open: sym!("libusb_open"),
            close: sym!("libusb_close"),
            claim_interface: sym!("libusb_claim_interface"),
            release_interface: sym!("libusb_release_interface"),
            control_transfer: sym!("libusb_control_transfer"),
            bulk_transfer: sym!("libusb_bulk_transfer"),
            error_name: sym!("libusb_error_name"),
        })
    }

    fn err_str(&self, code: c_int) -> String {
        unsafe {
            let p = (self.error_name)(code);
            if p.is_null() {
                format!("error {code}")
            } else {
                format!("{} ({code})", CStr::from_ptr(p).to_string_lossy())
            }
        }
    }
}

struct UsbRpcClient {
    api: LibusbApi,
    ctx: *mut c_void,
    dev_handle: *mut c_void,
    iface: c_int,
    ep_in: u8,
    ep_out: u8,
    rx_buf: Vec<u8>,
    rx_pos: usize,
}

impl Drop for UsbRpcClient {
    fn drop(&mut self) {
        unsafe {
            if !self.dev_handle.is_null() {
                let _ = (self.api.release_interface)(self.dev_handle, self.iface);
                (self.api.close)(self.dev_handle);
            }
            if !self.ctx.is_null() {
                (self.api.exit)(self.ctx);
            }
        }
    }
}

struct RpcResponse {
    status: u8,
    cmd: u8,
    ret_val: u32,
    payload: Vec<u8>,
}

impl UsbRpcClient {
    fn open() -> Result<Self, String> {
        let mut last_err = String::new();
        for attempt in 0..8 {
            match Self::open_once() {
                Ok(c) => return Ok(c),
                Err(e) => {
                    last_err = e;
                    if attempt < 7 && last_err.contains("No Casio") {
                        std::thread::sleep(std::time::Duration::from_millis(250));
                        continue;
                    }
                    break;
                }
            }
        }
        Err(last_err)
    }

    fn open_once() -> Result<Self, String> {
        let api = LibusbApi::load()?;
        let mut ctx = std::ptr::null_mut();
        let rc = unsafe { (api.init)(&mut ctx) };
        if rc != 0 {
            return Err(format!("libusb_init failed: {}", api.err_str(rc)));
        }

        let mut list = std::ptr::null_mut();
        let n = unsafe { (api.get_device_list)(ctx, &mut list) };
        if n < 0 {
            unsafe { (api.exit)(ctx) };
            return Err(format!(
                "libusb_get_device_list failed: {}",
                api.err_str(n as c_int)
            ));
        }

        let mut found: Option<(*mut c_void, c_int, u8, u8)> = None;
        for i in 0..n {
            let dev = unsafe { *list.offset(i) };
            let mut desc = std::mem::MaybeUninit::<LibusbDeviceDescriptor>::zeroed();
            if unsafe { (api.get_device_descriptor)(dev, desc.as_mut_ptr()) } != 0 {
                continue;
            }
            let desc = unsafe { desc.assume_init() };
            if desc.id_vendor != CASIO_VID || desc.id_product != CASIO_PID {
                continue;
            }
            let mut cfg_ptr = std::ptr::null_mut();
            if unsafe { (api.get_active_config_descriptor)(dev, &mut cfg_ptr) } != 0
                || cfg_ptr.is_null()
            {
                continue;
            }
            let cfg = unsafe { &*cfg_ptr };
            let mut ep_in = 0u8;
            let mut ep_out = 0u8;
            let mut iface_num = 0 as c_int;
            for iface_idx in 0..cfg.b_num_interfaces as usize {
                let iface = unsafe { &*cfg.interface.add(iface_idx) };
                if iface.num_altsetting <= 0 {
                    continue;
                }
                let alt = unsafe { &*iface.altsetting };
                for ep_idx in 0..alt.b_num_endpoints as usize {
                    let ep = unsafe { &*alt.endpoint.add(ep_idx) };
                    if (ep.bm_attributes & 0x03) == 2 {
                        if (ep.b_endpoint_address & 0x80) != 0 {
                            ep_in = ep.b_endpoint_address;
                        } else {
                            ep_out = ep.b_endpoint_address;
                        }
                        iface_num = alt.b_interface_number as c_int;
                    }
                }
            }
            unsafe { (api.free_config_descriptor)(cfg_ptr) };
            if ep_in != 0 && ep_out != 0 {
                let mut h = std::ptr::null_mut();
                let orc = unsafe { (api.open)(dev, &mut h) };
                if orc != 0 {
                    unsafe {
                        (api.free_device_list)(list, 1);
                        (api.exit)(ctx);
                    }
                    return Err(format!(
                        "libusb_open(07cf:6101) failed: {}",
                        api.err_str(orc)
                    ));
                }
                found = Some((h, iface_num, ep_in, ep_out));
                break;
            }
        }
        unsafe { (api.free_device_list)(list, 1) };

        let Some((dev_handle, iface, ep_in, ep_out)) = found else {
            unsafe { (api.exit)(ctx) };
            return Err(
                "No Casio fx-9860GII (07cf:6101) found on USB. Launch @RPC on the calculator and plug in USB."
                    .to_string(),
            );
        };

        let crc = unsafe { (api.claim_interface)(dev_handle, iface) };
        if crc != 0 {
            unsafe {
                (api.close)(dev_handle);
                (api.exit)(ctx);
            }
            return Err(format!(
                "libusb_claim_interface failed: {}",
                api.err_str(crc)
            ));
        }

        // Casio CESG502 vendor-specific interface request 0x01 (same handshake as cahute)
        let ctrl_rc = unsafe {
            (api.control_transfer)(
                dev_handle,
                0x41,
                0x01,
                0x0000,
                iface as u16,
                std::ptr::null_mut(),
                0,
                500,
            )
        };
        if ctrl_rc < 0 {
            eprintln!(
                "Note: CESG502 vendor control request 0x01 returned {} (continuing)",
                api.err_str(ctrl_rc)
            );
        }

        Ok(Self {
            api,
            ctx,
            dev_handle,
            iface,
            ep_in,
            ep_out,
            rx_buf: Vec::new(),
            rx_pos: 0,
        })
    }

    fn write_all(&mut self, data: &[u8]) -> Result<(), String> {
        let mut off = 0;
        while off < data.len() {
            let chunk = (data.len() - off).min(512);
            let mut transferred: c_int = 0;
            let rc = unsafe {
                (self.api.bulk_transfer)(
                    self.dev_handle,
                    self.ep_out,
                    data.as_ptr().add(off) as *mut c_uchar,
                    chunk as c_int,
                    &mut transferred,
                    5000,
                )
            };
            if rc != 0 {
                return Err(format!("USB bulk OUT failed: {}", self.api.err_str(rc)));
            }
            if transferred <= 0 {
                return Err("USB bulk OUT transferred 0 bytes".to_string());
            }
            off += transferred as usize;
        }
        Ok(())
    }

    fn read_exact(&mut self, out: &mut [u8], timeout_ms: u32) -> Result<(), String> {
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms as u64);
        let mut filled = 0;
        while filled < out.len() {
            if self.rx_pos < self.rx_buf.len() {
                let avail = self.rx_buf.len() - self.rx_pos;
                let take = avail.min(out.len() - filled);
                out[filled..filled + take]
                    .copy_from_slice(&self.rx_buf[self.rx_pos..self.rx_pos + take]);
                self.rx_pos += take;
                filled += take;
                continue;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return Err(format!(
                    "USB bulk IN timed out after {filled}/{} bytes (device only sent ZLPs)",
                    out.len()
                ));
            }
            let rem_ms = deadline
                .duration_since(now)
                .as_millis()
                .clamp(1, u32::MAX as u128) as u32;
            let mut tmp = [0u8; 512];
            let mut transferred: c_int = 0;
            let rc = unsafe {
                (self.api.bulk_transfer)(
                    self.dev_handle,
                    self.ep_in,
                    tmp.as_mut_ptr(),
                    tmp.len() as c_int,
                    &mut transferred,
                    rem_ms,
                )
            };
            if rc != 0 {
                return Err(format!(
                    "USB bulk IN failed after {filled}/{} bytes: {}",
                    out.len(),
                    self.api.err_str(rc)
                ));
            }
            if transferred > 0 {
                self.rx_buf.clear();
                self.rx_buf.extend_from_slice(&tmp[..transferred as usize]);
                self.rx_pos = 0;
            }
        }
        Ok(())
    }

    fn call(&mut self, cmd: u8, payload: &[u8], timeout_ms: u32) -> Result<RpcResponse, String> {
        let mut req = Vec::with_capacity(9 + payload.len());
        req.extend_from_slice(&REQ_MAGIC);
        req.push(cmd);
        req.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        req.extend_from_slice(payload);
        self.write_all(&req)?;

        let mut hdr = [0u8; 16];
        self.read_exact(&mut hdr, timeout_ms)?;
        if hdr[0..4] != RESP_MAGIC {
            return Err(format!("Bad response magic: {:02X?}", &hdr[0..4]));
        }
        let status = hdr[4];
        let resp_cmd = hdr[5];
        let ret_val = u32::from_be_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
        let payload_len = u32::from_be_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]) as usize;
        let mut resp_payload = vec![0u8; payload_len];
        if payload_len > 0 {
            self.read_exact(&mut resp_payload, timeout_ms)?;
        }
        Ok(RpcResponse {
            status,
            cmd: resp_cmd,
            ret_val,
            payload: resp_payload,
        })
    }

    fn ping(&mut self) -> Result<u32, String> {
        let r = self.call(CMD_PING, &[], 5000)?;
        if r.status != STATUS_OK {
            return Err(format!("PING failed: status={}", r.status));
        }
        Ok(r.ret_val)
    }

    fn info(&mut self) -> Result<[u32; 6], String> {
        let r = self.call(CMD_INFO, &[], 5000)?;
        if r.status != STATUS_OK || r.payload.len() != 24 {
            return Err(format!(
                "INFO failed: status={} len={}",
                r.status,
                r.payload.len()
            ));
        }
        let mut out = [0u32; 6];
        for (i, chunk) in r.payload.as_chunks::<4>().0.iter().enumerate() {
            out[i] = u32::from_be_bytes(*chunk);
        }
        Ok(out)
    }

    fn read_mem(&mut self, addr: u32, width: u16, count: u16) -> Result<Vec<u8>, String> {
        let mut p = Vec::with_capacity(8);
        p.extend_from_slice(&addr.to_be_bytes());
        p.extend_from_slice(&width.to_be_bytes());
        p.extend_from_slice(&count.to_be_bytes());
        let r = self.call(CMD_READ_MEM, &p, 5000)?;
        if r.status != STATUS_OK {
            return Err(format!("READ_MEM failed: status={}", r.status));
        }
        Ok(r.payload)
    }

    fn write_mem(&mut self, addr: u32, width: u16, data: &[u8]) -> Result<(), String> {
        assert_eq!(data.len() % (width as usize), 0);
        let count = (data.len() / (width as usize)) as u16;
        let mut p = Vec::with_capacity(8 + data.len());
        p.extend_from_slice(&addr.to_be_bytes());
        p.extend_from_slice(&width.to_be_bytes());
        p.extend_from_slice(&count.to_be_bytes());
        p.extend_from_slice(data);
        let r = self.call(CMD_WRITE_MEM, &p, 5000)?;
        if r.status != STATUS_OK {
            return Err(format!("WRITE_MEM failed: status={}", r.status));
        }
        Ok(())
    }

    fn exec(&mut self, flags: u32, out_len: u32, code: &[u8]) -> Result<RpcResponse, String> {
        let mut p = Vec::with_capacity(8 + code.len());
        p.extend_from_slice(&flags.to_be_bytes());
        p.extend_from_slice(&out_len.to_be_bytes());
        p.extend_from_slice(code);
        self.call(CMD_EXEC, &p, 15_000)
    }

    fn quit(&mut self) -> Result<(), String> {
        let r = self.call(CMD_QUIT, &[], 5000)?;
        if r.status != STATUS_OK {
            return Err(format!("QUIT failed: status={}", r.status));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Emulator end-to-end verification of RPC.g1a (virtual USB syscall harness)
// ---------------------------------------------------------------------------

fn build_demo_add_snippet() -> Vec<u8> {
    // Writes 0x1234_5678 and (r5 + 0x1000) to out_buf[0..2], returns 0xCAFE_BABE in r0
    let mut a = Asm::new();
    a.mov_l_lit(0, 0x1234_5678);
    a.mov_l_store_disp(0, 4, 0);
    a.mov_l_lit(1, 0x1000);
    a.add_reg(5, 1);
    a.mov_l_store_disp(1, 4, 1);
    a.mov_l_lit(0, 0xCAFE_BABE);
    a.rts();
    a.nop();
    a.finish(0)
}

fn build_demo_fault_snippet() -> Vec<u8> {
    // Intentionally executes illegal opcode 0xFFFD to verify VBR recovery!
    let mut a = Asm::new();
    a.emit(0xFFFD);
    a.rts();
    a.nop();
    a.finish(0)
}

fn run_emu_test(rom_path: &str) {
    let mut rom = fs::read(rom_path).unwrap_or_else(|e| panic!("read {rom_path}: {e}"));
    let rpc_g1a = build_rpc_g1a();
    println!("Built RPC.g1a ({} bytes)", rpc_g1a.len());

    // Inject RPC.g1a into @PHYSIUM slot in-memory to boot it via Casio OS MMU
    let needle = b"@PHYSIUM";
    let rel_pos = rom[0x27_0000..]
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("could not find @PHYSIUM in Storage Memory");
    let g1a_off = 0x27_0000 + rel_pos - 0x20;
    let orig_size = u32::from_be_bytes([
        rom[g1a_off + 0x1F0],
        rom[g1a_off + 0x1F1],
        rom[g1a_off + 0x1F2],
        rom[g1a_off + 0x1F3],
    ]) as usize;
    assert!(rpc_g1a.len() <= orig_size);
    let mut padded = rpc_g1a.clone();
    padded.resize(orig_size, 0);
    let sz32 = orig_size as u32;
    padded[0x0E] = (sz32.wrapping_add(0x41) as u8) ^ 0xFF;
    for (i, b) in sz32.to_be_bytes().iter().enumerate() {
        padded[0x10 + i] = b ^ 0xFF;
    }
    padded[0x14] = (sz32.wrapping_add(0xB8) as u8) ^ 0xFF;
    padded[0x1F0..0x1F4].copy_from_slice(&sz32.to_be_bytes());
    rom[g1a_off..g1a_off + orig_size].copy_from_slice(&padded);

    let mut m = Machine::new();
    m.load_rom(&rom);

    let step_frames = |m: &mut Machine, frames: usize| {
        for _ in 0..frames {
            let cyc = m.cpu_hz() / 60;
            m.step_cycles(cyc);
        }
    };

    // Cold boot to Main Menu
    let mut fb = [0u8; 1024];
    for _ in 0..240 {
        step_frames(&mut m, 1);
        m.copy_framebuffer(&mut fb);
        let lit: u32 = fb.iter().map(|b| b.count_ones()).sum();
        if m.cpu.sleeping && m.bus.lcd.is_on() && lit > 200 {
            break;
        }
    }

    // Launch @PHYSIUM -> RPC.g1a (KEY_I = (5, 4))
    m.set_key(5, 4, true);
    step_frames(&mut m, 3);
    m.set_key(5, 4, false);

    // Prepare a queue of virtual USB requests to feed into Comm_Read1 / Comm_ReadN
    // Start with stray noise bytes to verify magic resync
    let mut host_to_calc: Vec<u8> = vec![0x00, 0xFF, 0x53, 0x00];
    let mut push_req = |cmd: u8, payload: &[u8]| {
        host_to_calc.extend_from_slice(&REQ_MAGIC);
        host_to_calc.push(cmd);
        host_to_calc.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        host_to_calc.extend_from_slice(payload);
    };

    // 1. PING
    push_req(CMD_PING, &[]);
    // 2. INFO
    push_req(CMD_INFO, &[]);
    // 3. READ_MEM: PVR (0xFF00_0030, u32, count=1)
    let mut p = Vec::new();
    p.extend_from_slice(&0xFF00_0030u32.to_be_bytes());
    p.extend_from_slice(&4u16.to_be_bytes());
    p.extend_from_slice(&1u16.to_be_bytes());
    push_req(CMD_READ_MEM, &p);
    // 4. WRITE_MEM + READ_MEM roundtrip to XRAM (0xE500_7000)
    let mut pw = Vec::new();
    pw.extend_from_slice(&0xE500_7000u32.to_be_bytes());
    pw.extend_from_slice(&4u16.to_be_bytes());
    pw.extend_from_slice(&1u16.to_be_bytes());
    pw.extend_from_slice(&0xDEAD_BEEFu32.to_be_bytes());
    push_req(CMD_WRITE_MEM, &pw);
    let mut pr = Vec::new();
    pr.extend_from_slice(&0xE500_7000u32.to_be_bytes());
    pr.extend_from_slice(&4u16.to_be_bytes());
    pr.extend_from_slice(&1u16.to_be_bytes());
    push_req(CMD_READ_MEM, &pr);
    // 5. EXEC: normal arithmetic snippet with CATCH_EXC
    let demo_add = build_demo_add_snippet();
    let mut pe = Vec::new();
    pe.extend_from_slice(&EXEC_FLAG_CATCH_EXC.to_be_bytes());
    pe.extend_from_slice(&8u32.to_be_bytes());
    pe.extend_from_slice(&demo_add);
    push_req(CMD_EXEC, &pe);
    // 6. EXEC: intentional illegal-opcode fault with CATCH_EXC (must recover cleanly!)
    let demo_fault = build_demo_fault_snippet();
    let mut pf = Vec::new();
    pf.extend_from_slice(&EXEC_FLAG_CATCH_EXC.to_be_bytes());
    pf.extend_from_slice(&8u32.to_be_bytes());
    pf.extend_from_slice(&demo_fault);
    push_req(CMD_EXEC, &pf);
    // 7. PING again after fault recovery to prove calculator is completely healthy!
    push_req(CMD_PING, &[]);
    // 8. QUIT
    push_req(CMD_QUIT, &[]);

    let mut rx_cursor = 0usize;
    let mut calc_to_host: Vec<u8> = Vec::new();
    let mut usb_opened = false;
    let mut usb_closed = false;

    // Intercept OS 02.09.0000 Comm_* entry points at the instruction loop:
    //   0x8004_6208 = Comm_Open
    //   0x8004_629C = Comm_Close
    //   0x8004_6462 = Comm_ReadOneByte
    //   0x8004_65BC = Comm_WaitForAndReadNBytes
    //   0x8004_6676 = Comm_WriteNBytes
    for _step in 0..8_000_000u64 {
        let pc = m.cpu.pc;
        match pc {
            0x8004_6208 => {
                assert_eq!(
                    m.cpu.r[4] & 0xF0,
                    0x20,
                    "Comm_Open must be called with USB flag 0x20"
                );
                usb_opened = true;
                m.cpu.r[0] = 0;
                m.cpu.pc = m.cpu.pr;
                continue;
            }
            0x8004_629C => {
                usb_closed = true;
                m.cpu.r[0] = 0;
                m.cpu.pc = m.cpu.pr;
                continue;
            }
            0x8004_6462 => {
                let dst = m.cpu.r[4];
                if rx_cursor < host_to_calc.len() {
                    let b = host_to_calc[rx_cursor];
                    rx_cursor += 1;
                    m.bus.write8(dst, b).expect("write rx byte");
                    m.cpu.r[0] = 0;
                } else {
                    m.cpu.r[0] = 8; // timeout
                }
                m.cpu.pc = m.cpu.pr;
                continue;
            }
            0x8004_65BC => {
                let dst = m.cpu.r[4];
                let n = (m.cpu.r[5] & 0xFFFF) as usize;
                assert!(
                    rx_cursor + n <= host_to_calc.len(),
                    "short virtual USB stream"
                );
                for i in 0..n {
                    m.bus
                        .write8(dst + i as u32, host_to_calc[rx_cursor + i])
                        .expect("write rx chunk");
                }
                rx_cursor += n;
                m.cpu.r[0] = 0;
                m.cpu.pc = m.cpu.pr;
                continue;
            }
            0x8004_6676 => {
                let src = m.cpu.r[4];
                let n = (m.cpu.r[5] & 0xFFFF) as usize;
                for i in 0..n {
                    calc_to_host.push(m.bus.read8(src + i as u32).expect("read tx chunk"));
                }
                m.cpu.r[0] = 0;
                m.cpu.pc = m.cpu.pr;
                continue;
            }
            _ => {}
        }
        m.step_instruction();
        if usb_closed && m.cpu.pc >= 0x8000_0000 && m.cpu.pc != 0x8004_629C {
            // Returned cleanly to OS!
            break;
        }
    }

    assert!(usb_opened, "RPC.g1a did not call Comm_Open(0x20)");
    assert!(usb_closed, "RPC.g1a did not call Comm_Close on QUIT");

    // Parse and verify all 8 responses!
    let mut off = 0usize;
    let mut next_resp = || -> RpcResponse {
        assert!(
            off + 16 <= calc_to_host.len(),
            "truncated response at {off}"
        );
        assert_eq!(&calc_to_host[off..off + 4], &RESP_MAGIC);
        let status = calc_to_host[off + 4];
        let cmd = calc_to_host[off + 5];
        let ret_val = u32::from_be_bytes([
            calc_to_host[off + 8],
            calc_to_host[off + 9],
            calc_to_host[off + 10],
            calc_to_host[off + 11],
        ]);
        let len = u32::from_be_bytes([
            calc_to_host[off + 12],
            calc_to_host[off + 13],
            calc_to_host[off + 14],
            calc_to_host[off + 15],
        ]) as usize;
        let payload = calc_to_host[off + 16..off + 16 + len].to_vec();
        off += 16 + len;
        RpcResponse {
            status,
            cmd,
            ret_val,
            payload,
        }
    };

    let r1 = next_resp();
    assert_eq!(
        (r1.status, r1.cmd, r1.ret_val),
        (STATUS_OK, CMD_PING, u32::from_be_bytes(*b"PONG"))
    );
    let r2 = next_resp();
    assert_eq!(
        (r2.status, r2.cmd, r2.payload.len()),
        (STATUS_OK, CMD_INFO, 24)
    );
    let code_buf = u32::from_be_bytes([r2.payload[4], r2.payload[5], r2.payload[6], r2.payload[7]]);
    let r3 = next_resp();
    assert_eq!((r3.status, r3.cmd), (STATUS_OK, CMD_READ_MEM));
    assert_eq!(
        u32::from_be_bytes(r3.payload.as_slice().try_into().unwrap()),
        0x1030_0B00
    );
    let r4 = next_resp();
    assert_eq!((r4.status, r4.cmd), (STATUS_OK, CMD_WRITE_MEM));
    let r5 = next_resp();
    assert_eq!(
        u32::from_be_bytes(r5.payload.as_slice().try_into().unwrap()),
        0xDEAD_BEEF
    );
    let r6 = next_resp();
    assert_eq!(
        (r6.status, r6.cmd, r6.ret_val),
        (STATUS_OK, CMD_EXEC, 0xCAFE_BABE)
    );
    assert_eq!(
        u32::from_be_bytes(r6.payload[0..4].try_into().unwrap()),
        0x1234_5678
    );
    assert_eq!(
        u32::from_be_bytes(r6.payload[4..8].try_into().unwrap()),
        0x0000_1008
    );
    let r7 = next_resp();
    assert_eq!(
        (r7.status, r7.cmd, r7.ret_val),
        (STATUS_EXEC_EXCEPTION, CMD_EXEC, 0x180)
    );
    let fault_spc = u32::from_be_bytes(r7.payload[8..12].try_into().unwrap());
    assert_eq!(fault_spc, code_buf + 8);
    let r8 = next_resp();
    assert_eq!(
        (r8.status, r8.cmd, r8.ret_val),
        (STATUS_OK, CMD_PING, u32::from_be_bytes(*b"PONG"))
    );
    let r9 = next_resp();
    assert_eq!((r9.status, r9.cmd), (STATUS_OK, CMD_QUIT));
    assert_eq!(off, calc_to_host.len());

    println!(
        "EMU-TEST PASSED! All 9 RPC roundtrips verified (code_buf=0x{code_buf:08X}, caught EXPEVT=0x180 @ SPC=0x{fault_spc:08X}, recovered & exited cleanly)."
    );
}

// ---------------------------------------------------------------------------
// Live Silicon-vs-Emulator Hardware Probe Suites (run via USB EXEC!)
// ---------------------------------------------------------------------------

/// Runs a probe snippet (which writes `names.len()` u32 words to `out_buf` @ r4)
/// on both the local `sh7305::Machine` emulator AND the live USB calculator,
/// then prints a side-by-side comparison table.
fn run_live_probe(
    suite_name: &str,
    flags: u32,
    code: &[u8],
    names: &[String],
    emu_only: bool,
) -> (Vec<u32>, Option<Vec<u32>>) {
    let out_len = (names.len() * 4) as u32;
    assert!(out_len <= MAX_OUT);

    // 1. Run in local emulator (always first as safety dry-run!)
    let mut m = Machine::new();
    let code_base: u32 = 0x8802_07C8;
    let out_base: u32 = 0x8801_EFC0;
    let scratch_base: u32 = 0x8801_FFC0;
    let sp_init: u32 = 0x8801_E7B8;
    let ret_sentinel: u32 = 0x8800_0000;

    for (i, &b) in code.iter().enumerate() {
        m.bus
            .write8(code_base + i as u32, b)
            .expect("write emu code");
    }
    // Match Casio OS boot-written 0xA44C latches so non-destructive MMIO reads compare cleanly
    let _ = m.bus.write16(0xA44C_0004, 0xC000);
    let _ = m.bus.write8(0xA44C_0006, 0x20);
    let _ = m.bus.write8(0xA44C_0020, 0x04);
    m.bus.ccr = 0x0000_0105; // match Casio OS live CCR (OCE=1, CB=1, ICE=1)
    let _ = m.bus.write32(0xA415_0030, 0x002A_3086); // match Casio OS live MSTPCR0 (DMAC bit 21 = 1)
    let _ = m.bus.write32(0xA415_0038, 0xF7EF_FF8F); // match Casio OS live MSTPCR2
    let entry = if (flags & EXEC_FLAG_UNCACHED) != 0 {
        code_base | 0x2000_0000
    } else {
        code_base
    };
    m.cpu.pc = entry;
    m.cpu.pr = ret_sentinel;
    m.cpu.r[4] = out_base;
    m.cpu.r[5] = out_len;
    m.cpu.r[6] = scratch_base;
    m.cpu.r[7] = entry;
    m.cpu.r[15] = sp_init;
    m.cpu.sr = 0x4000_00F0; // privileged, IMASK=15, BL=0

    let mut emu_fault: Option<u32> = None;
    for _ in 0..5_000_000u64 {
        if m.cpu.pc == ret_sentinel {
            break;
        }
        if m.cpu.last_illegal.is_some() {
            if m.cpu.vbr == 0 {
                emu_fault = Some(0x180);
                break;
            }
            m.cpu.last_illegal = None;
        }
        m.step_instruction();
    }

    let mut emu_vals = vec![0u32; names.len()];
    for (i, slot) in emu_vals.iter_mut().enumerate() {
        *slot = m.bus.read32(out_base + (i as u32) * 4).unwrap_or(0);
    }

    if emu_only {
        println!("=== Probe '{suite_name}' (EMU ONLY, fault={emu_fault:X?}) ===");
        for (i, name) in names.iter().enumerate() {
            println!(
                "  [{i:02}] {name:<32} EMU=0x{:08X} ({})",
                emu_vals[i], emu_vals[i]
            );
        }
        return (emu_vals, None);
    }

    // 2. Run on live physical calculator over USB!
    let mut c = UsbRpcClient::open().unwrap_or_else(|e| {
        eprintln!("USB Error: {e}");
        process::exit(1);
    });
    let resp = c.exec(flags, out_len, code).unwrap_or_else(|e| {
        eprintln!("USB EXEC Error: {e}");
        process::exit(1);
    });
    if resp.status == STATUS_EXEC_EXCEPTION {
        let expevt = u32::from_be_bytes(resp.payload[0..4].try_into().unwrap());
        let tea = u32::from_be_bytes(resp.payload[4..8].try_into().unwrap());
        let spc = u32::from_be_bytes(resp.payload[8..12].try_into().unwrap());
        let ssr = u32::from_be_bytes(resp.payload[12..16].try_into().unwrap());
        let tra = u32::from_be_bytes(resp.payload[16..20].try_into().unwrap());
        println!(
            "=== Probe '{suite_name}' CAUGHT SILICON EXCEPTION: EXPEVT=0x{expevt:X} TEA=0x{tea:08X} SPC=0x{spc:08X} SSR=0x{ssr:08X} TRA=0x{tra:X} (emu_fault={emu_fault:X?}) ==="
        );
        return (emu_vals, None);
    }
    assert_eq!(
        resp.status, STATUS_OK,
        "unexpected RPC status {}",
        resp.status
    );

    let mut real_vals = vec![0u32; names.len()];
    for (i, chunk) in resp.payload.as_chunks::<4>().0.iter().enumerate() {
        if i < real_vals.len() {
            real_vals[i] = u32::from_be_bytes(*chunk);
        }
    }

    println!(
        "=== Live Silicon vs Emulator: '{suite_name}' ({} fields) ===",
        names.len()
    );
    let mut matched = 0usize;
    let mut differed = 0usize;
    for (i, name) in names.iter().enumerate() {
        let r = real_vals[i];
        let e = emu_vals[i];
        if r == e {
            matched += 1;
            println!("  OK   [{i:02}] {name:<32} 0x{r:08X}");
        } else {
            differed += 1;
            println!(
                "  DIFF [{i:02}] {name:<32} REAL=0x{r:08X} ({r:>10})  EMU=0x{e:08X} ({e:>10})"
            );
        }
    }
    println!("Summary: {matched} matched, {differed} differed\n");
    (emu_vals, Some(real_vals))
}

fn emit_probe_rec(a: &mut Asm, names: &mut Vec<String>, name: &str, reg: u16) {
    let idx = names.len();
    names.push(name.to_string());
    if idx < 16 {
        a.mov_l_store_disp(reg, 4, idx as u16);
    } else {
        a.mov_l_lit(3, (idx * 4) as u32);
        a.add_reg(4, 3);
        a.mov_l_store(reg, 3);
    }
}

/// Emits a wait for `ticks` of RTC R64CNT (128 Hz; each tick = 7.8125 ms).
/// Clobbers r0, r1, r2, r3.
fn emit_wait_r64_probe(a: &mut Asm, ticks: u8) {
    let l_edge = a.uid("r64_edge");
    let l_wait = a.uid("r64_wait");
    a.mov_l_lit(1, 0xA413_FEC0); // R64CNT
    a.mov_b_load(1, 2);
    a.extu_b(2, 2);
    // Wait for first edge so we start on a clean 1/128s boundary
    a.label(&l_edge);
    a.mov_b_load(1, 0);
    a.extu_b(0, 0);
    a.cmp_eq(2, 0);
    a.bt(&l_edge);
    a.mov_reg(0, 2); // start tick
    a.mov_imm(3, ticks as i8);
    a.label(&l_wait);
    a.mov_b_load(1, 0);
    a.extu_b(0, 0);
    a.sub_reg(2, 0);
    a.mov_l_lit(1, 0x7F);
    a.and_reg(1, 0);
    a.mov_l_lit(1, 0xA413_FEC0);
    a.cmp_hs(3, 0); // T=1 if elapsed >= ticks
    a.bf(&l_wait);
}

fn build_probe_cmt_gpio_wdt_scif() -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new();
    let mut names = Vec::new();

    a.sts_l_pr_push(15);
    a.mov_l_push(8, 15);
    a.mov_l_push(9, 15);
    a.mov_l_push(10, 15);
    a.mov_l_push(11, 15);

    // --- 1. CMT5 one-shot (CMM=0) vs free-running (CMM=1) + CMCSR read32/mask ---
    // Save CMSTR, CMCSR5, CMCNT5, CMCOR5
    a.mov_l_lit(8, 0xA44A_0000); // CMSTR
    a.mov_l_lit(9, 0xA44A_0060); // CMT5 base
    a.mov_w_load(8, 10);
    a.extu_w(10, 10);
    a.mov_l_push(10, 15);
    a.mov_w_load(9, 10);
    a.extu_w(10, 10);
    a.mov_l_push(10, 15);
    a.mov_l_load_disp(9, 1, 10);
    a.mov_l_push(10, 15);
    a.mov_l_load_disp(9, 2, 10);
    a.mov_l_push(10, 15);

    // Stop CMT5, test CMCSR writable mask (write 0x3FFF, read16 & read32)
    a.mov_imm(0, 0);
    a.mov_w_store(0, 8);
    a.mov_l_lit(0, 0x3FFF);
    a.mov_w_store(0, 9);
    a.mov_w_load(9, 0);
    a.extu_w(0, 0);
    emit_probe_rec(&mut a, &mut names, "CMT5_CMCSR_MASK16", 0);
    a.mov_l_load(9, 0);
    emit_probe_rec(&mut a, &mut names, "CMT5_CMCSR_READ32", 0);

    // Test CMM=0 (one-shot): CKS=5 (460.8 kHz), CMCOR=100, CMCNT=0, run 2 R64 ticks (~7200 ticks!)
    a.mov_imm(0, 0x05);
    a.mov_w_store(0, 9);
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 9, 1); // CMCNT = 0
    a.mov_imm(0, 100);
    a.mov_l_store_disp(0, 9, 2); // CMCOR = 100
    a.mov_imm(0, 0x20);
    a.mov_w_store(0, 8); // Start CMT5
    emit_wait_r64_probe(&mut a, 2);
    a.mov_w_load(8, 10);
    a.extu_w(10, 10); // CMSTR while still enabled
    a.mov_imm(0, 0);
    a.mov_w_store(0, 8); // Stop CMT5
    a.mov_w_load(9, 11);
    a.extu_w(11, 11); // CMCSR
    a.mov_l_load_disp(9, 1, 0); // CMCNT
    emit_probe_rec(&mut a, &mut names, "CMT5_CMM0_CMSTR", 10);
    emit_probe_rec(&mut a, &mut names, "CMT5_CMM0_CMCSR", 11);
    emit_probe_rec(&mut a, &mut names, "CMT5_CMM0_CMCNT", 0);
    a.maybe_flush_lits();

    // Test CMM=1 (free-running): CMCSR=0x0105, CMCOR=100, CMCNT=0, run 2 R64 ticks
    a.mov_l_lit(0, 0x0105);
    a.mov_w_store(0, 9);
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 9, 1);
    a.mov_imm(0, 100);
    a.mov_l_store_disp(0, 9, 2);
    a.mov_imm(0, 0x20);
    a.mov_w_store(0, 8);
    emit_wait_r64_probe(&mut a, 2);
    a.mov_imm(0, 0);
    a.mov_w_store(0, 8);
    a.mov_w_load(9, 11);
    a.extu_w(11, 11);
    a.mov_l_load_disp(9, 1, 0);
    // Check whether CMCNT is non-zero (keeps counting!) and CMF=1
    a.mov_imm(1, 0);
    a.tst_reg(0, 0);
    a.bt("cmm1_zero");
    a.mov_imm(1, 1);
    a.label("cmm1_zero");
    emit_probe_rec(&mut a, &mut names, "CMT5_CMM1_CMCSR", 11);
    emit_probe_rec(&mut a, &mut names, "CMT5_CMM1_CMCNT_NONZERO", 1);

    // Restore CMT5
    a.mov_l_load_postinc(15, 0);
    a.mov_l_store_disp(0, 9, 2);
    a.mov_l_load_postinc(15, 0);
    a.mov_l_store_disp(0, 9, 1);
    a.mov_l_load_postinc(15, 0);
    a.mov_w_store(0, 9);
    a.mov_l_load_postinc(15, 0);
    a.mov_w_store(0, 8);
    a.maybe_flush_lits();

    // --- 2. GPIO input-pin behavior: 0xA405_01C3 and Port P (0xA405_013A) ---
    a.mov_l_lit(8, 0xA405_01C3);
    a.mov_b_load(8, 10);
    a.extu_b(10, 10);
    a.mov_imm(0, 0);
    a.mov_b_store(0, 8);
    a.mov_b_load(8, 0);
    a.extu_b(0, 0);
    a.mov_b_store(10, 8);
    emit_probe_rec(&mut a, &mut names, "GPIO_01C3_AFTER_W0", 0);

    a.mov_l_lit(8, 0xA405_013A); // Port P
    a.mov_b_load(8, 10);
    a.extu_b(10, 10);
    a.mov_imm(0, 0);
    a.mov_b_store(0, 8);
    a.mov_b_load(8, 0);
    a.extu_b(0, 0);
    a.mov_b_store(10, 8);
    emit_probe_rec(&mut a, &mut names, "GPIO_PORTP_AFTER_W0", 0);

    // --- 3. WDT (0xA452_0000 / 0xA452_0004) safe counting test ---
    // CKS=7 (slowest), TME=1 (bit 7 = 0x80) -> RWTCSR write 0xA587, RWTCNT write 0x5A00
    a.mov_l_lit(8, 0xA452_0000);
    a.mov_l_lit(9, 0xA452_0004);
    a.mov_b_load(9, 10);
    a.extu_b(10, 10); // initial RWTCSR
    emit_probe_rec(&mut a, &mut names, "WDT_CSR_INIT", 10);
    a.mov_l_lit(0, 0xA500);
    a.mov_w_store(0, 9); // stop WDT
    a.mov_l_lit(0, 0x5A00);
    a.mov_w_store(0, 8); // RWTCNT = 0
    a.mov_l_lit(0, 0xA587); // TME=1, CKS=7
    a.mov_w_store(0, 9);
    emit_wait_r64_probe(&mut a, 2); // ~15.6 ms
    a.mov_l_lit(0, 0xA507); // TME=0 (stop immediately!)
    a.mov_w_store(0, 9);
    a.mov_b_load(8, 0);
    a.extu_b(0, 0);
    emit_probe_rec(&mut a, &mut names, "WDT_CNT_CKS7_15MS", 0);
    a.mov_b_load(9, 0);
    a.extu_b(0, 0);
    emit_probe_rec(&mut a, &mut names, "WDT_CSR_AFTER_STOP", 0);
    // Clean up WDT back to 0
    a.mov_l_lit(0, 0xA500);
    a.mov_w_store(0, 9);
    a.mov_l_lit(0, 0x5A00);
    a.mov_w_store(0, 8);
    a.maybe_flush_lits();

    // --- 4. SCIF0 (0xA441_0000..0x24) register snapshot ---
    for &(label, addr) in &[
        ("SCIF0_SCSMR", 0xA441_0000u32),
        ("SCIF0_SCBRR", 0xA441_0004),
        ("SCIF0_SCSCR", 0xA441_0008),
        ("SCIF0_SCFSR", 0xA441_0010),
        ("SCIF0_SCFCR", 0xA441_0018),
        ("SCIF0_SCFDR", 0xA441_001C),
        ("SCIF0_SCSPTR", 0xA441_0020),
        ("SCIF0_SCLSR", 0xA441_0024),
    ] {
        a.mov_l_lit(1, addr);
        a.mov_w_load(1, 0);
        a.extu_w(0, 0);
        emit_probe_rec(&mut a, &mut names, label, 0);
    }

    a.mov_l_load_postinc(15, 11);
    a.mov_l_load_postinc(15, 10);
    a.mov_l_load_postinc(15, 9);
    a.mov_l_load_postinc(15, 8);
    a.lds_l_pr_pop(15);
    a.mov_imm(0, 0);
    a.rts();
    a.nop();
    (a.finish(0), names)
}

fn build_probe_dsp_basic() -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new();
    let mut names = Vec::new();

    a.sts_l_pr_push(15);
    a.mov_l_push(8, 15);

    // Save SR in r8, set SR.DSP (bit 12 = 0x1000)
    a.stc_sr(8);
    a.mov_reg(8, 0);
    a.mov_l_lit(1, 0x0000_1000);
    a.or_reg(1, 0);
    a.ldc_sr(0);
    a.stc_sr(0);
    a.and_reg(1, 0);
    emit_probe_rec(&mut a, &mut names, "SR_DSP_BIT", 0);

    // 1. Test LDC/STC RS, RE, MOD and LDS/STS DSR, A0, X0, X1, Y0, Y1
    // LDC r0, RS (0x405E) / STC RS, r0 (0x0052)
    a.mov_l_lit(0, 0x1234_5678);
    a.emit(0x405E); // ldc r0, rs
    a.mov_imm(0, 0);
    a.emit(0x0052); // stc rs, r0
    emit_probe_rec(&mut a, &mut names, "DSP_RS_RW", 0);

    a.mov_l_lit(0, 0x9ABC_DEF0);
    a.emit(0x406E); // ldc r0, re
    a.mov_imm(0, 0);
    a.emit(0x0062); // stc re, r0
    emit_probe_rec(&mut a, &mut names, "DSP_RE_RW", 0);

    a.mov_l_lit(0, 0xDEAD_BEEF);
    a.emit(0x407E); // ldc r0, mod
    a.mov_imm(0, 0);
    a.emit(0x0072); // stc mod, r0
    emit_probe_rec(&mut a, &mut names, "DSP_MOD_RW", 0);

    a.mov_l_lit(0, 0x1122_3344);
    a.emit(0x407A); // lds r0, a0
    a.mov_imm(0, 0);
    a.emit(0x007A); // sts a0, r0
    emit_probe_rec(&mut a, &mut names, "DSP_A0_RW", 0);

    a.mov_l_lit(0, 0x0010_0000);
    a.emit(0x408A); // lds r0, x0
    a.mov_imm(0, 0);
    a.emit(0x008A); // sts x0, r0
    emit_probe_rec(&mut a, &mut names, "DSP_X0_RW", 0);

    a.mov_l_lit(0, 0x0025_0000);
    a.emit(0x40AA); // lds r0, y0
    a.mov_imm(0, 0);
    a.emit(0x00AA); // sts y0, r0
    emit_probe_rec(&mut a, &mut names, "DSP_Y0_RW", 0);

    // 2. Test 32-bit DSP PADD X0, Y0, A0:
    // Clear DSR first so CS bits don't depend on prior runs
    a.mov_imm(0, 0);
    a.emit(0x406A); // lds r0, dsr
    // Word1 = 0xF800 (NOPX NOPY), Word2 = 0xA005 (PADD X0, Y0, A0)? Wait:
    // SH4AL-DSP PADD Sx, Sy, Dz encoding:
    //   1011_00_00_xx_yy_00_zz -> 0xB000 | (sx<<6) | (sy<<4) | dz (sx=0:X0, sy=0:Y0, dz=5:A0 -> 0xB005!)
    a.emit(0xF800);
    a.emit(0xB005); // PADD X0, Y0, A0 (0x0010_0000 + 0x0025_0000 = 0x0035_0000)
    a.emit(0x007A); // sts a0, r0
    emit_probe_rec(&mut a, &mut names, "DSP_PADD_X0_Y0_A0", 0);
    a.emit(0x006A); // sts dsr, r0
    emit_probe_rec(&mut a, &mut names, "DSP_DSR_AFTER_PADD", 0);

    // 3. Test SETRC #5 (0x8205) + LDRS + LDRE zero-overhead repeat loop!
    // Loop body: add #7, r1 (1 instruction! Or 2 instructions: add #7, r1; add #1, r2)
    // Wait: on SH4AL-DSP, LDRS/LDRE offsets:
    //   LDRS @(disp*2 + PC): RS = PC + 4 + disp*2  (0x8Cdd)
    //   LDRE @(disp*2 + PC): RE = PC + 4 + disp*2  (0x8Edd)
    // For a 2-instruction loop starting at `lp_start` and ending at `lp_end`:
    //   0: ldre +2  (PC+4+4 = lp_end)
    //   2: ldrs +0  (PC+4+0 = lp_start)
    //   4: setrc #5 (0x8205)
    //   6: add #7, r1  <-- lp_start (offset 6)
    //   8: add #1, r2  <-- lp_end   (offset 8)
    a.mov_imm(1, 0);
    a.mov_imm(2, 0);
    a.emit(0x8E02); // ldre @(4 + 2*2) -> points to `add #1, r2`
    a.emit(0x8C00); // ldrs @(4 + 0*2) -> points to `add #7, r1`
    a.emit(0x8205); // setrc #5
    a.add_imm(1, 7);
    a.add_imm(2, 1);
    emit_probe_rec(&mut a, &mut names, "DSP_LOOP_R1_EXPECT35", 1);
    emit_probe_rec(&mut a, &mut names, "DSP_LOOP_R2_EXPECT5", 2);
    a.stc_sr(0);
    a.mov_l_lit(1, 0x0FFF_0000);
    a.and_reg(1, 0);
    emit_probe_rec(&mut a, &mut names, "DSP_LOOP_SR_RC_AFTER", 0);

    // Restore original SR
    a.ldc_sr(8);
    a.mov_l_load_postinc(15, 8);
    a.lds_l_pr_pop(15);
    a.mov_imm(0, 0);
    a.rts();
    a.nop();
    (a.finish(0), names)
}

fn build_probe_dsp_explore() -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new();
    let mut names = Vec::new();

    a.sts_l_pr_push(15);
    a.mov_l_push(8, 15);

    // Enable SR.DSP (bit 12 = 0x1000)
    a.stc_sr(8);
    a.mov_reg(8, 0);
    a.mov_l_lit(1, 0x0000_1000);
    a.or_reg(1, 0);
    a.ldc_sr(0);

    // --- Test A: Zero-overhead repeat loop orderings & lengths ---
    // A1: ldrs, ldre, setrc #5 with a 4-instruction loop body!
    //   +0: ldrs +2  (PC+4+4 = +8 = add #7, r1)
    //   +2: ldre +4  (PC+4+8 = +14 = nop (last insn))
    //   +4: setrc #5 (0x8205)
    //   +6: nop      (gap? wait: +6 is BEFORE +8!)
    // Let's place loop immediately after setrc:
    //   +0: ldrs +1  (PC+4+2 = +6)
    //   +2: ldre +3  (PC+4+6 = +12)
    //   +4: setrc #5
    //   +6: add #7, r1   (RS)
    //   +8: add #1, r2
    //   +10: nop
    //   +12: nop         (RE)
    a.mov_imm(1, 0);
    a.mov_imm(2, 0);
    a.emit(0x8C01); // ldrs +1 -> +6
    a.emit(0x8E03); // ldre +3 -> +12
    a.emit(0x8205); // setrc #5
    a.add_imm(1, 7);
    a.add_imm(2, 1);
    a.nop();
    a.nop();
    emit_probe_rec(&mut a, &mut names, "LOOP4_LDRS_LDRE_SETRC_R1", 1);
    emit_probe_rec(&mut a, &mut names, "LOOP4_LDRS_LDRE_SETRC_R2", 2);
    a.stc_sr(0);
    a.mov_l_lit(3, 0x0FFF_0000);
    a.and_reg(3, 0);
    emit_probe_rec(&mut a, &mut names, "LOOP4_SR_RC_AFTER", 0);

    // A2: setrc #5 BEFORE ldrs/ldre (4-insn loop)
    //   +0: setrc #5
    //   +2: ldrs +1  (PC+4+2 = +8)
    //   +4: ldre +3  (PC+4+6 = +14)
    //   +6: nop
    //   +8: add #7, r1 (RS)
    //   +10: add #1, r2
    //   +12: nop
    //   +14: nop (RE)
    a.mov_imm(1, 0);
    a.mov_imm(2, 0);
    a.emit(0x8205); // setrc #5
    a.emit(0x8C01); // ldrs +1 -> +8
    a.emit(0x8E03); // ldre +3 -> +14
    a.nop();
    a.add_imm(1, 7);
    a.add_imm(2, 1);
    a.nop();
    a.nop();
    emit_probe_rec(&mut a, &mut names, "LOOP4_SETRC_FIRST_R1", 1);
    emit_probe_rec(&mut a, &mut names, "LOOP4_SETRC_FIRST_R2", 2);

    // A3: 1-instruction loop (RS == RE, setrc #5 after ldrs/ldre)
    //   +0: ldrs +1 (+6)
    //   +2: ldre +0 (+6)
    //   +4: setrc #5
    //   +6: add #7, r1
    a.mov_imm(1, 0);
    a.emit(0x8C01);
    a.emit(0x8E00);
    a.emit(0x8205);
    a.add_imm(1, 7);
    emit_probe_rec(&mut a, &mut names, "LOOP1_RS_EQ_RE_R1", 1);

    // A4: 2-instruction loop (RE = RS + 2, setrc #5)
    //   +0: ldrs +1 (+6)
    //   +2: ldre +1 (+8)
    //   +4: setrc #5
    //   +6: add #7, r1
    //   +8: add #1, r2
    a.mov_imm(1, 0);
    a.mov_imm(2, 0);
    a.emit(0x8C01);
    a.emit(0x8E01);
    a.emit(0x8205);
    a.add_imm(1, 7);
    a.add_imm(2, 1);
    emit_probe_rec(&mut a, &mut names, "LOOP2_RE_RS2_R1", 1);
    emit_probe_rec(&mut a, &mut names, "LOOP2_RE_RS2_R2", 2);

    // A5: 3-instruction loop (RE = RS + 4, setrc #5)
    a.mov_imm(1, 0);
    a.mov_imm(2, 0);
    a.emit(0x8C01); // +6
    a.emit(0x8E02); // +10
    a.emit(0x8205);
    a.add_imm(1, 7);
    a.add_imm(2, 1);
    a.nop();
    emit_probe_rec(&mut a, &mut names, "LOOP3_RE_RS4_R1", 1);
    emit_probe_rec(&mut a, &mut names, "LOOP3_RE_RS4_R2", 2);

    // A6: SETRC Rm (0x4m14) with 4-insn loop (r3 = 4)
    a.mov_imm(1, 0);
    a.mov_imm(3, 4);
    a.emit(0x8C01); // +6
    a.emit(0x8E03); // +12
    a.emit(0x4314); // setrc r3
    a.add_imm(1, 10);
    a.nop();
    a.nop();
    a.nop();
    emit_probe_rec(&mut a, &mut names, "LOOP4_SETRC_RM_R1", 1);
    a.maybe_flush_lits();

    // --- Test B: DSP ALU / MAC / MOVS / MOVX / MOVY exact encodings ---
    // Load X0 = 0x0010_0000, X1 = 0x0003_0000, Y0 = 0x0025_0000, Y1 = 0x0004_0000
    a.mov_l_lit(0, 0x0010_0000);
    a.emit(0x408A); // lds r0, x0
    a.mov_l_lit(0, 0x0003_0000);
    a.emit(0x409A); // lds r0, x1
    a.mov_l_lit(0, 0x0025_0000);
    a.emit(0x40AA); // lds r0, y0
    a.mov_l_lit(0, 0x0004_0000);
    a.emit(0x40BA); // lds r0, y1
    a.mov_imm(0, 0);
    a.emit(0x406A); // lds r0, dsr (clear DSR)

    // PADD X0, Y0, A0: op2 = 0xB007 (dz=7 -> A0!)
    a.emit(0xF800);
    a.emit(0xB007);
    a.emit(0x007A); // sts a0, r0
    emit_probe_rec(&mut a, &mut names, "DSP_PADD_A0", 0);
    a.emit(0x006A); // sts dsr, r0
    emit_probe_rec(&mut a, &mut names, "DSP_DSR_PADD_POS", 0);

    // PSUB X0, Y0, A0: op2 = 0xA007 (0x0010_0000 - 0x0025_0000 = -0x0015_0000 = 0xFFEB_0000)
    a.emit(0xF800);
    a.emit(0xA007);
    a.emit(0x007A); // sts a0, r0
    emit_probe_rec(&mut a, &mut names, "DSP_PSUB_A0_NEG", 0);
    a.emit(0x006A); // sts dsr, r0
    emit_probe_rec(&mut a, &mut names, "DSP_DSR_PSUB_NEG", 0);

    // PABS A0, A0? Let's test PCLR A0 (op2 = 0x8D07? Wait: let's check PCLR/PNEG/PABS/PMULS!)
    // PMULS X0, Y0, M0 (16x16 signed fixed-point multiply: op2 = 0x4000? Let's check!)
    // SH-DSP 32-bit DSP ALU op2 encodings:
    //   PMULS Se, Sf, Dg: 01_ee_ff_00_0000_0000? No: 0100_ee_ff_g_000_0000 -> let's test 0x4000 (X0*Y0 -> M0) + PADD M0, X0, A0 (or MOVS.L M0, @r6)!
    // Wait: MOVS.L Dz, @Rn: 0xF400 | ((rn - 2)<<8) | (dz<<4) | 0x0D! (Single Data Transfer: 1111_01_rn_dddd_1101 -> r6 is scratch_buf!)
    // Store A0 via MOVS.L A0, @r6 (r6 = scratch_buf, reg field for r6 = 6, dz=7=A0 -> 0xF67D? Let's check!)
    // Wait: in MOVS: 1111_01_xx_dddd_s_t_ww where xx selects R2..R5 (0=R4,1=R5,2=R2,3=R3)!
    // Let's put scratch_buf in r2 (xx=2 -> 0xF6..): MOVS.L A0(7), @R2 = 1111_0110_0111_0101 = 0xF675!
    // Actually let's test MOVS.L A0 -> @r2 and MOVS.L M0 -> @r2 after PMULS!
    a.mov_l_lit(0, 0x4000_0000); // +0.5 in Q15 (upper 16 bits = 0x4000)
    a.emit(0x408A); // x0 = 0x4000_0000
    a.mov_l_lit(0, 0x2000_0000); // +0.25 in Q15 (upper 16 bits = 0x2000)
    a.emit(0x40AA); // y0 = 0x2000_0000
    // PMULS X0, Y0, M0: bits 15..14 = 01, bits 13..12 = 00, Se=00(X0), Sf=00(Y0), Dg=0(M0) -> 0x4000!
    // Wait: in SH4AL-DSP manual, PMULS is 0100_00_ee_ff_00_0000 (ee=00:X0, ff=00:Y0, Dg=0->M0? Or bits 13..10 = 0000?)
    a.emit(0xF800);
    a.emit(0x4000); // PMULS X0, Y0, M0 (expected M0 = 2 * 0x4000 * 0x2000 = 0x1000_0000 in fractional mode, or 0x0800_0000 in integer mode!)
    // Read M0 via PADD M0(sx=10? no, sy=10:M0), X1(0), A0(7) -> PADD X1, M0, A0: op2 = 0xB007 | (1<<6) | (2<<4)?
    // Wait: let's test sy=00(Y0), sy=01(Y1), sy=10(M0), sy=11(M1) with X0=0!
    a.mov_imm(0, 0);
    a.emit(0x408A); // x0 = 0
    a.emit(0xF800);
    a.emit(0xB027); // PADD X0, M0?, A0 (bits 5..4 = 2)
    a.emit(0x007A); // sts a0, r0
    emit_probe_rec(&mut a, &mut names, "DSP_PMULS_M0_VIA_B027", 0);

    // Also try bits 7..6 = 2 (0xB087)
    a.emit(0xF800);
    a.emit(0xB087);
    a.emit(0x007A); // sts a0, r0
    emit_probe_rec(&mut a, &mut names, "DSP_PMULS_M0_VIA_B087", 0);

    // Restore original SR
    a.ldc_sr(8);
    a.mov_l_load_postinc(15, 8);
    a.lds_l_pr_pop(15);
    a.mov_imm(0, 0);
    a.rts();
    a.nop();
    (a.finish(0), names)
}

fn build_probe_dsp_enc() -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new();
    let mut names = Vec::new();

    a.sts_l_pr_push(15);
    a.mov_l_push(8, 15);
    a.mov_l_push(9, 15);

    // Enable SR.DSP
    a.stc_sr(8);
    a.mov_reg(8, 0);
    a.mov_l_lit(1, 0x0000_1000);
    a.or_reg(1, 0);
    a.ldc_sr(0);

    // 1. Verify which STC code (5, 6, 7) holds MOD, RS, RE after LDRS / LDRE!
    a.mov_imm(0, 0);
    a.emit(0x405E);
    a.emit(0x406E);
    a.emit(0x407E);
    a.emit(0x8C00); // ldrs +0
    a.emit(0x8E05); // ldre +5
    a.emit(0x0052); // stc m=5, r0
    emit_probe_rec(&mut a, &mut names, "STC_M5_AFTER_LDRS_LDRE", 0);
    a.emit(0x0062); // stc m=6, r0
    emit_probe_rec(&mut a, &mut names, "STC_M6_AFTER_LDRS_LDRE", 0);
    a.emit(0x0072); // stc m=7, r0
    emit_probe_rec(&mut a, &mut names, "STC_M7_AFTER_LDRS_LDRE", 0);

    // 2. Check SR.RF (bits 3..2) set by SETRC for 1-, 2-, 3-, 4-insn loops (with RC=1 & safe NOP bodies)
    // 1-insn: RE == RS -> RE - RS == 0
    a.emit(0x8C02); // RS -> +8 (nop)
    a.emit(0x8E01); // RE -> +8 (nop)
    a.emit(0x8201); // setrc #1
    a.stc_sr(0); // +6 (BEFORE loop body!)
    a.nop(); // +8 (loop body!)
    a.mov_l_lit(1, 0x0000_000C);
    a.and_reg(1, 0);
    emit_probe_rec(&mut a, &mut names, "SR_RF_1INSN", 0);
    // 2-insn: RE - RS == 2
    a.emit(0x8C02);
    a.emit(0x8E02);
    a.emit(0x8201);
    a.stc_sr(0);
    a.nop();
    a.nop();
    a.and_reg(1, 0);
    emit_probe_rec(&mut a, &mut names, "SR_RF_2INSN", 0);
    // 3-insn: RE - RS == 4
    a.emit(0x8C02);
    a.emit(0x8E03);
    a.emit(0x8201);
    a.stc_sr(0);
    a.nop();
    a.nop();
    a.nop();
    a.and_reg(1, 0);
    emit_probe_rec(&mut a, &mut names, "SR_RF_3INSN", 0);
    // 4-insn: RE - RS == 6
    a.emit(0x8C02);
    a.emit(0x8E04);
    a.emit(0x8201);
    a.stc_sr(0);
    a.nop();
    a.nop();
    a.nop();
    a.nop();
    a.and_reg(1, 0);
    emit_probe_rec(&mut a, &mut names, "SR_RF_4INSN", 0);
    a.maybe_flush_lits();

    // 3. Test 1-insn & 2-insn loop with LDRE pointing to RS - 4 / RS - 2?
    // Actually in SH-DSP, 1-insn loop has RE == RS (and RF=01), wait: why did LOOP1_RS_EQ_RE only run once earlier?
    // Because `emit_probe_rec` was 1 insn after `add #7, r1` and `setrc` needs a 1-insn delay before RS!
    // Let's test 1-insn loop WITH 1 NOP between `setrc #5` and `RS`!
    //   +0: ldrs +2 (+8)
    //   +2: ldre +1 (+8)
    //   +4: setrc #5
    //   +6: nop
    //   +8: add #7, r1  (RS == RE)
    a.mov_imm(1, 0);
    a.emit(0x8C02);
    a.emit(0x8E01);
    a.emit(0x8205);
    a.nop();
    a.add_imm(1, 7);
    emit_probe_rec(&mut a, &mut names, "LOOP1_WITH_GAP_R1", 1);

    // 2-insn loop WITH 1 NOP gap:
    //   +0: ldrs +2 (+8)
    //   +2: ldre +2 (+10)
    //   +4: setrc #5
    //   +6: nop
    //   +8: add #7, r1
    //   +10: add #1, r2
    a.mov_imm(1, 0);
    a.mov_imm(2, 0);
    a.emit(0x8C02);
    a.emit(0x8E02);
    a.emit(0x8205);
    a.nop();
    a.add_imm(1, 7);
    a.add_imm(2, 1);
    emit_probe_rec(&mut a, &mut names, "LOOP2_WITH_GAP_R1", 1);
    emit_probe_rec(&mut a, &mut names, "LOOP2_WITH_GAP_R2", 2);

    // 4. Test MOVS.L store/load with r2 = scratch_buf (AA=10 -> 0xF6xx)
    // Low nibble = [mode:2][L:1][store:1]: 0x4=W load @As, 0x5=W store @As, 0x6=L load @As, 0x7=L store @As
    a.mov_reg(6, 2); // r2 = scratch_buf
    a.mov_l_lit(0, 0x1122_3344);
    a.emit(0x407A); // lds r0, a0
    a.emit(0xF677); // movs.l a0, @r2
    a.mov_l_load(2, 0);
    emit_probe_rec(&mut a, &mut names, "MOVS_L_STORE_A0", 0);

    // Load A1(5) from @r2 via MOVS.L @R2, A1 (0xF656), then store A1 via MOVS.L A1, @r2 (0xF657)
    a.mov_l_lit(0, 0x5566_7788);
    a.mov_l_store(0, 2);
    a.emit(0xF656); // movs.l @r2, a1
    a.mov_imm(0, 0);
    a.mov_l_store(0, 2);
    a.emit(0xF657); // movs.l a1, @r2
    a.mov_l_load(2, 0);
    emit_probe_rec(&mut a, &mut names, "MOVS_L_LOAD_STORE_A1", 0);

    // Test MOVS.W load X0(8) = 0x1234 -> upper 16 bits = 0x1234_0000
    a.mov_l_lit(0, 0x1234_5678);
    a.mov_l_store(0, 2);
    a.emit(0xF684); // movs.w @r2, x0
    a.emit(0x008A); // sts x0, r0
    emit_probe_rec(&mut a, &mut names, "MOVS_W_LOAD_X0", 0);

    // Test PMULS X0(0x4000), Y0(0x2000) -> M0, read M0 via MOVS.L reg 0xC and 0xA
    a.mov_l_lit(0, 0x4000_0000);
    a.emit(0x408A);
    a.mov_l_lit(0, 0x2000_0000);
    a.emit(0x40AA);
    a.emit(0xF800);
    a.emit(0x4000); // PMULS X0, Y0, M0
    a.emit(0xF6C7); // movs.l reg 0xC, @r2
    a.mov_l_load(2, 0);
    emit_probe_rec(&mut a, &mut names, "MOVS_L_REG_C_AFTER_PMULS", 0);
    a.emit(0xF6A7); // movs.l reg 0xA, @r2
    a.mov_l_load(2, 0);
    emit_probe_rec(&mut a, &mut names, "MOVS_L_REG_A_AFTER_PMULS", 0);

    // Test PADD (0xB107), PAND (0x9107), POR (0x9907), PXOR (0x9507), PCLR (0x8D07), PNEG (0xC907?), PABS (0x8907?), PDMSB, PSHA, PSHL
    a.mov_l_lit(0, 0x0F0F_0000);
    a.emit(0x408A); // x0
    a.mov_l_lit(0, 0x00FF_0000);
    a.emit(0x40AA); // y0
    a.emit(0xF800);
    a.emit(0xB107); // PADD X0, Y0, A0
    a.emit(0x007A);
    emit_probe_rec(&mut a, &mut names, "DSP_PADD_B107", 0);
    a.emit(0xF800);
    a.emit(0x9107); // PAND?
    a.emit(0x007A);
    emit_probe_rec(&mut a, &mut names, "DSP_OP_9107", 0);
    a.emit(0xF800);
    a.emit(0x9507); // PXOR?
    a.emit(0x007A);
    emit_probe_rec(&mut a, &mut names, "DSP_OP_9507", 0);
    a.emit(0xF800);
    a.emit(0x9907); // POR?
    a.emit(0x007A);
    emit_probe_rec(&mut a, &mut names, "DSP_OP_9907", 0);
    a.emit(0xF800);
    a.emit(0x8D07); // PCLR?
    a.emit(0x007A);
    emit_probe_rec(&mut a, &mut names, "DSP_OP_8D07", 0);

    // Restore SR
    a.ldc_sr(8);
    a.mov_l_load_postinc(15, 9);
    a.mov_l_load_postinc(15, 8);
    a.lds_l_pr_pop(15);
    a.mov_imm(0, 0);
    a.rts();
    a.nop();
    (a.finish(0), names)
}

/// Safe P2 O-Cache / I-Cache / CCR / `0xF400` array silicon probe.
fn build_probe_cache() -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new();
    let mut names = Vec::new();

    a.sts_l_pr_push(15);
    a.mov_l_push(8, 15);
    a.mov_l_push(9, 15);
    a.mov_l_push(10, 15);
    a.mov_l_push(11, 15);
    a.mov_l_push(12, 15);
    a.mov_l_push(13, 15);
    a.mov_l_push(14, 15);

    // r8 = P1 32B-aligned scratch line (r6 + 64), r9 = P2 uncached alias (r8 | 0x2000_0000)
    a.mov_reg(6, 8);
    a.add_imm(8, 64);
    a.mov_l_lit(0, 0xFFFF_FFE0);
    a.and_reg(0, 8);
    a.mov_l_lit(0, 0x2000_0000);
    a.mov_reg(8, 9);
    a.or_reg(0, 9);

    // 1. Initial CCR
    a.mov_l_lit(1, 0xFF00_001C);
    a.mov_l_load(1, 0);
    emit_probe_rec(&mut a, &mut names, "CCR_INITIAL", 0);

    // 2. Copy-back on write-hit + OCBWB
    a.ocbp(8);
    a.synco();
    a.mov_l_lit(0, 0x1122_3344);
    a.mov_l_store(0, 9); // P2 backing = 0x11223344
    a.mov_l_load(8, 0); // P1 read -> fill line
    emit_probe_rec(&mut a, &mut names, "P1_INIT_READ", 0);
    a.mov_l_lit(0, 0xAABB_CCDD);
    a.mov_l_store(0, 8); // P1 write (should stay dirty in O-Cache if copy-back!)
    a.mov_l_load(9, 0); // P2 read before flush
    emit_probe_rec(&mut a, &mut names, "P2_BEFORE_OCBWB", 0);
    a.mov_l_load(8, 0); // P1 read after write
    emit_probe_rec(&mut a, &mut names, "P1_AFTER_WRITE", 0);
    a.emit(0x08B3); // ocbwb @r8
    a.synco();
    a.mov_l_load(9, 0); // P2 read after OCBWB
    emit_probe_rec(&mut a, &mut names, "P2_AFTER_OCBWB", 0);
    a.maybe_flush_lits();

    // 3. OCBI discards dirty data
    a.mov_l_lit(0, 0xDEAD_BEEF);
    a.mov_l_store(0, 8); // P1 write dirty
    a.mov_l_load(9, 0); // P2 still 0xAABBCCDD
    emit_probe_rec(&mut a, &mut names, "P2_BEFORE_OCBI", 0);
    a.emit(0x0893); // ocbi @r8
    a.synco();
    a.mov_l_load(8, 0); // P1 reload from backing -> 0xAABBCCDD
    emit_probe_rec(&mut a, &mut names, "P1_AFTER_OCBI", 0);

    // 4. OCBP writes back + invalidates
    a.mov_l_lit(0, 0xCAFE_BABE);
    a.mov_l_store(0, 8);
    a.ocbp(8);
    a.synco();
    a.mov_l_load(9, 0);
    emit_probe_rec(&mut a, &mut names, "P2_AFTER_OCBP", 0);

    // 5. Inspect 0xF400_xxxx O-Cache address array (dirty -> clean -> purged)
    // Helper inline: scan 4 ways at 0xF400_0000 | ((r8 & 0x1FE0)) | (way << 13)
    // matching tag = r8 & 0x1FFF_E000 -> returns (meta & 3) in r0 (or 0 if absent).
    let emit_scan_oc_vu = |a: &mut Asm| {
        let l_loop = a.uid("oc_scan");
        let l_next = a.uid("oc_next");
        let l_done = a.uid("oc_done");
        a.mov_l_lit(1, 0x1FE0);
        a.and_reg(8, 1);
        a.mov_l_lit(2, 0xF400_0000);
        a.or_reg(2, 1); // r1 = 0xF400_0000 | (set << 5)
        a.mov_l_lit(2, 0x1FFF_E000);
        a.and_reg(8, 2); // r2 = expected tag
        a.mov_imm(3, 4); // 4 ways
        a.mov_imm(0, 0); // default result = 0
        a.label(&l_loop);
        a.mov_l_load(1, 10); // r10 = addr array entry
        a.mov_l_lit(11, 0x1FFF_E000);
        a.and_reg(10, 11);
        a.cmp_eq(2, 11);
        a.bf(&l_next);
        // Check valid bit (bit 0)
        a.mov_reg(10, 0);
        a.and_imm(1);
        a.cmp_eq_imm(0);
        a.bt(&l_next);
        // Matched valid way! r0 = meta & 3, r14 = raw meta
        a.mov_reg(10, 14);
        a.mov_reg(10, 0);
        a.and_imm(3);
        a.bra(&l_done);
        a.nop();
        a.label(&l_next);
        a.mov_l_lit(11, 0x2000);
        a.add_reg(11, 1);
        a.dt(3);
        a.bf(&l_loop);
        a.mov_imm(0, 0);
        a.label(&l_done);
    };

    a.mov_l_lit(0, 0x5566_7788);
    a.mov_l_store(0, 8); // write dirty into O-Cache
    a.mov_imm(14, 0);
    emit_scan_oc_vu(&mut a);
    emit_probe_rec(&mut a, &mut names, "OC_ARR_VU_DIRTY", 0);
    emit_probe_rec(&mut a, &mut names, "OC_ARR_RAW_DIRTY", 14);
    a.emit(0x08B3); // ocbwb @r8
    a.synco();
    emit_scan_oc_vu(&mut a);
    emit_probe_rec(&mut a, &mut names, "OC_ARR_VU_CLEAN", 0);
    a.ocbp(8);
    a.synco();
    emit_scan_oc_vu(&mut a);
    emit_probe_rec(&mut a, &mut names, "OC_ARR_VU_PURGED", 0);
    a.maybe_flush_lits();

    // 6. Test Casio bootloader's exact 0xA000_07B8 sequence (CCR |= 0x0808; CCR = 0)
    // FIRST: mask interrupts (SR.BL=1) and purge ALL dirty lines in O-Cache via 0xF400 scan!
    a.stc_sr(13); // save original SR in r13
    a.mov_l_lit(0, 0x1000_00F0); // BL=1, IMASK=15
    a.or_reg(13, 0);
    a.ldc_sr(0);

    // Flush entire O-Cache (1024 entries @ 0xF400_0000 stride 32)
    let l_fl_loop = a.uid("fl_loop");
    let l_fl_next = a.uid("fl_next");
    a.mov_l_lit(1, 0xF400_0000);
    a.mov_imm(2, 0); // idx = 0..1024
    a.mov_l_lit(3, 1024);
    a.label(&l_fl_loop);
    a.mov_l_load(1, 0);
    a.mov_reg(0, 10);
    a.and_imm(3);
    a.cmp_eq_imm(3);
    a.bf(&l_fl_next);
    // Dirty valid line -> compute P1 addr = (meta & 0x1FFF_E000) | 0x8000_0000 | ((idx & 0xFF) << 5)
    a.mov_l_lit(11, 0x1FFF_E000);
    a.and_reg(11, 10);
    a.mov_l_lit(11, 0x8000_0000);
    a.or_reg(11, 10);
    a.extu_b(2, 11);
    a.shll2(11);
    a.shll2(11);
    a.shll(11);
    a.or_reg(11, 10);
    a.ocbp(10);
    a.label(&l_fl_next);
    a.add_imm(1, 32);
    a.add_imm(2, 1);
    a.cmp_hs(3, 2);
    a.bf(&l_fl_loop);
    a.synco();
    a.maybe_flush_lits();

    // Now ZERO OS/RPC lines are dirty in O-Cache! Make ONLY our scratch line r8 dirty:
    a.mov_l_lit(0, 0x1357_2468);
    a.mov_l_store(0, 9); // P2 backing = 0x13572468
    a.mov_l_load(8, 0); // P1 load into cache
    a.mov_l_lit(0, 0x2468_ACE0);
    a.mov_l_store(0, 8); // P1 write dirty = 0x2468ACE0
    a.mov_l_load(9, 10); // r10 = P2_BEFORE_07B8

    // Execute Casio 0xA000_07B8 exact sequence: CCR |= 0x0808; icbi; CCR = 0; icbi;
    a.mov_l_lit(1, 0xFF00_001C);
    a.mov_l_lit(2, 0xA000_0000);
    a.mov_l_lit(3, 0x0000_0808);
    a.mov_l_load(1, 0);
    a.or_reg(3, 0);
    a.mov_l_store(0, 1); // CCR = 0x090D
    a.icbi(2);
    a.mov_imm(0, 0);
    a.mov_l_store(0, 1); // CCR = 0
    a.icbi(2);

    // Read P2 and P1 while CCR == 0!
    a.mov_l_load(9, 11); // r11 = P2_AFTER_07B8
    a.mov_l_load(8, 12); // r12 = P1_AFTER_07B8_CCR0

    // Restore CCR = 0x0105, icbi, restore SR
    a.mov_l_lit(0, 0x0000_0105);
    a.mov_l_store(0, 1);
    a.icbi(2);
    a.ldc_sr(13);

    emit_probe_rec(&mut a, &mut names, "P2_BEFORE_07B8", 10);
    emit_probe_rec(&mut a, &mut names, "P2_AFTER_07B8", 11);
    emit_probe_rec(&mut a, &mut names, "P1_AFTER_07B8_CCR0", 12);
    a.maybe_flush_lits();

    // 7. O-Cache READ caching + 0xF400 read-hit entry + P2 aliasing + OCBI refresh
    a.ocbp(8);
    a.synco();
    a.mov_l_lit(0, 0x1111_2222);
    a.mov_l_store(0, 9); // P2 write 0x11112222
    a.mov_l_load(8, 0); // P1 read -> allocates O-Cache line (V=1, U=0)
    emit_probe_rec(&mut a, &mut names, "OC_READ_ALLOC", 0);
    a.mov_imm(14, 0);
    emit_scan_oc_vu(&mut a);
    emit_probe_rec(&mut a, &mut names, "OC_ARR_VU_READ_HIT", 0);
    emit_probe_rec(&mut a, &mut names, "OC_ARR_RAW_READ_HIT", 14);
    a.mov_l_lit(0, 0x3333_4444);
    a.mov_l_store(0, 9); // P2 overwrite backing RAM behind O-Cache's back!
    a.mov_l_load(8, 0); // P1 read -> should return STALE 0x11112222 from O-Cache!
    emit_probe_rec(&mut a, &mut names, "OC_P1_STALE_HIT", 0);
    a.emit(0x0893); // ocbi @r8
    a.synco();
    a.mov_l_load(8, 0); // P1 read -> reloads FRESH 0x33334444 from RAM!
    emit_probe_rec(&mut a, &mut names, "OC_P1_FRESH_AFTER_OCBI", 0);
    a.maybe_flush_lits();

    // 8. I-Cache fetch caching + P2 self-modifying overwrite + ICBI refresh
    // Use r10 = r8 + 64 (P1 32B-aligned), r11 = r9 + 64 (P2 uncached)
    a.mov_reg(8, 10);
    a.add_imm(10, 64);
    a.mov_reg(9, 11);
    a.add_imm(11, 64);
    a.ocbp(10);
    a.icbi(10);
    a.synco();
    // Write tiny function via P2: mov #0x11, r0 (0xE011); rts (0x000B); nop (0x0009); nop (0x0009)
    a.mov_l_lit(0, 0xE011_000B);
    a.mov_l_store(0, 11);
    a.mov_l_lit(0, 0x0009_0009);
    a.mov_l_store_disp(0, 11, 1);
    a.synco();
    a.jsr(10); // call via P1 -> fills I-Cache, returns 0x11
    a.nop();
    emit_probe_rec(&mut a, &mut names, "IC_CALL_INITIAL", 0);
    // Overwrite via P2: mov #0x22, r0 (0xE022); rts (0x000B) WITHOUT icbi!
    a.mov_l_lit(0, 0xE022_000B);
    a.mov_l_store(0, 11);
    a.synco();
    a.jsr(10); // call via P1 -> should return STALE 0x11 from I-Cache!
    a.nop();
    emit_probe_rec(&mut a, &mut names, "IC_CALL_STALE_NO_ICBI", 0);
    a.icbi(10); // invalidate I-Cache line!
    a.synco();
    a.jsr(10); // call via P1 -> should return FRESH 0x22!
    a.nop();
    emit_probe_rec(&mut a, &mut names, "IC_CALL_FRESH_AFTER_ICBI", 0);

    a.mov_l_load_postinc(15, 14);
    a.mov_l_load_postinc(15, 13);
    a.mov_l_load_postinc(15, 12);
    a.mov_l_load_postinc(15, 11);
    a.mov_l_load_postinc(15, 10);
    a.mov_l_load_postinc(15, 9);
    a.mov_l_load_postinc(15, 8);
    a.lds_l_pr_pop(15);
    a.mov_imm(0, 0);
    a.rts();
    a.nop();
    (a.finish(0), names)
}

/// Probes WDT (`0xA452`), SCIF0 (`0xA441`), GPIO `0xA405_01C3`, mystery MMIO (`0xA44C`, `0xA4CF`),
/// and LCD T6K11 counter modes (non-destructive).
fn build_probe_wdt_scif_lcd() -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new();
    let mut names = Vec::new();

    a.sts_l_pr_push(15);
    a.mov_l_push(8, 15);
    a.mov_l_push(9, 15);
    a.mov_l_push(10, 15);
    a.mov_l_push(11, 15);
    a.mov_l_push(12, 15);

    // Save MSTPCR0 (0xA415_0030) in r12 and discover which MSTPCR0 bits gate WDT and SCIF0!
    a.mov_l_lit(8, 0xA415_0030);
    a.mov_l_load(8, 12);
    emit_probe_rec(&mut a, &mut names, "MSTPCR0_INIT", 12);

    // Scan bits 0..31 of MSTPCR0: for each bit that is 1 in r12, clear it briefly and test WDT & SCIF0
    a.mov_imm(10, -1); // WDT bit (-1 = none)
    a.mov_imm(11, -1); // SCIF0 bit (-1 = none)
    for bit in [1u32, 2, 7, 12, 13, 17, 19] {
        let l_skip_wdt = a.uid("skip_wdt");
        let l_skip_scif = a.uid("skip_scif");
        a.mov_l_lit(0, !(1u32 << bit));
        a.and_reg(12, 0);
        a.mov_l_store(0, 8); // clear bit in MSTPCR0
        a.nop();
        a.nop();
        a.nop();
        a.nop();
        // Test WDT: write 0x5A42 -> 0xA452_0000, read byte
        a.mov_l_lit(9, 0xA452_0000);
        a.mov_l_lit(0, 0x5A42);
        a.mov_w_store(0, 9);
        a.mov_b_load(9, 0);
        a.extu_b(0, 0);
        a.cmp_eq_imm(0x42);
        a.bf(&l_skip_wdt);
        a.mov_imm(10, bit as i8);
        a.mov_l_lit(0, 0x5A00);
        a.mov_w_store(0, 9);
        a.label(&l_skip_wdt);
        // Test SCIF0: read SCFSR (0xA441_0010) -> non-zero (0x60) when ungated!
        a.mov_l_lit(9, 0xA441_0010);
        a.mov_w_load(9, 0);
        a.extu_w(0, 0);
        a.tst_reg(0, 0);
        a.bt(&l_skip_scif);
        a.mov_imm(11, bit as i8);
        a.label(&l_skip_scif);
        // Restore MSTPCR0
        a.mov_l_store(12, 8);
        a.maybe_flush_lits();
    }
    emit_probe_rec(&mut a, &mut names, "WDT_MSTPCR0_BIT", 10);
    emit_probe_rec(&mut a, &mut names, "SCIF_MSTPCR0_BIT", 11);

    // Also scan MSTPCR2 (0xA415_0038) bits 0..31 to see if WDT is gated by MSTPCR2 (and check 16-bit reads!)
    let l_m2_loop = a.uid("m2_lp");
    let l_m2_next = a.uid("m2_nx");
    a.mov_l_push(13, 15);
    a.mov_l_lit(8, 0xA415_0038);
    a.mov_l_load(8, 13); // r13 = saved MSTPCR2
    a.mov_imm(1, 0); // bit index 0..31
    a.mov_imm(3, -1); // found MSTPCR2 bit
    a.label(&l_m2_loop);
    a.mov_imm(2, 1);
    a.emit(0x421D); // shld r1, r2 -> (1 << bit)
    a.tst_reg(2, 13);
    a.bt(&l_m2_next); // bit already 0 in MSTPCR2 -> skip
    a.emit(0x6227); // not r2, r2
    a.mov_reg(13, 0);
    a.and_reg(2, 0);
    a.mov_l_store(0, 8); // clear bit in MSTPCR2
    a.nop();
    a.nop();
    a.nop();
    a.nop();
    a.mov_l_lit(9, 0xA452_0000);
    a.mov_l_lit(0, 0x5A42);
    a.mov_w_store(0, 9);
    a.mov_w_load(9, 0); // 16-bit read catches BOTH byte 0 and byte 1!
    a.extu_w(0, 0);
    a.tst_reg(0, 0);
    a.bt(&l_m2_next);
    a.mov_reg(1, 3); // found non-zero WDT read!
    a.mov_l_lit(0, 0x5A00);
    a.mov_w_store(0, 9);
    a.label(&l_m2_next);
    a.mov_l_store(13, 8); // restore MSTPCR2
    a.add_imm(1, 1);
    a.mov_imm(0, 32);
    a.cmp_eq(1, 0);
    a.bf(&l_m2_loop);
    a.mov_l_load_postinc(15, 13);
    emit_probe_rec(&mut a, &mut names, "WDT_MSTPCR2_BIT", 3);
    a.mov_l_lit(8, 0xA415_0030); // restore r8 = MSTPCR0 addr!
    a.maybe_flush_lits();

    // Clear BOTH bits (7 and 19, plus whatever was discovered via clearing bits 1,2,7,12,13,17,19 -> wait: just clear bit 7 & bit 19 & bit 17 if found!)
    // Actually compute mask = ~((1<<r10) | (1<<r11)) using shld!
    let l_no_wdt_bit = a.uid("no_wdt_b");
    let l_no_scif_bit = a.uid("no_scif_b");
    a.mov_reg(12, 0);
    a.mov_imm(1, 0);
    a.cmp_ge(1, 10); // T=1 if r10 >= 0
    a.bf(&l_no_wdt_bit);
    a.mov_imm(2, 1);
    a.emit(0x42AD); // shld r10, r2
    a.emit(0x6227); // not r2, r2
    a.and_reg(2, 0);
    a.label(&l_no_wdt_bit);
    a.cmp_ge(1, 11); // T=1 if r11 >= 0
    a.bf(&l_no_scif_bit);
    a.mov_imm(2, 1);
    a.emit(0x42BD); // shld r11, r2
    a.emit(0x6227); // not r2, r2
    a.and_reg(2, 0);
    a.label(&l_no_scif_bit);
    a.mov_l_store(0, 8); // ungate WDT & SCIF0!
    a.nop();
    a.nop();
    a.nop();
    a.nop();
    a.maybe_flush_lits();

    // --- 1. WDT (0xA452_0000) ---
    a.mov_l_lit(8, 0xA452_0000);
    a.mov_b_load(8, 0);
    a.extu_b(0, 0);
    emit_probe_rec(&mut a, &mut names, "WDT_INIT_CNT_B0", 0);
    a.mov_reg(8, 1);
    a.add_imm(1, 4);
    a.mov_b_load(1, 0);
    a.extu_b(0, 0);
    emit_probe_rec(&mut a, &mut names, "WDT_INIT_CSR_B0", 0);

    // Write 0x5A42 -> RWTCNT, read +0 and +1
    a.mov_l_lit(0, 0x5A42);
    a.mov_w_store(0, 8);
    a.mov_b_load(8, 0);
    a.extu_b(0, 0);
    emit_probe_rec(&mut a, &mut names, "WDT_CNT_B0_AFTER_5A42", 0);
    a.mov_reg(8, 1);
    a.add_imm(1, 1);
    a.mov_b_load(1, 0);
    a.extu_b(0, 0);
    emit_probe_rec(&mut a, &mut names, "WDT_CNT_B1_AFTER_5A42", 0);

    // Write 0xA507 -> RWTCSR (+4), read +4 and +5
    a.mov_reg(8, 9);
    a.add_imm(9, 4);
    a.mov_l_lit(0, 0xA507);
    a.mov_w_store(0, 9);
    a.mov_b_load(9, 0);
    a.extu_b(0, 0);
    emit_probe_rec(&mut a, &mut names, "WDT_CSR_B0_AFTER_A507", 0);
    a.mov_reg(9, 1);
    a.add_imm(1, 1);
    a.mov_b_load(1, 0);
    a.extu_b(0, 0);
    emit_probe_rec(&mut a, &mut names, "WDT_CSR_B1_AFTER_A507", 0);

    // Safe interval-timer tick: RWTCNT=0x5A00, RWTCSR=0xA581 (TME=1, WT/IT=0, CKS=1 => 512Hz), wait 4 R64 ticks (~31.25ms => ~16)
    a.mov_l_lit(0, 0x5A00);
    a.mov_w_store(0, 8);
    a.mov_l_lit(0, 0xA581);
    a.mov_w_store(0, 9);
    emit_wait_r64_probe(&mut a, 4);
    a.mov_l_lit(0, 0xA500);
    a.mov_w_store(0, 9); // stop WDT
    a.mov_b_load(8, 0);
    a.extu_b(0, 0);
    emit_probe_rec(&mut a, &mut names, "WDT_TICK_31MS_CKS1", 0);
    a.mov_l_lit(0, 0x5A00);
    a.mov_w_store(0, 8);
    a.maybe_flush_lits();

    // --- 2. SCIF0 (0xA441_0000) ---
    a.mov_l_lit(8, 0xA441_0000);
    // Clear any latched SCFSR flags from prior runs so SCIF_INIT_SCFSR starts cleanly
    a.mov_reg(8, 1);
    a.add_imm(1, 0x10);
    a.mov_imm(0, 0);
    a.mov_w_store(0, 1);
    a.mov_w_load(8, 0);
    a.extu_w(0, 0);
    emit_probe_rec(&mut a, &mut names, "SCIF_INIT_SCSMR", 0);
    a.mov_reg(8, 1);
    a.add_imm(1, 0x10);
    a.mov_w_load(1, 0);
    a.extu_w(0, 0);
    emit_probe_rec(&mut a, &mut names, "SCIF_INIT_SCFSR", 0);
    a.mov_reg(8, 1);
    a.add_imm(1, 0x1C);
    a.mov_w_load(1, 0);
    a.extu_w(0, 0);
    emit_probe_rec(&mut a, &mut names, "SCIF_INIT_SCFDR", 0);

    // Configure SCIF0 loopback: SCSCR=0, SCSMR=0, SCBRR=0, SCFCR=7 (reset+loop), SCFCR=1 (loop), SCSCR=0x30 (TE|RE)
    a.mov_imm(0, 0);
    a.mov_reg(8, 9);
    a.add_imm(9, 0x08);
    a.mov_w_store(0, 9); // SCSCR = 0
    a.mov_w_store(0, 8); // SCSMR = 0
    a.mov_reg(8, 1);
    a.add_imm(1, 0x04);
    a.mov_b_store(0, 1); // SCBRR = 0 (fastest baud)
    a.mov_reg(8, 1);
    a.add_imm(1, 0x18);
    a.mov_imm(0, 7);
    a.mov_w_store(0, 1); // SCFCR = TFRST|RFRST|LOOP
    a.mov_imm(0, 1);
    a.mov_w_store(0, 1); // SCFCR = LOOP
    a.mov_imm(0, 0x30);
    a.mov_w_store(0, 9); // SCSCR = TE|RE

    // Send 0x5A, 0xA5 into SCFTDR (+0x0C)
    a.mov_reg(8, 1);
    a.add_imm(1, 0x0C);
    a.mov_imm(0, 0x5A);
    a.mov_b_store(0, 1);
    a.mov_l_lit(0, 0xA5);
    a.mov_b_store(0, 1);

    // Wait ~15000 cycles (~500us) so physical SCIF serial shifter completes 2 bytes in loopback
    let l_scif_wait = a.uid("scif_w");
    a.mov_l_lit(2, 5000);
    a.label(&l_scif_wait);
    a.dt(2);
    a.bf(&l_scif_wait);

    a.mov_reg(8, 1);
    a.add_imm(1, 0x1C);
    a.mov_w_load(1, 0);
    a.extu_w(0, 0);
    emit_probe_rec(&mut a, &mut names, "SCIF_LOOP_SCFDR", 0);
    a.mov_reg(8, 1);
    a.add_imm(1, 0x14);
    a.mov_b_load(1, 0);
    a.extu_b(0, 0);
    emit_probe_rec(&mut a, &mut names, "SCIF_LOOP_RX0", 0);
    a.mov_b_load(1, 0);
    a.extu_b(0, 0);
    emit_probe_rec(&mut a, &mut names, "SCIF_LOOP_RX1", 0);
    a.mov_reg(8, 1);
    a.add_imm(1, 0x1C);
    a.mov_w_load(1, 0);
    a.extu_w(0, 0);
    emit_probe_rec(&mut a, &mut names, "SCIF_LOOP_SCFDR_AFTER", 0);

    // Restore SCIF0 cleanly (including clearing latched SCFSR flags)
    a.mov_imm(0, 0);
    a.mov_w_store(0, 9); // SCSCR = 0
    a.mov_reg(8, 1);
    a.add_imm(1, 0x10);
    a.mov_w_store(0, 1); // clear SCFSR RDF/DR
    a.mov_reg(8, 1);
    a.add_imm(1, 0x18);
    a.mov_w_store(0, 1); // SCFCR = 0
    a.mov_reg(8, 1);
    a.add_imm(1, 0x04);
    a.mov_imm(0, -1);
    a.mov_b_store(0, 1); // SCBRR = 0xFF
    a.maybe_flush_lits();

    // --- 3. GPIO 0xA405_01C3 & mystery MMIO blocks (0xA44C, 0xA4CF) ---
    a.mov_l_lit(8, 0xA405_01C3);
    a.mov_b_load(8, 10);
    a.extu_b(10, 10);
    emit_probe_rec(&mut a, &mut names, "GPIO_01C3_INIT", 10);
    a.mov_imm(0, 0);
    a.mov_b_store(0, 8);
    a.mov_b_load(8, 0);
    a.extu_b(0, 0);
    emit_probe_rec(&mut a, &mut names, "GPIO_01C3_AFTER_W0", 0);
    a.mov_b_store(10, 8); // restore

    a.mov_l_lit(8, 0xA44C_0000);
    a.mov_w_load(8, 0);
    a.extu_w(0, 0);
    emit_probe_rec(&mut a, &mut names, "MMIO_A44C_0000", 0);
    a.mov_reg(8, 1);
    a.add_imm(1, 0x04);
    a.mov_w_load(1, 0);
    a.extu_w(0, 0);
    emit_probe_rec(&mut a, &mut names, "MMIO_A44C_0004", 0);
    a.mov_reg(8, 1);
    a.add_imm(1, 0x06);
    a.mov_b_load(1, 0);
    a.extu_b(0, 0);
    emit_probe_rec(&mut a, &mut names, "MMIO_A44C_0006", 0);
    a.mov_reg(8, 1);
    a.add_imm(1, 0x20);
    a.mov_b_load(1, 0);
    a.extu_b(0, 0);
    emit_probe_rec(&mut a, &mut names, "MMIO_A44C_0020", 0);

    a.mov_l_lit(8, 0xA4CF_0020);
    a.mov_w_load(8, 0);
    a.extu_w(0, 0);
    emit_probe_rec(&mut a, &mut names, "MMIO_A4CF_0020", 0);
    a.add_imm(8, 2);
    a.mov_w_load(8, 0);
    a.extu_w(0, 0);
    emit_probe_rec(&mut a, &mut names, "MMIO_A4CF_0022", 0);
    a.maybe_flush_lits();

    // --- 4. LCD T6K11 counter modes (R1=0x01 inc col, R1=0x00 dec col) on row 63 cols 0..3 ---
    a.mov_l_lit(8, 0xB400_0000); // LCD select
    a.mov_l_lit(9, 0xB401_0000); // LCD data
    // Set R1 = 0x01 (inc col), R4 = 0xBF (row 63), R4 = 0x00 (col 0), select R7 and write 4 bytes
    a.mov_imm(0, 1);
    a.mov_b_store(0, 8);
    a.mov_imm(0, 1);
    a.mov_b_store(0, 9);
    a.mov_imm(0, 4);
    a.mov_b_store(0, 8);
    a.mov_l_lit(0, 0xBF);
    a.mov_b_store(0, 9);
    a.mov_imm(0, 0);
    a.mov_b_store(0, 9);
    a.mov_imm(0, 7);
    a.mov_b_store(0, 8);
    // Write 0xAA, 0x55, 0xCC, 0x33
    a.mov_l_lit(0, 0xAA);
    a.mov_b_store(0, 9);
    a.mov_imm(0, 0x55);
    a.mov_b_store(0, 9);
    a.mov_l_lit(0, 0xCC);
    a.mov_b_store(0, 9);
    a.mov_imm(0, 0x33);
    a.mov_b_store(0, 9);

    // Switch to R1 = 0x00 (dec col), set row 63 col 3, read 4 bytes packed into r10!
    a.mov_imm(0, 1);
    a.mov_b_store(0, 8);
    a.mov_imm(0, 0);
    a.mov_b_store(0, 9);
    a.mov_imm(0, 4);
    a.mov_b_store(0, 8);
    a.mov_l_lit(0, 0xBF);
    a.mov_b_store(0, 9);
    a.mov_imm(0, 3);
    a.mov_b_store(0, 9);
    a.mov_imm(0, 7);
    a.mov_b_store(0, 8);
    a.mov_imm(10, 0);
    for _ in 0..4 {
        a.shll8(10);
        a.mov_b_load(9, 0);
        a.extu_b(0, 0);
        a.or_reg(0, 10);
    }
    emit_probe_rec(&mut a, &mut names, "LCD_DEC_COL_READ4", 10);

    // Restore R1=0x01 and clear row 63 cols 0..3
    a.mov_imm(0, 1);
    a.mov_b_store(0, 8);
    a.mov_imm(0, 1);
    a.mov_b_store(0, 9);
    a.mov_imm(0, 4);
    a.mov_b_store(0, 8);
    a.mov_l_lit(0, 0xBF);
    a.mov_b_store(0, 9);
    a.mov_imm(0, 0);
    a.mov_b_store(0, 9);
    a.mov_imm(0, 7);
    a.mov_b_store(0, 8);
    a.mov_imm(0, 0);
    for _ in 0..4 {
        a.mov_b_store(0, 9);
    }

    // Restore MSTPCR0 (0xA415_0030) from r12!
    a.mov_l_lit(8, 0xA415_0030);
    a.mov_l_store(12, 8);

    a.mov_l_load_postinc(15, 12);
    a.mov_l_load_postinc(15, 11);
    a.mov_l_load_postinc(15, 10);
    a.mov_l_load_postinc(15, 9);
    a.mov_l_load_postinc(15, 8);
    a.lds_l_pr_pop(15);
    a.mov_imm(0, 0);
    a.rts();
    a.nop();
    (a.finish(0), names)
}

// ---------------------------------------------------------------------------
// Differential CPU & SH4AL-DSP ISA Fuzzer (Live Silicon vs Emulator)
// ---------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        })
    }
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn next_u32(&mut self) -> u32 {
        self.next_u64() as u32
    }
    fn next_usize(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }
    /// Biased 32-bit value generator mixing tricky boundary constants with random values.
    fn next_edge_u32(&mut self) -> u32 {
        const EDGES: &[u32] = &[
            0x0000_0000,
            0x0000_0001,
            0xFFFF_FFFF,
            0x7FFF_FFFF,
            0x8000_0000,
            0x0000_7FFF,
            0x0000_8000,
            0xFFFF_8000,
            0xFFFF_7FFF,
            0x0001_0000,
            0xFFFF_0000,
            0x0000_001F,
            0xFFFF_FFE0,
            0x0000_0020,
            0xFFFF_FFE1,
            0x5555_5555,
            0xAAAA_AAAA,
            0x1234_5678,
            0x8765_4321,
        ];
        if self.next_usize(3) == 0 {
            EDGES[self.next_usize(EDGES.len())]
        } else {
            self.next_u32()
        }
    }
}

struct CpuFuzzCase {
    init_r: [u32; 4],
    init_mach: u32,
    init_macl: u32,
    init_sr_flags: u32, // subset of M/Q/S/T (0x0303)
    ua_off: u32,        // 0..4 unaligned offset for MOVUA.L
    init_mem: [u32; 8], // 32 bytes of scratch RAM
    ops: Vec<u16>,
}

fn gen_cpu_fuzz_case(rng: &mut Rng) -> CpuFuzzCase {
    let init_r = [
        rng.next_edge_u32(),
        rng.next_edge_u32(),
        rng.next_edge_u32(),
        rng.next_edge_u32(),
    ];
    let init_mach = rng.next_edge_u32();
    let init_macl = rng.next_edge_u32();
    let mut init_sr_flags = 0u32;
    if rng.next_usize(2) == 1 {
        init_sr_flags |= 1 << 0; // T
    }
    if rng.next_usize(2) == 1 {
        init_sr_flags |= 1 << 1; // S (MAC saturation)
    }
    if rng.next_usize(2) == 1 {
        init_sr_flags |= 1 << 8; // Q
    }
    if rng.next_usize(2) == 1 {
        init_sr_flags |= 1 << 9; // M
    }
    let ua_off = rng.next_u32() & 3;
    let mut init_mem = [0u32; 8];
    for slot in &mut init_mem {
        *slot = rng.next_edge_u32();
    }

    let mut ops = Vec::with_capacity(12);
    let mut mac_count = 0usize;
    let mut ua_count = 0usize;
    for _ in 0..12 {
        let rn = rng.next_usize(4) as u16;
        let rm = rng.next_usize(4) as u16;
        let imm8 = (rng.next_u32() & 0xFF) as u16;
        let op = match rng.next_usize(62) {
            0 => 0x300C | (rn << 8) | (rm << 4),  // add rm, rn
            1 => 0x300E | (rn << 8) | (rm << 4),  // addc rm, rn
            2 => 0x300F | (rn << 8) | (rm << 4),  // addv rm, rn
            3 => 0x7000 | (rn << 8) | imm8,       // add #imm, rn
            4 => 0x3008 | (rn << 8) | (rm << 4),  // sub rm, rn
            5 => 0x300A | (rn << 8) | (rm << 4),  // subc rm, rn
            6 => 0x300B | (rn << 8) | (rm << 4),  // subv rm, rn
            7 => 0x600B | (rn << 8) | (rm << 4),  // neg rm, rn
            8 => 0x600A | (rn << 8) | (rm << 4),  // negc rm, rn
            9 => 0x3000 | (rn << 8) | (rm << 4),  // cmp/eq rm, rn
            10 => 0x8800 | imm8,                  // cmp/eq #imm, r0
            11 => 0x3002 | (rn << 8) | (rm << 4), // cmp/hs rm, rn
            12 => 0x3003 | (rn << 8) | (rm << 4), // cmp/ge rm, rn
            13 => 0x3006 | (rn << 8) | (rm << 4), // cmp/hi rm, rn
            14 => 0x3007 | (rn << 8) | (rm << 4), // cmp/gt rm, rn
            15 => 0x4011 | (rn << 8),             // cmp/pz rn
            16 => 0x4015 | (rn << 8),             // cmp/pl rn
            17 => 0x200C | (rn << 8) | (rm << 4), // cmp/str rm, rn
            18 => 0x2009 | (rn << 8) | (rm << 4), // and rm, rn
            19 => 0x200B | (rn << 8) | (rm << 4), // or rm, rn
            20 => 0x200A | (rn << 8) | (rm << 4), // xor rm, rn
            21 => 0x6007 | (rn << 8) | (rm << 4), // not rm, rn
            22 => 0x2008 | (rn << 8) | (rm << 4), // tst rm, rn
            23 => 0xC900 | imm8,                  // and #imm, r0
            24 => 0xCB00 | imm8,                  // or #imm, r0
            25 => 0xCA00 | imm8,                  // xor #imm, r0
            26 => 0xC800 | imm8,                  // tst #imm, r0
            27 => 0x4000 | (rn << 8),             // shll rn
            28 => 0x4001 | (rn << 8),             // shlr rn
            29 => 0x4020 | (rn << 8),             // shal rn
            30 => 0x4021 | (rn << 8),             // shar rn
            31 => 0x4008 | (rn << 8),             // shll2 rn
            32 => 0x4009 | (rn << 8),             // shlr2 rn
            33 => 0x4018 | (rn << 8),             // shll8 rn
            34 => 0x4019 | (rn << 8),             // shlr8 rn
            35 => 0x4028 | (rn << 8),             // shll16 rn
            36 => 0x4029 | (rn << 8),             // shlr16 rn
            37 => 0x4004 | (rn << 8),             // rotl rn
            38 => 0x4005 | (rn << 8),             // rotr rn
            39 => 0x4024 | (rn << 8),             // rotcl rn
            40 => 0x4025 | (rn << 8),             // rotcr rn
            41 => 0x400C | (rn << 8) | (rm << 4), // shad rm, rn
            42 => 0x400D | (rn << 8) | (rm << 4), // shld rm, rn
            43 => 0x600E | (rn << 8) | (rm << 4), // exts.b rm, rn
            44 => 0x600F | (rn << 8) | (rm << 4), // exts.w rm, rn
            45 => 0x600C | (rn << 8) | (rm << 4), // extu.b rm, rn
            46 => 0x600D | (rn << 8) | (rm << 4), // extu.w rm, rn
            47 => 0x6008 | (rn << 8) | (rm << 4), // swap.b rm, rn
            48 => 0x6009 | (rn << 8) | (rm << 4), // swap.w rm, rn
            49 => 0x200D | (rn << 8) | (rm << 4), // xtrct rm, rn
            50 => 0x200F | (rn << 8) | (rm << 4), // muls.w rm, rn
            51 => 0x200E | (rn << 8) | (rm << 4), // mulu.w rm, rn
            52 => 0x0007 | (rn << 8) | (rm << 4), // mul.l rm, rn
            53 => 0x300D | (rn << 8) | (rm << 4), // dmuls.l rm, rn
            54 => 0x3005 | (rn << 8) | (rm << 4), // dmulu.l rm, rn
            55 => 0x2007 | (rn << 8) | (rm << 4), // div0s rm, rn
            56 => 0x3004 | (rn << 8) | (rm << 4), // div1 rm, rn
            57 => 0x0029 | (rn << 8),             // movt rn
            58 => 0x4010 | (rn << 8),             // dt rn
            59 => {
                // MAC.W @r11+, @r12+ (2B stride) or MAC.L @r5+, @r7+ (4B stride) — keep alignments separate!
                if mac_count < 3 {
                    mac_count += 1;
                    if rng.next_usize(2) == 0 {
                        0x4CBFu16
                    } else {
                        0x075Fu16
                    }
                } else {
                    0x0019 // div0u
                }
            }
            60 => {
                // MOVUA.L @r9, r0 or @r9+, r0 (unaligned!)
                if ua_count < 3 {
                    ua_count += 1;
                    if rng.next_usize(2) == 0 {
                        0x49A9
                    } else {
                        0x49E9
                    }
                } else {
                    0x0028 // clrmac
                }
            }
            _ => {
                // TAS.B @r5, CLRS/SETS, CLRT/SETT, MOVLI/MOVCO
                match rng.next_usize(7) {
                    0 => 0x451B, // tas.b @r5
                    1 => 0x0048, // clrs
                    2 => 0x0058, // sets
                    3 => 0x0008, // clrt
                    4 => 0x0018, // sett
                    5 => 0x0563, // movli.l @r5, r0
                    _ => 0x0573, // movco.l r0, @r5
                }
            }
        };
        ops.push(op);
    }

    CpuFuzzCase {
        init_r,
        init_mach,
        init_macl,
        init_sr_flags,
        ua_off,
        init_mem,
        ops,
    }
}

fn build_cpu_fuzz_batch(cases: &[CpuFuzzCase]) -> Vec<u8> {
    let mut a = Asm::new();
    a.sts_l_pr_push(15);
    a.mov_l_push(8, 15);
    a.mov_l_push(9, 15);
    a.mov_l_push(10, 15);
    a.mov_l_push(11, 15);
    a.mov_l_push(12, 15);
    // r8 = saved original SR (base with M/Q/S/T cleared in r10)
    a.stc_sr(8);
    a.mov_l_lit(0, !0x0000_0303u32);
    a.mov_reg(8, 10);
    a.and_reg(0, 10);

    for c in cases {
        // Initialize 32 bytes of scratch RAM at r6
        for (wi, &val) in c.init_mem.iter().enumerate() {
            a.mov_l_lit(0, val);
            a.mov_l_store_disp(0, 6, wi as u16);
        }
        // Set r5 = r6, r7 = r6 + 16 (4B aligned), r11 = r6, r12 = r6 + 16 (2B aligned), r9 = r6 + ua_off
        a.mov_reg(6, 5);
        a.mov_reg(6, 7);
        a.add_imm(7, 16);
        a.mov_reg(6, 11);
        a.mov_reg(7, 12);
        a.mov_reg(6, 9);
        if c.ua_off != 0 {
            a.add_imm(9, c.ua_off as i8);
        }
        // Load MACH, MACL
        a.mov_l_lit(0, c.init_mach);
        a.emit(0x400A); // lds r0, mach
        a.mov_l_lit(0, c.init_macl);
        a.emit(0x401A); // lds r0, macl
        // Set SR = r10 | init_sr_flags
        a.mov_l_lit(0, c.init_sr_flags);
        a.or_reg(10, 0);
        a.ldc_sr(0);
        // Load r0..r3
        for reg in 0..4u16 {
            a.mov_l_lit(reg, c.init_r[reg as usize]);
        }
        // Execute the 12 randomized instructions!
        for &op in &c.ops {
            a.emit(op);
        }
        // Store 8 output words: r0, r1, r2, r3, mach, macl, sr&0x0303, scratch[0]
        a.mov_l_store_disp(0, 4, 0);
        a.mov_l_store_disp(1, 4, 1);
        a.mov_l_store_disp(2, 4, 2);
        a.mov_l_store_disp(3, 4, 3);
        a.emit(0x000A); // sts mach, r0
        a.mov_l_store_disp(0, 4, 4);
        a.emit(0x001A); // sts macl, r0
        a.mov_l_store_disp(0, 4, 5);
        a.stc_sr(0);
        a.mov_l_lit(1, 0x0000_0303);
        a.and_reg(1, 0);
        a.mov_l_store_disp(0, 4, 6);
        a.mov_l_load(6, 0);
        a.mov_l_store_disp(0, 4, 7);
        a.add_imm(4, 32);
        a.maybe_flush_lits();
    }

    // Restore SR and callee-saved regs
    a.ldc_sr(8);
    a.mov_l_load_postinc(15, 12);
    a.mov_l_load_postinc(15, 11);
    a.mov_l_load_postinc(15, 10);
    a.mov_l_load_postinc(15, 9);
    a.mov_l_load_postinc(15, 8);
    a.lds_l_pr_pop(15);
    a.mov_imm(0, 0);
    a.rts();
    a.nop();
    a.finish(0)
}

fn exec_in_emu(flags: u32, out_len: u32, code: &[u8]) -> (Vec<u32>, Option<u32>) {
    let mut m = Machine::new();
    let code_base: u32 = 0x8802_07C8;
    let out_base: u32 = 0x8801_EFC0;
    let scratch_base: u32 = 0x8801_FFC0;
    let sp_init: u32 = 0x8801_E7B8;
    let ret_sentinel: u32 = 0x8800_0000;

    for (i, &b) in code.iter().enumerate() {
        m.bus
            .write8(code_base + i as u32, b)
            .expect("write emu code");
    }
    m.bus.ccr = 0x0000_0105;
    let entry = if (flags & EXEC_FLAG_UNCACHED) != 0 {
        code_base | 0x2000_0000
    } else {
        code_base
    };
    m.cpu.pc = entry;
    m.cpu.pr = ret_sentinel;
    m.cpu.r[4] = out_base;
    m.cpu.r[5] = out_len;
    m.cpu.r[6] = scratch_base;
    m.cpu.r[7] = entry;
    m.cpu.r[15] = sp_init;
    m.cpu.sr = 0x4000_00F0;

    let mut fault = None;
    for _ in 0..5_000_000u64 {
        if m.cpu.pc == ret_sentinel {
            break;
        }
        if m.cpu.last_illegal.is_some() {
            if m.cpu.vbr == 0 {
                fault = Some(0x180);
                break;
            }
            m.cpu.last_illegal = None;
        }
        m.step_instruction();
    }
    let words = (out_len / 4) as usize;
    let mut out = vec![0u32; words];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = m
            .bus
            .read32((out_base | 0x2000_0000) + (i as u32) * 4)
            .unwrap_or(0);
    }
    (out, fault)
}

fn run_fuzz_cpu(batches: usize, seed: u64, emu_only: bool) {
    const CASES_PER_BATCH: usize = 40;
    let mut rng = Rng::new(seed);
    let mut client = if emu_only {
        None
    } else {
        Some(UsbRpcClient::open().unwrap_or_else(|e| {
            eprintln!("USB Error: {e}");
            process::exit(1);
        }))
    };

    let mut total_cases = 0usize;
    let mut total_ops = 0usize;
    let mut total_diffs = 0usize;
    const WORD_NAMES: [&str; 8] = ["R0", "R1", "R2", "R3", "MACH", "MACL", "SR_MQST", "MEM0"];

    for b in 0..batches {
        let cases: Vec<CpuFuzzCase> = (0..CASES_PER_BATCH)
            .map(|_| gen_cpu_fuzz_case(&mut rng))
            .collect();
        let code = build_cpu_fuzz_batch(&cases);
        assert!(
            code.len() as u32 <= MAX_PAYLOAD - 16,
            "fuzz batch code {} exceeds MAX_PAYLOAD",
            code.len()
        );
        let out_len = (CASES_PER_BATCH * 8 * 4) as u32;
        let (emu_out, emu_fault) = exec_in_emu(EXEC_FLAG_CATCH_EXC, out_len, &code);
        assert!(
            emu_fault.is_none(),
            "CPU fuzz batch {b} faulted in emulator: {emu_fault:X?}"
        );

        total_cases += cases.len();
        total_ops += cases.len() * 12;

        if let Some(c) = &mut client {
            let resp = c
                .exec(EXEC_FLAG_CATCH_EXC, out_len, &code)
                .unwrap_or_else(|e| panic!("USB EXEC batch {b} failed: {e}"));
            if resp.status == STATUS_EXEC_EXCEPTION {
                let expevt = u32::from_be_bytes(resp.payload[0..4].try_into().unwrap());
                let tea = u32::from_be_bytes(resp.payload[4..8].try_into().unwrap());
                let spc = u32::from_be_bytes(resp.payload[8..12].try_into().unwrap());
                panic!(
                    "CPU fuzz batch {b} caught SILICON EXCEPTION: EXPEVT=0x{expevt:X} TEA=0x{tea:08X} SPC=0x{spc:08X}"
                );
            }
            assert_eq!(resp.status, STATUS_OK);
            let real_out: Vec<u32> = resp
                .payload
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&ch| u32::from_be_bytes(ch))
                .collect();

            for (ci, case) in cases.iter().enumerate() {
                let base = ci * 8;
                let mut case_diff = false;
                for w in 0..8 {
                    if real_out[base + w] != emu_out[base + w] {
                        case_diff = true;
                        break;
                    }
                }
                if case_diff {
                    total_diffs += 1;
                    if total_diffs <= 10 {
                        println!(
                            "DIFF batch={b} case={ci} init R=[{:08X},{:08X},{:08X},{:08X}] MACH={:08X} MACL={:08X} SR={:04X} ua={}",
                            case.init_r[0],
                            case.init_r[1],
                            case.init_r[2],
                            case.init_r[3],
                            case.init_mach,
                            case.init_macl,
                            case.init_sr_flags,
                            case.ua_off
                        );
                        for (oi, &op) in case.ops.iter().enumerate() {
                            println!(
                                "    [{oi:02}] 0x{op:04X}  {}",
                                sh7305::disasm::disassemble(op, 0)
                            );
                        }
                        for w in 0..8 {
                            let r = real_out[base + w];
                            let e = emu_out[base + w];
                            if r != e {
                                println!("    {:<8} REAL=0x{r:08X}  EMU=0x{e:08X}", WORD_NAMES[w]);
                            }
                        }
                    }
                }
            }
        }
    }

    if emu_only {
        println!(
            "CPU fuzz (EMU ONLY): {total_cases} cases ({total_ops} insns) across {batches} batches OK (0 faults)"
        );
    } else {
        println!(
            "=== CPU Differential Fuzz: {total_cases} cases ({total_ops} insns, seed={seed}) -> {total_diffs} cases differed ==="
        );
    }
}

struct DspFuzzCase {
    init_a0: u32,
    init_a0g: u8,
    init_a1: u32,
    init_a1g: u8,
    init_x0: u32,
    init_x1: u32,
    init_y0: u32,
    init_y1: u32,
    init_m0: u32,
    init_m1: u32,
    init_dsr: u32,
    sat: bool,
    /// List of `(op1, Option<op2>)`: 16-bit MOVS/MOVXY or 32-bit `0xF8xx + op2`.
    ops: Vec<(u16, Option<u16>)>,
}

fn gen_dsp_fuzz_case(rng: &mut Rng) -> DspFuzzCase {
    let edge_dsp = |rng: &mut Rng| -> u32 {
        if rng.next_usize(4) == 0 {
            // Small upper-16 shift/fractional edge values
            const DSP_EDGES: &[u32] = &[
                0x0000_0000,
                0x0001_0000,
                0xFFFF_0000,
                0x7FFF_0000,
                0x8000_0000,
                0x7FFF_FFFF,
                0x8000_0000,
                0x0003_0000,
                0xFFFD_0000,
                0x0010_0000,
                0xFFF0_0000,
                0x4000_0000,
                0xC000_0000,
            ];
            DSP_EDGES[rng.next_usize(DSP_EDGES.len())]
        } else {
            rng.next_edge_u32()
        }
    };
    let init_a0 = edge_dsp(rng);
    let init_a0g = if rng.next_usize(3) == 0 {
        rng.next_u32() as u8
    } else if (init_a0 as i32) < 0 {
        0xFF
    } else {
        0x00
    };
    let init_a1 = edge_dsp(rng);
    let init_a1g = if rng.next_usize(3) == 0 {
        rng.next_u32() as u8
    } else if (init_a1 as i32) < 0 {
        0xFF
    } else {
        0x00
    };
    let init_x0 = edge_dsp(rng);
    let init_x1 = edge_dsp(rng);
    let init_y0 = edge_dsp(rng);
    let init_y1 = edge_dsp(rng);
    let init_m0 = edge_dsp(rng);
    let init_m1 = edge_dsp(rng);
    // DSR: valid CS (bits 3..1 = 0..=5), DC (bit 0)
    let cs = (rng.next_usize(6) as u32) << 1;
    let dc = rng.next_u32() & 1;
    let init_dsr = cs | dc;
    let sat = rng.next_usize(2) == 1;

    // Valid Dz destinations for ALU: A1(5), A0(7), X0(8), X1(9), Y0(A), Y1(B), M0(C), M1(E)
    const ALU_DZ: &[u16] = &[0x5, 0x7, 0x8, 0x9, 0xA, 0xB, 0xC, 0xE];
    let mut ops = Vec::with_capacity(6);
    for _ in 0..6 {
        let xx = (rng.next_usize(4) as u16) << 6;
        let yy = (rng.next_usize(4) as u16) << 4;
        let dz = ALU_DZ[rng.next_usize(ALU_DZ.len())];
        let cond = ((rng.next_usize(3) + 1) as u16) << 8; // 1=uncond, 2=DCT, 3=DCF
        let item = match rng.next_usize(24) {
            0 => (0xF800, Some(0xB000 | xx | yy | dz)), // PADDC
            1 => (0xF800, Some(0xB000 | cond | xx | yy | dz)), // PADD (uncond/DCT/DCF)
            2 => (0xF800, Some(0xA000 | xx | yy | dz)), // PSUBC
            3 => (0xF800, Some(0xA000 | cond | xx | yy | dz)), // PSUB Sx, Sy, Dz
            4 => (0xF800, Some(0x8400 | cond | xx | yy | dz)), // PSUB Sy, Sx, Dz
            5 => (0xF800, Some(0x9400 | cond | xx | yy | dz)), // PAND
            6 => (0xF800, Some(0xA400 | cond | xx | yy | dz)), // PXOR
            7 => (0xF800, Some(0xB400 | cond | xx | yy | dz)), // POR
            8 => (0xF800, Some(0x8C00 | cond | dz)),    // PCLR
            9 => (0xF800, Some(0x8800 | xx | dz)),      // PABS Sx, Dz
            10 => (0xF800, Some(0xA800 | yy | dz)),     // PABS Sy, Dz
            11 => (0xF800, Some(0x8800 | cond | xx | dz)), // PDEC Sx, Dz
            12 => (0xF800, Some(0xA800 | cond | yy | dz)), // PDEC Sy, Dz
            13 => (0xF800, Some(0x9800 | cond | xx | dz)), // PINC Sx, Dz
            14 => (0xF800, Some(0xB800 | cond | yy | dz)), // PINC Sy, Dz
            15 => (0xF800, Some(0x9000 | cond | xx | yy | dz)), // PSHA Sx, Sy, Dz
            16 => (0xF800, Some(0x9C00 | cond | xx | dz)), // PDMSB Sx, Dz
            17 => (0xF800, Some(0xBC00 | cond | yy | dz)), // PDMSB Sy, Dz
            18 => (0xF800, Some(0xC800 | cond | xx | dz)), // PNEG Sx, Dz
            19 => (0xF800, Some(0xD800 | cond | xx | dz)), // PCOPY Sx, Dz
            20 => (0xF800, Some(0x8000 | cond | xx | yy | dz)), // PSHL Sx, Sy, Dz
            21 => {
                // PSHL #imm / PSHA #imm (limit imm to -16..=16)
                let sh = ((rng.next_usize(33) as i32) - 16) as u16 & 0x7F;
                let arith = if rng.next_usize(2) == 0 {
                    0x0000
                } else {
                    0x1000
                };
                (0xF800, Some(arith | (sh << 4) | dz))
            }
            22 => {
                // PMULS (0x4xxx) / PSUB+PMULS (0x6xxx) / PADD+PMULS (0x7xxx)
                let ee = (rng.next_usize(4) as u16) << 10;
                let ff = (rng.next_usize(4) as u16) << 8;
                let dg = (rng.next_usize(2) as u16) << 2;
                let du = rng.next_usize(4) as u16;
                let op2 = match rng.next_usize(3) {
                    0 => 0x4000 | ee | ff | dg, // pure PMULS: bits 7..3,1..0 = 0
                    1 => 0x6000 | ee | ff | xx | yy | dg | du,
                    _ => 0x7000 | ee | ff | xx | yy | dg | du,
                };
                (0xF800, Some(op2))
            }
            _ => {
                // MOVS.W / MOVS.L load/store via @r2 (r2 = scratch_buf, 4B aligned)
                let ds = ALU_DZ[rng.next_usize(ALU_DZ.len())];
                let is_long = (rng.next_usize(2) as u16) << 1;
                let is_store = rng.next_usize(2) as u16;
                // AA=2 (r2), MM=1 (@r2) -> 0xF604 | (ds<<4) | is_long | is_store
                (0xF604 | (ds << 4) | is_long | is_store, None)
            }
        };
        ops.push(item);
    }

    DspFuzzCase {
        init_a0,
        init_a0g,
        init_a1,
        init_a1g,
        init_x0,
        init_x1,
        init_y0,
        init_y1,
        init_m0,
        init_m1,
        init_dsr,
        sat,
        ops,
    }
}

fn build_dsp_fuzz_batch(cases: &[DspFuzzCase]) -> Vec<u8> {
    let mut a = Asm::new();
    a.sts_l_pr_push(15);
    a.mov_l_push(8, 15);
    a.mov_l_push(9, 15);
    a.mov_l_push(10, 15);
    a.mov_l_push(14, 15);

    a.stc_sr(8); // saved original SR
    a.mov_l_lit(0, !0x0000_0002u32); // clear S bit in base
    a.mov_reg(8, 9);
    a.and_reg(0, 9);
    a.mov_l_lit(0, 0x0000_1000); // DSP=1
    a.or_reg(0, 9); // r9 = base SR with DSP=1, S=0
    a.mov_reg(4, 14); // r14 = out_ptr
    a.mov_reg(6, 2); // r2 = scratch_buf (for MOVS load/store)

    for c in cases {
        // Set SR = r9 | (sat ? 2 : 0)
        a.mov_reg(9, 0);
        if c.sat {
            a.mov_imm(1, 2);
            a.or_reg(1, 0);
        }
        a.ldc_sr(0);

        // Initialize scratch word for MOVS
        a.mov_l_lit(0, c.init_x0 ^ c.init_y0);
        a.mov_l_store(0, 2);

        // Load A0(7), A0G(F), A1(5), A1G(D), X0(8), X1(9), Y0(A), Y1(B), M0(C), M1(E), DSR
        a.mov_l_lit(0, c.init_a0);
        a.emit(0x407A); // lds r0, a0
        a.mov_l_lit(0, c.init_a0g as u32);
        a.mov_l_store(0, 2);
        a.emit(0xF6F6); // movs.l @r2, a0g (ds=0xF)
        a.mov_l_lit(0, c.init_a1);
        a.mov_l_store(0, 2);
        a.emit(0xF656); // movs.l @r2, a1 (ds=0x5)
        a.mov_l_lit(0, c.init_a1g as u32);
        a.mov_l_store(0, 2);
        a.emit(0xF6D6); // movs.l @r2, a1g (ds=0xD)
        a.mov_l_lit(0, c.init_x0);
        a.emit(0x408A); // x0
        a.mov_l_lit(0, c.init_x1);
        a.emit(0x409A); // x1
        a.mov_l_lit(0, c.init_y0);
        a.emit(0x40AA); // y0
        a.mov_l_lit(0, c.init_y1);
        a.emit(0x40BA); // y1
        a.mov_l_lit(0, c.init_m0);
        a.mov_l_store(0, 2);
        a.emit(0xF6C6); // movs.l @r2, m0 (ds=0xC)
        a.mov_l_lit(0, c.init_m1);
        a.mov_l_store(0, 2);
        a.emit(0xF6E6); // movs.l @r2, m1 (ds=0xE)
        a.mov_l_lit(0, c.init_dsr);
        a.emit(0x406A); // lds r0, dsr

        // Execute randomized DSP sequence!
        for &(op1, op2) in &c.ops {
            a.emit(op1);
            if let Some(o2) = op2 {
                a.emit(o2);
            }
        }

        // Dump 11 words: A0, A0G, A1, A1G, X0, X1, Y0, Y1, M0, M1, DSR
        a.emit(0x007A); // sts a0, r0
        a.mov_l_store_disp(0, 14, 0);
        a.emit(0xF6F7); // movs.l a0g, @r2 (ds=0xF)
        a.mov_l_load(2, 0);
        a.mov_l_store_disp(0, 14, 1);
        a.emit(0xF657); // movs.l a1, @r2 (ds=0x5)
        a.mov_l_load(2, 0);
        a.mov_l_store_disp(0, 14, 2);
        a.emit(0xF6D7); // movs.l a1g, @r2 (ds=0xD)
        a.mov_l_load(2, 0);
        a.mov_l_store_disp(0, 14, 3);
        a.emit(0x008A); // x0
        a.mov_l_store_disp(0, 14, 4);
        a.emit(0x009A); // x1
        a.mov_l_store_disp(0, 14, 5);
        a.emit(0x00AA); // y0
        a.mov_l_store_disp(0, 14, 6);
        a.emit(0x00BA); // y1
        a.mov_l_store_disp(0, 14, 7);
        a.emit(0xF6C7); // m0 (ds=0xC)
        a.mov_l_load(2, 0);
        a.mov_l_store_disp(0, 14, 8);
        a.emit(0xF6E7); // m1 (ds=0xE)
        a.mov_l_load(2, 0);
        a.mov_l_store_disp(0, 14, 9);
        a.emit(0x006A); // dsr
        a.mov_l_store_disp(0, 14, 10);
        a.add_imm(14, 44);
        a.maybe_flush_lits();
    }

    a.ldc_sr(8);
    a.mov_l_load_postinc(15, 14);
    a.mov_l_load_postinc(15, 10);
    a.mov_l_load_postinc(15, 9);
    a.mov_l_load_postinc(15, 8);
    a.lds_l_pr_pop(15);
    a.mov_imm(0, 0);
    a.rts();
    a.nop();
    a.finish(0)
}

fn run_fuzz_dsp(batches: usize, seed: u64, emu_only: bool) {
    const CASES_PER_BATCH: usize = 24;
    let mut rng = Rng::new(seed);
    let mut client = if emu_only {
        None
    } else {
        Some(UsbRpcClient::open().unwrap_or_else(|e| {
            eprintln!("USB Error: {e}");
            process::exit(1);
        }))
    };

    let mut total_cases = 0usize;
    let mut total_ops = 0usize;
    let mut total_diffs = 0usize;
    const WORD_NAMES: [&str; 11] = [
        "A0", "A0G", "A1", "A1G", "X0", "X1", "Y0", "Y1", "M0", "M1", "DSR",
    ];

    for b in 0..batches {
        let cases: Vec<DspFuzzCase> = (0..CASES_PER_BATCH)
            .map(|_| gen_dsp_fuzz_case(&mut rng))
            .collect();
        let code = build_dsp_fuzz_batch(&cases);
        assert!(
            code.len() as u32 <= MAX_PAYLOAD - 16,
            "DSP fuzz batch code {} exceeds MAX_PAYLOAD",
            code.len()
        );
        let out_len = (CASES_PER_BATCH * 11 * 4) as u32;
        let (emu_out, emu_fault) = exec_in_emu(EXEC_FLAG_CATCH_EXC, out_len, &code);
        assert!(
            emu_fault.is_none(),
            "DSP fuzz batch {b} faulted in emulator: {emu_fault:X?}"
        );

        total_cases += cases.len();
        total_ops += cases.len() * 6;

        if let Some(c) = &mut client {
            let resp = c
                .exec(EXEC_FLAG_CATCH_EXC, out_len, &code)
                .unwrap_or_else(|e| panic!("USB EXEC DSP batch {b} failed: {e}"));
            if resp.status == STATUS_EXEC_EXCEPTION {
                let expevt = u32::from_be_bytes(resp.payload[0..4].try_into().unwrap());
                let tea = u32::from_be_bytes(resp.payload[4..8].try_into().unwrap());
                let spc = u32::from_be_bytes(resp.payload[8..12].try_into().unwrap());
                panic!(
                    "DSP fuzz batch {b} caught SILICON EXCEPTION: EXPEVT=0x{expevt:X} TEA=0x{tea:08X} SPC=0x{spc:08X}"
                );
            }
            assert_eq!(resp.status, STATUS_OK);
            let real_out: Vec<u32> = resp
                .payload
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&ch| u32::from_be_bytes(ch))
                .collect();

            for (ci, case) in cases.iter().enumerate() {
                let base = ci * 11;
                let mut case_diff = false;
                for w in 0..11 {
                    if real_out[base + w] != emu_out[base + w] {
                        case_diff = true;
                        break;
                    }
                }
                if case_diff {
                    total_diffs += 1;
                    if total_diffs <= 12 {
                        println!(
                            "DIFF batch={b} case={ci} sat={} DSR={:02X} A0={:02X}:{:08X} A1={:02X}:{:08X} X=[{:08X},{:08X}] Y=[{:08X},{:08X}] M=[{:08X},{:08X}]",
                            case.sat as u8,
                            case.init_dsr,
                            case.init_a0g,
                            case.init_a0,
                            case.init_a1g,
                            case.init_a1,
                            case.init_x0,
                            case.init_x1,
                            case.init_y0,
                            case.init_y1,
                            case.init_m0,
                            case.init_m1
                        );
                        for (oi, &(op1, op2)) in case.ops.iter().enumerate() {
                            if let Some(o2) = op2 {
                                println!("    [{oi:02}] 0x{op1:04X}_{o2:04X}");
                            } else {
                                println!(
                                    "    [{oi:02}] 0x{op1:04X}  {}",
                                    sh7305::disasm::disassemble(op1, 0)
                                );
                            }
                        }
                        for w in 0..11 {
                            let r = real_out[base + w];
                            let e = emu_out[base + w];
                            if r != e {
                                println!("    {:<4} REAL=0x{r:08X}  EMU=0x{e:08X}", WORD_NAMES[w]);
                            }
                        }
                    }
                }
            }
        }
    }

    if emu_only {
        println!(
            "DSP fuzz (EMU ONLY): {total_cases} cases ({total_ops} ops) across {batches} batches OK (0 faults)"
        );
    } else {
        println!(
            "=== DSP Differential Fuzz: {total_cases} cases ({total_ops} ops, seed={seed}) -> {total_diffs} cases differed ==="
        );
    }
}

/// Targeted probe covering every SH4AL-DSP ALU/MAC/shift/MOVX/MOVY/MOD op against real silicon.
fn build_probe_dsp_ops() -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new();
    let mut names = Vec::new();

    a.sts_l_pr_push(15);
    a.mov_l_push(8, 15);
    a.mov_l_push(9, 15);
    a.mov_l_push(10, 15);
    a.mov_l_push(11, 15);
    a.mov_l_push(12, 15);
    a.mov_l_push(13, 15);
    a.mov_l_push(14, 15);

    // Save SR in r13, enable SR.DSP (bit 12), save out_buf in r14, scratch in r12
    a.stc_sr(13);
    a.mov_l_lit(0, 0x0000_1000);
    a.or_reg(13, 0);
    a.ldc_sr(0);
    a.mov_reg(4, 14); // r14 = out_buf
    a.mov_reg(6, 12); // r12 = scratch_buf

    // Helper: set X0=0x0F0F_1234, Y0=0x00FF_5678, A0=0x8000_1111, DSR=0x0001 (DC=1)
    let emit_setup_dsp = |a: &mut Asm| {
        a.mov_l_lit(0, 0x0F0F_1234);
        a.emit(0x408A); // lds r0, x0
        a.mov_l_lit(0, 0x00FF_5678);
        a.emit(0x40AA); // lds r0, y0
        a.mov_l_lit(0, 0x8000_1111);
        a.emit(0x407A); // lds r0, a0
        a.mov_imm(0, 1);
        a.emit(0x406A); // lds r0, dsr (DC=1, CS=0)
    };
    let emit_rec_r14 = |a: &mut Asm, names: &mut Vec<String>, name: &str, reg: u16| {
        let idx = names.len();
        names.push(name.to_string());
        if idx < 16 {
            a.mov_l_store_disp(reg, 14, idx as u16);
        } else {
            a.mov_l_lit(3, (idx * 4) as u32);
            a.add_reg(14, 3);
            a.mov_l_store(reg, 3);
        }
    };

    // Test key 32-bit DSP ALU op2 encodings on (X0=0x0F0F1234, Y0=0x00FF5678, A0=0x80001111, DC=1):
    for (label, op2) in [
        ("OP_B007_PADDC", 0xB007u16),
        ("OP_B107_PADD", 0xB107),
        ("OP_A007_PSUBC", 0xA007),
        ("OP_A107_PSUB", 0xA107),
        ("OP_9507_PAND", 0x9507),
        ("OP_A507_PXOR", 0xA507),
        ("OP_B507_POR", 0xB507),
        ("OP_8D07_PCLR", 0x8D07),
        ("OP_8507_PDEC", 0x8507),
        ("OP_8907_PABS", 0x8907),
        ("OP_9107_PSHR", 0x9107),
        ("OP_9907_PINC", 0x9907),
        ("OP_9D07_PDMSB", 0x9D07),
        ("OP_AD07_PCOPY", 0xAD07),
        ("OP_C907_PNEG", 0xC907),
        ("OP_0047_PSHL_P4", 0x0047),    // PSHL #4, A0
        ("OP_1047_PSHA_P4", 0x1047),    // PSHA #4, A0
        ("OP_07C7_PSHL_M4", 0x07C7),    // PSHL #-4, A0
        ("OP_17C7_PSHA_M4", 0x17C7),    // PSHA #-4, A0
        ("OP_7005_PADD_PMULS", 0x7005), // PADD X0,Y0,A1 + PMULS X0,Y0,M1
        ("OP_6001_PSUB_PMULS", 0x6001), // PSUB X0,Y0,A0 + PMULS X0,Y0,M0
    ] {
        emit_setup_dsp(&mut a);
        a.emit(0xF800);
        a.emit(op2);
        a.emit(0x007A); // sts a0, r0
        emit_rec_r14(&mut a, &mut names, label, 0);
        a.maybe_flush_lits();
    }

    // Also record DSR after PADD and after PDMSB(X0=0x0F0F1234) and after PSHL/PSHA
    emit_setup_dsp(&mut a);
    a.emit(0xF800);
    a.emit(0xB107); // PADD
    a.emit(0x006A); // sts dsr, r0
    emit_rec_r14(&mut a, &mut names, "DSR_AFTER_PADD", 0);

    // Test DCT (cond=2) & DCF (cond=3) with DC=1 (DCT executes, DCF skips)
    emit_setup_dsp(&mut a);
    a.emit(0xF800);
    a.emit(0xB207); // DCT PADD X0, Y0, A0 (DC=1 -> executes!)
    a.emit(0x007A);
    emit_rec_r14(&mut a, &mut names, "DCT_PADD_WHEN_DC1", 0);
    emit_setup_dsp(&mut a);
    a.emit(0xF800);
    a.emit(0xB307); // DCF PADD X0, Y0, A0 (DC=1 -> skipped, A0 stays 0x80001111!)
    a.emit(0x007A);
    emit_rec_r14(&mut a, &mut names, "DCF_PADD_WHEN_DC1", 0);

    // Test MOVX.W @r4+, X0 and MOVY.W @r6+, Y0 (0xF00A = ix=2, iy=2, Ax=r4, Ay=r6, da=0 -> X0/Y0 loads!)
    // Put known 16-bit values in scratch RAM: [0x1111, 0x2222, 0x3333, 0x4444] at r12, [0x5555, 0x6666] at r12+16
    a.mov_l_lit(0, 0x1111_2222);
    a.mov_l_store_disp(0, 12, 0);
    a.mov_l_lit(0, 0x3333_4444);
    a.mov_l_store_disp(0, 12, 1);
    a.mov_l_lit(0, 0x5555_6666);
    a.mov_l_store_disp(0, 12, 4);
    a.mov_reg(12, 4); // r4 = scratch_buf
    a.mov_reg(12, 6);
    a.add_imm(6, 16); // r6 = scratch_buf + 16
    a.emit(0xF00A); // movx.w @r4+, x0 ; movy.w @r6+, y0
    a.emit(0x008A); // sts x0, r0
    emit_rec_r14(&mut a, &mut names, "MOVXY_X0", 0);
    a.emit(0x00AA); // sts y0, r0
    emit_rec_r14(&mut a, &mut names, "MOVXY_Y0", 0);
    a.mov_reg(4, 0);
    a.sub_reg(12, 0);
    emit_rec_r14(&mut a, &mut names, "MOVXY_R4_DELTA", 0);

    // Test MOD modulo addressing (DMX=1, MS=r12&0xFFFF, ME=(r12+2)&0xFFFF): 2x movx.w @r4+, x0 wraps r4 back to r12!
    a.mov_reg(12, 4);
    a.mov_l_lit(1, 0x0000_FFFF);
    a.mov_reg(12, 0);
    a.and_reg(1, 0); // MS = r12 & 0xFFFF
    a.mov_reg(0, 2);
    a.add_imm(2, 2); // ME = MS + 2
    a.shll8(2);
    a.shll8(2);
    a.or_reg(2, 0);
    a.emit(0x405E); // ldc r0, mod
    a.mov_l_lit(0, 0x0000_1800); // DSP=1 | DMX=1 (bit 11)
    a.or_reg(13, 0);
    a.ldc_sr(0);
    a.emit(0xF008); // movx.w @r4+, x0 (r4 -> r12+2)
    a.emit(0xF008); // movx.w @r4+, x0 (r4 == ME -> wraps back to r12!)
    a.mov_reg(4, 0);
    a.sub_reg(12, 0);
    emit_rec_r14(&mut a, &mut names, "MOD_DMX_WRAP_DELTA", 0);

    // Restore SR and callee-saved regs
    // Restore XRAM/YRAM and SR
    a.ldc_sr(13);
    a.mov_l_load_postinc(15, 14);
    a.mov_l_load_postinc(15, 13);
    a.mov_l_load_postinc(15, 12);
    a.mov_l_load_postinc(15, 11);
    a.mov_l_load_postinc(15, 10);
    a.mov_l_load_postinc(15, 9);
    a.mov_l_load_postinc(15, 8);
    a.lds_l_pr_pop(15);
    a.mov_imm(0, 0);
    a.rts();
    a.nop();
    (a.finish(0), names)
}

/// Second targeted SH4AL-DSP probe: discovers exact encodings for remaining ALU ops,
/// PADD/PSUB+PMULS destination bits, XRAM/YRAM MOVX/MOVY, and MOD register layout.
fn build_probe_dsp_ops2() -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new();
    let mut names = Vec::new();

    a.sts_l_pr_push(15);
    a.mov_l_push(8, 15);
    a.mov_l_push(9, 15);
    a.mov_l_push(10, 15);
    a.mov_l_push(11, 15);
    a.mov_l_push(12, 15);
    a.mov_l_push(13, 15);
    a.mov_l_push(14, 15);

    a.stc_sr(13);
    a.mov_l_lit(0, 0x0000_1000);
    a.or_reg(13, 0);
    a.ldc_sr(0);
    a.mov_reg(4, 14); // out_buf
    a.mov_reg(6, 12); // scratch_buf

    let emit_rec_r14 = |a: &mut Asm, names: &mut Vec<String>, name: &str, reg: u16| {
        let idx = names.len();
        names.push(name.to_string());
        if idx < 16 {
            a.mov_l_store_disp(reg, 14, idx as u16);
        } else {
            a.mov_l_lit(3, (idx * 4) as u32);
            a.add_reg(14, 3);
            a.mov_l_store(reg, 3);
        }
    };

    // Helper: X0=0xFF00_1234 (negative!), Y0=0x0002_5678 (shift=+2), A0=0x1111_2222, A1=0x3333_4444
    let emit_setup2 = |a: &mut Asm| {
        a.mov_l_lit(0, 0xFF00_1234);
        a.emit(0x408A); // x0
        a.mov_l_lit(0, 0x0002_5678);
        a.emit(0x40AA); // y0
        a.mov_l_lit(0, 0x1111_2222);
        a.emit(0x407A); // a0
        a.mov_l_lit(0, 0x3333_4444);
        a.mov_l_store(0, 12);
        a.mov_reg(12, 2);
        a.emit(0xF656); // movs.l @r2, a1
        a.mov_imm(0, 0);
        a.emit(0x406A); // dsr = 0
    };

    // Probe top2=2/3 candidate ALU op2 values (read A0 after each):
    // 0x8107 (PSHL/PSHA?), 0x8807 (PABS?), 0xA907, 0xB907, 0xBD07, 0xC107, 0xC507, 0xCD07, 0xD107, 0xD507, 0xD907, 0xDD07
    for (label, op2) in [
        ("OP_8107", 0x8107u16),
        ("OP_8807", 0x8807),
        ("OP_A807", 0xA807),
        ("OP_A907", 0xA907),
        ("OP_B907", 0xB907),
        ("OP_BD07", 0xBD07),
        ("OP_C107", 0xC107),
        ("OP_C507", 0xC507),
        ("OP_CD07", 0xCD07),
        ("OP_D107", 0xD107),
        ("OP_D507", 0xD507),
        ("OP_D907", 0xD907),
        ("OP_DD07", 0xDD07),
    ] {
        emit_setup2(&mut a);
        a.emit(0xF800);
        a.emit(op2);
        a.emit(0x007A); // sts a0, r0
        emit_rec_r14(&mut a, &mut names, label, 0);
        a.maybe_flush_lits();
    }

    // Check dual PMULS + PADD/PSUB: 0x7005 (check A0, A1, M0, M1) & 0x7001 (check A0, A1, M0, M1)
    // Use X0=0x4000_0000, Y0=0x2000_0000, A0=0x1111_1111, A1=0x2222_2222
    a.mov_l_lit(0, 0x4000_0000);
    a.emit(0x408A); // x0
    a.mov_l_lit(0, 0x2000_0000);
    a.emit(0x40AA); // y0
    a.mov_l_lit(0, 0x1111_1111);
    a.emit(0x407A); // a0
    a.mov_l_lit(0, 0x2222_2222);
    a.mov_l_store(0, 12);
    a.mov_reg(12, 2);
    a.emit(0xF656); // a1 = 0x2222_2222
    a.emit(0xF800);
    a.emit(0x7000); // PADD+PMULS bits 3..0 = 0
    a.emit(0x007A);
    emit_rec_r14(&mut a, &mut names, "DUAL_7000_A0", 0);
    a.emit(0xF657); // movs.l a1, @r2
    a.mov_l_load(2, 0);
    emit_rec_r14(&mut a, &mut names, "DUAL_7000_A1", 0);
    a.emit(0xF6C7); // movs.l m0, @r2
    a.mov_l_load(2, 0);
    emit_rec_r14(&mut a, &mut names, "DUAL_7000_M0", 0);
    a.emit(0xF6D7); // movs.l m1, @r2
    a.mov_l_load(2, 0);
    emit_rec_r14(&mut a, &mut names, "DUAL_7000_M1", 0);

    // Also test 0x7001, 0x7002, 0x7003 -> check A0 and A1!
    for (label_a0, label_a1, op2) in [
        ("DUAL_7001_A0", "DUAL_7001_A1", 0x7001u16),
        ("DUAL_7002_A0", "DUAL_7002_A1", 0x7002),
        ("DUAL_7003_A0", "DUAL_7003_A1", 0x7003),
    ] {
        a.mov_l_lit(0, 0x1111_1111);
        a.emit(0x407A);
        a.mov_l_lit(0, 0x2222_2222);
        a.mov_l_store(0, 2);
        a.emit(0xF656);
        a.emit(0xF800);
        a.emit(op2);
        a.emit(0x007A);
        emit_rec_r14(&mut a, &mut names, label_a0, 0);
        a.emit(0xF657);
        a.mov_l_load(2, 0);
        emit_rec_r14(&mut a, &mut names, label_a1, 0);
    }
    a.maybe_flush_lits();

    // Test MOVX.W on XRAM (0xE500_7800) and MOVY.W on YRAM (0xE501_7800) (save/restore 8 bytes!)
    a.mov_l_lit(4, 0xE500_7800);
    a.mov_l_lit(6, 0xE501_7800);
    a.mov_l_load(4, 10); // save XRAM[0]
    a.mov_l_load(6, 11); // save YRAM[0]
    a.mov_l_lit(0, 0x1111_2222);
    a.mov_l_store(0, 4);
    a.mov_l_lit(0, 0x5555_6666);
    a.mov_l_store(0, 6);
    a.emit(0xF00A); // movx.w @r4+, x0 ; movy.w @r6+, y0
    a.emit(0x008A); // sts x0, r0
    emit_rec_r14(&mut a, &mut names, "XRAM_MOVX_X0", 0);
    a.emit(0x00AA); // sts y0, r0
    emit_rec_r14(&mut a, &mut names, "YRAM_MOVY_Y0", 0);

    // Test BOTH MOD layouts on XRAM (0xE500_7800 .. 0xE500_7802):
    // Layout A: MOD = (0x7802 << 16) | 0x7800  (ME in high 16, MS in low 16)
    a.mov_l_lit(4, 0xE500_7800);
    a.mov_l_lit(0, 0x7802_7800);
    a.emit(0x405E); // ldc r0, mod
    a.mov_l_lit(0, 0x0000_1800); // DSP | DMX
    a.or_reg(13, 0);
    a.ldc_sr(0);
    a.emit(0xF008);
    a.emit(0xF008);
    emit_rec_r14(&mut a, &mut names, "MOD_LAYOUT_A_R4", 4);

    // Layout B: MOD = (0x7800 << 16) | 0x7802  (MS in high 16, ME in low 16)
    a.mov_l_lit(4, 0xE500_7800);
    a.mov_l_lit(0, 0x7800_7802);
    a.emit(0x405E); // ldc r0, mod
    a.emit(0xF008);
    a.emit(0xF008);
    emit_rec_r14(&mut a, &mut names, "MOD_LAYOUT_B_R4", 4);

    // Restore XRAM/YRAM and SR
    a.mov_l_lit(4, 0xE500_7800);
    a.mov_l_lit(6, 0xE501_7800);
    a.mov_l_store(10, 4);
    a.mov_l_store(11, 6);
    a.ldc_sr(13);

    a.mov_l_load_postinc(15, 14);
    a.mov_l_load_postinc(15, 13);
    a.mov_l_load_postinc(15, 12);
    a.mov_l_load_postinc(15, 11);
    a.mov_l_load_postinc(15, 10);
    a.mov_l_load_postinc(15, 9);
    a.mov_l_load_postinc(15, 8);
    a.lds_l_pr_pop(15);
    a.mov_imm(0, 0);
    a.rts();
    a.nop();
    (a.finish(0), names)
}

/// Probes dual PMULS+PADD/PSUB (0x5xxx/0x6xxx/0x7xxx) destination bits and MOD modulo wrap trigger.
fn build_probe_dsp_dual_mod() -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new();
    let mut names = Vec::new();

    a.sts_l_pr_push(15);
    a.mov_l_push(8, 15);
    a.mov_l_push(9, 15);
    a.mov_l_push(10, 15);
    a.mov_l_push(11, 15);
    a.mov_l_push(12, 15);
    a.mov_l_push(13, 15);
    a.mov_l_push(14, 15);

    a.stc_sr(13);
    a.mov_l_lit(0, 0x0000_1000);
    a.or_reg(13, 0);
    a.ldc_sr(0);
    a.mov_reg(4, 14); // out_buf
    a.mov_reg(6, 12); // scratch_buf

    let emit_rec_r14 = |a: &mut Asm, names: &mut Vec<String>, name: &str, reg: u16| {
        let idx = names.len();
        names.push(name.to_string());
        if idx < 16 {
            a.mov_l_store_disp(reg, 14, idx as u16);
        } else {
            a.mov_l_lit(3, (idx * 4) as u32);
            a.add_reg(14, 3);
            a.mov_l_store(reg, 3);
        }
    };

    // Reset X0=0x4000_0000, Y0=0x2000_0000, A0=0x1111_1111, A1=0x2222_2222 before EACH dual op!
    for (lbl_a0, lbl_a1, op2) in [
        ("OP_6000_A0", "OP_6000_A1", 0x6000u16),
        ("OP_6002_A0", "OP_6002_A1", 0x6002),
        ("OP_6003_A0", "OP_6003_A1", 0x6003),
        ("OP_7000_A0", "OP_7000_A1", 0x7000),
        ("OP_7002_A0", "OP_7002_A1", 0x7002),
        ("OP_7003_A0", "OP_7003_A1", 0x7003),
    ] {
        a.mov_l_lit(0, 0x4000_0000);
        a.emit(0x408A); // x0
        a.mov_l_lit(0, 0x2000_0000);
        a.emit(0x40AA); // y0
        a.mov_l_lit(0, 0x1111_1111);
        a.emit(0x407A); // a0
        a.mov_l_lit(0, 0x2222_2222);
        a.mov_l_store(0, 12);
        a.mov_reg(12, 2);
        a.emit(0xF656); // a1
        a.emit(0xF800);
        a.emit(op2);
        a.emit(0x007A);
        emit_rec_r14(&mut a, &mut names, lbl_a0, 0);
        a.emit(0xF657);
        a.mov_l_load(2, 0);
        emit_rec_r14(&mut a, &mut names, lbl_a1, 0);
        a.maybe_flush_lits();
    }
    // Also check what 0x7000 wrote to X0 and Y0!
    a.mov_l_lit(0, 0x4000_0000);
    a.emit(0x408A);
    a.mov_l_lit(0, 0x2000_0000);
    a.emit(0x40AA);
    a.emit(0xF800);
    a.emit(0x7000);
    a.emit(0x008A); // sts x0, r0
    emit_rec_r14(&mut a, &mut names, "OP_7000_X0", 0);
    a.emit(0x00AA); // sts y0, r0
    emit_rec_r14(&mut a, &mut names, "OP_7000_Y0", 0);

    // Test MOD modulo addressing with ME=0x7802 vs ME=0x7803, SR.DMX=0x0800 vs 0x0400, MOVX @r4+ (0xF008) vs MOVX @r4+r8 (0xF00C)!
    for (label, sr_mod, mod_val, op_movx) in [
        ("MOD_DMX11_ME7802_INC", 0x1800u32, 0x7802_7800u32, 0xF008u16),
        ("MOD_DMX11_ME7803_INC", 0x1800, 0x7803_7800, 0xF008),
        ("MOD_DMX10_ME7802_INC", 0x1400, 0x7802_7800, 0xF008),
        ("MOD_DMX10_ME7803_INC", 0x1400, 0x7803_7800, 0xF008),
        ("MOD_DMX11_ME7802_R8", 0x1800, 0x7802_7800, 0xF00C),
        ("MOD_DMX11_ME7803_R8", 0x1800, 0x7803_7800, 0xF00C),
        ("MOD_DMX11_ME7804_INC", 0x1800, 0x7804_7800, 0xF008),
    ] {
        a.mov_l_lit(4, 0xE500_7800);
        a.mov_imm(8, 2);
        a.mov_l_lit(0, mod_val);
        a.emit(0x405E); // ldc r0, mod
        a.mov_l_lit(0, sr_mod);
        a.or_reg(13, 0);
        a.ldc_sr(0);
        a.emit(op_movx);
        a.emit(op_movx);
        emit_rec_r14(&mut a, &mut names, label, 4);
        a.maybe_flush_lits();
    }

    // Restore XRAM/YRAM and SR
    a.ldc_sr(13);
    a.mov_l_load_postinc(15, 14);
    a.mov_l_load_postinc(15, 13);
    a.mov_l_load_postinc(15, 12);
    a.mov_l_load_postinc(15, 11);
    a.mov_l_load_postinc(15, 10);
    a.mov_l_load_postinc(15, 9);
    a.mov_l_load_postinc(15, 8);
    a.lds_l_pr_pop(15);
    a.mov_imm(0, 0);
    a.rts();
    a.nop();
    (a.finish(0), names)
}

/// Discovers exact SH4AL-DSP register codes (0x0..0xF) for MOVS.L and ALU Dz,
/// plus exact PSHA/PSHL shift-count bit width (6-bit vs 7-bit) on physical silicon.
fn build_probe_dsp_regs() -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new();
    let mut names = Vec::new();

    a.sts_l_pr_push(15);
    a.mov_l_push(8, 15);
    a.mov_l_push(9, 15);
    a.mov_l_push(13, 15);
    a.mov_l_push(14, 15);

    a.stc_sr(13);
    a.mov_l_lit(0, 0x0000_1000);
    a.or_reg(13, 0);
    a.ldc_sr(0);
    a.mov_reg(4, 14); // out_buf
    a.mov_reg(6, 2); // scratch_buf

    let emit_rec_r14 = |a: &mut Asm, names: &mut Vec<String>, name: &str, reg: u16| {
        let idx = names.len();
        names.push(name.to_string());
        if idx < 16 {
            a.mov_l_store_disp(reg, 14, idx as u16);
        } else {
            a.mov_l_lit(3, (idx * 4) as u32);
            a.add_reg(14, 3);
            a.mov_l_store(reg, 3);
        }
    };

    // 1. Test MOVS.L load+store for every ds code 0x0..0xF with distinct sentinel 0x1234_56A0 + ds!
    // Put 0xDEAD_BEEF in @r2 before store so NOP ds codes read back 0xDEAD_BEEF!
    for ds in 0x0u16..=0xF {
        a.mov_l_lit(0, 0x1234_56A0 | (ds as u32));
        a.mov_l_store(0, 2);
        a.emit(0xF606 | (ds << 4)); // movs.l @r2, ds
        a.mov_l_lit(0, 0xDEAD_BEEF);
        a.mov_l_store(0, 2);
        a.emit(0xF607 | (ds << 4)); // movs.l ds, @r2
        a.mov_l_load(2, 0);
        emit_rec_r14(&mut a, &mut names, &format!("MOVS_L_DS_{ds:X}"), 0);
        a.maybe_flush_lits();
    }

    // Check which ds code updated A0 (via sts a0, r0) and which updated A0G (by doing PSHA #8, A0)!
    a.emit(0x007A); // sts a0, r0
    emit_rec_r14(&mut a, &mut names, "AFTER_ALL_A0", 0);
    // Load A0=0x0000_0001, then write 0x55 via MOVS.L to ds=0xF, then PSHA #-8, A0 -> upper byte shows if 0xF is A0G!
    a.mov_imm(0, 1);
    a.emit(0x407A); // a0 = 0x00:0000_0001
    a.mov_imm(0, 0x55);
    a.mov_l_store(0, 2);
    a.emit(0xF6F6); // movs.l @r2, ds=0xF
    a.emit(0xF800);
    a.emit(0x1787); // PSHA #-8, A0 -> shifts A0G(0x55) down into bits 31..24!
    a.emit(0x007A);
    emit_rec_r14(&mut a, &mut names, "CHECK_DS_F_IS_A0G", 0);

    // Same for ds=0xD into A1 (0x5) -> PSHA #-8, A1 (0x1785) -> store A1 via MOVS.L ds=5
    a.mov_imm(0, 1);
    a.mov_l_store(0, 2);
    a.emit(0xF656); // a1 = 1
    a.mov_imm(0, 0x66);
    a.mov_l_store(0, 2);
    a.emit(0xF6D6); // movs.l @r2, ds=0xD
    a.emit(0xF800);
    a.emit(0x1785); // PSHA #-8, A1
    a.emit(0xF657); // movs.l a1, @r2
    a.mov_l_load(2, 0);
    emit_rec_r14(&mut a, &mut names, "CHECK_DS_D_IS_A1G", 0);

    // Check PSHA (0x9107) and PSHL (0x8107) shift-count bit width:
    // X0 = 0x0001_0000, Y0 = 0x0041_0000 (bit 6 = 1, bit 0 = 1 -> 6-bit=+1, 7-bit=-63!)
    a.mov_l_lit(0, 0x0001_0000);
    a.emit(0x408A); // x0
    a.mov_l_lit(0, 0x0041_0000);
    a.emit(0x40AA); // y0
    a.emit(0xF800);
    a.emit(0x9107); // PSHA X0, Y0, A0
    a.emit(0x007A);
    emit_rec_r14(&mut a, &mut names, "PSHA_Y0_0041", 0);
    a.emit(0xF800);
    a.emit(0x8107); // PSHL X0, Y0, A0
    a.emit(0x007A);
    emit_rec_r14(&mut a, &mut names, "PSHL_Y0_0041", 0);
    // Also Y0 = 0x0021_0000 (bit 5 = 1, bit 0 = 1 -> 6-bit=-31, 7-bit=+33!)
    a.mov_l_lit(0, 0x0021_0000);
    a.emit(0x40AA);
    a.emit(0xF800);
    a.emit(0x9107);
    a.emit(0x007A);
    emit_rec_r14(&mut a, &mut names, "PSHA_Y0_0021", 0);
    a.emit(0xF800);
    a.emit(0x8107);
    a.emit(0x007A);
    emit_rec_r14(&mut a, &mut names, "PSHL_Y0_0021", 0);
    // Also check ALU Dz = 0xE (M1!) via PADD X0, Y0, 0xE -> read ds=0xE via MOVS.L!
    a.mov_l_lit(0, 0x1111_0000);
    a.emit(0x408A);
    a.mov_l_lit(0, 0x2222_0000);
    a.emit(0x40AA);
    a.emit(0xF800);
    a.emit(0xB10E); // PADD X0, Y0, dz=0xE
    a.emit(0xF6E7); // movs.l ds=0xE, @r2
    a.mov_l_load(2, 0);
    emit_rec_r14(&mut a, &mut names, "ALU_PADD_DZ_E", 0);

    a.ldc_sr(13);
    a.mov_l_load_postinc(15, 14);
    a.mov_l_load_postinc(15, 13);
    a.mov_l_load_postinc(15, 9);
    a.mov_l_load_postinc(15, 8);
    a.lds_l_pr_pop(15);
    a.mov_imm(0, 0);
    a.rts();
    a.nop();
    (a.finish(0), names)
}

/// Measures exact SH4AL-DSP `DSR` flags (`GT/Z/N/V/DC`) per instruction group and `CS=0..7`.
fn build_probe_dsp_dsr() -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new();
    let mut names = Vec::new();

    a.sts_l_pr_push(15);
    a.mov_l_push(8, 15);
    a.mov_l_push(13, 15);
    a.mov_l_push(14, 15);

    a.stc_sr(13);
    a.mov_l_lit(0, 0x0000_1000);
    a.or_reg(13, 0);
    a.ldc_sr(0);
    a.mov_reg(4, 14); // out_buf

    let emit_rec_r14 = |a: &mut Asm, names: &mut Vec<String>, name: &str, reg: u16| {
        let idx = names.len();
        names.push(name.to_string());
        if idx < 16 {
            a.mov_l_store_disp(reg, 14, idx as u16);
        } else {
            a.mov_l_lit(3, (idx * 4) as u32);
            a.add_reg(14, 3);
            a.mov_l_store(reg, 3);
        }
    };

    // 1. Measure DSR after each op on positive result (X0=0x0010_0000, Y0=0x0001_0000, A0=0x0010_0000, DSR=0):
    for (label, op2) in [
        ("DSR_POS_PADD", 0xB107u16),
        ("DSR_POS_PSUB", 0xA107),
        ("DSR_POS_PAND", 0x9507),
        ("DSR_POS_POR", 0xB507),
        ("DSR_POS_PXOR", 0xA507),
        ("DSR_POS_PSHL_IMM", 0x0017),
        ("DSR_POS_PSHA_IMM", 0x1017),
        ("DSR_POS_PSHL_REG", 0x8107),
        ("DSR_POS_PSHA_REG", 0x9107),
        ("DSR_POS_PABS", 0x8807),
        ("DSR_POS_PINC", 0x9907),
        ("DSR_POS_PDEC", 0x8907),
        ("DSR_POS_PDMSB", 0x9D07),
        ("DSR_POS_PCOPY", 0xD907),
        ("DSR_ZERO_PCLR", 0x8D07),
    ] {
        a.mov_l_lit(0, 0x0010_0000);
        a.emit(0x408A); // x0
        a.emit(0x407A); // a0
        a.mov_l_lit(0, 0x0001_0000);
        a.emit(0x40AA); // y0
        a.mov_imm(0, 0);
        a.emit(0x406A); // dsr = 0
        a.emit(0xF800);
        a.emit(op2);
        a.emit(0x006A); // sts dsr, r0
        emit_rec_r14(&mut a, &mut names, label, 0);
        a.maybe_flush_lits();
    }

    // 2. Measure DSR on NEGATIVE result for PAND/PSHL_IMM/PSHA_IMM/PNEG/PABS(neg):
    // X0=0x8000_0000, Y0=0x8000_0000, A0=0x8000_0000
    for (label, op2) in [
        ("DSR_NEG_PAND", 0x9507u16),
        ("DSR_NEG_PSHL_IMM_0", 0x0007),
        ("DSR_NEG_PSHA_IMM_0", 0x1007),
        ("DSR_NEG_PNEG_POS", 0xC907), // PNEG(0x0010_0000) -> neg
        ("DSR_PABS_NEG", 0x8807),     // PABS(0xFFFF_0000) -> pos
    ] {
        if label == "DSR_NEG_PNEG_POS" {
            a.mov_l_lit(0, 0x0010_0000);
        } else if label == "DSR_PABS_NEG" {
            a.mov_l_lit(0, 0xFFFF_0000);
        } else {
            a.mov_l_lit(0, 0x8000_0000);
        }
        a.emit(0x408A);
        a.emit(0x40AA);
        a.emit(0x407A);
        a.mov_imm(0, 0);
        a.emit(0x406A);
        a.emit(0xF800);
        a.emit(op2);
        a.emit(0x006A);
        emit_rec_r14(&mut a, &mut names, label, 0);
        a.maybe_flush_lits();
    }

    // 3. Measure DSR.CS (0..=7) on PADD positive (0x10000 + 0x10000), zero (0 + 0), negative (-0x10000 + 0):
    // Pack 3 DC bits into r8: bit0=pos_dc, bit1=zero_dc, bit2=neg_dc!
    for cs in 0u32..8 {
        a.mov_imm(8, 0);
        for (bit_i, xval, yval) in [
            (0u32, 0x0001_0000u32, 0x0001_0000u32), // pos
            (1, 0x0000_0000, 0x0000_0000),          // zero
            (2, 0xFFFF_0000, 0x0000_0000),          // neg
        ] {
            a.mov_l_lit(0, xval);
            a.emit(0x408A);
            a.mov_l_lit(0, yval);
            a.emit(0x40AA);
            a.mov_l_lit(0, cs << 1);
            a.emit(0x406A);
            a.emit(0xF800);
            a.emit(0xB107); // PADD X0, Y0, A0
            a.emit(0x006A); // sts dsr, r0
            a.and_imm(1);
            for _ in 0..bit_i {
                a.shll(0);
            }
            a.or_reg(0, 8);
        }
        emit_rec_r14(&mut a, &mut names, &format!("DSR_CS{cs}_PZN_DC"), 8);
        a.maybe_flush_lits();
    }

    a.ldc_sr(13);
    a.mov_l_load_postinc(15, 14);
    a.mov_l_load_postinc(15, 13);
    a.mov_l_load_postinc(15, 8);
    a.lds_l_pr_pop(15);
    a.mov_imm(0, 0);
    a.rts();
    a.nop();
    (a.finish(0), names)
}

/// Probes remaining DSP edge cases: PSHL/PSHA register shift-count decoding, PSHA saturation, and DSR.V under SR.S=1.
fn build_probe_dsp_edge() -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new();
    let mut names = Vec::new();
    a.sts_l_pr_push(15);
    a.mov_l_push(8, 15);
    a.mov_l_push(13, 15);
    a.mov_l_push(14, 15);
    a.mov_reg(4, 14);
    a.stc_sr(13);
    a.mov_l_lit(0, 0x0000_1000);
    a.or_reg(13, 0);
    a.ldc_sr(0);

    // 1. PSHL X0, Y0, A0 with positive X0=0x1234_5678 and A0=0x5A:1234_5678 for Y0 in 0x20..0x2F / 0x0044 / 0x8003
    let pshl_cases: &[(&str, u32, u32)] = &[
        ("PSHL_POS_0023", 0x1234_5678, 0x0023_0000),
        ("PSHL_POS_FFE8", 0x1234_5678, 0xFFE8_0000),
        ("PSHL_POS_FFE0", 0x1234_5678, 0xFFE0_0000),
        ("PSHL_NEG_0023", 0x8234_5678, 0x0023_0000),
        ("PSHL_NEG_FFE8", 0x8234_5678, 0xFFE8_0000),
        ("PSHL_NEG_FFE0", 0x8234_5678, 0xFFE0_0000),
        ("PSHL_POS_8003", 0x1234_5678, 0x8003_0000),
        ("PSHL_POS_0043", 0x1234_5678, 0x0043_0000),
    ];
    for &(label, x0, y0) in pshl_cases {
        a.mov_l_lit(0, x0);
        a.emit(0x408A); // x0
        a.mov_l_lit(0, y0);
        a.emit(0x40AA); // y0
        a.emit(0xF800);
        a.emit(0x8107); // PSHL X0, Y0, A0
        a.emit(0x007A);
        a.mov_l_store(0, 14);
        a.add_imm(14, 4);
        names.push(label.to_string());
        a.maybe_flush_lits();
    }

    // 2. PSHA X0(0x8001_0000), Y0, A0 for Y0 = 0x0043, 0x31C4, 0x8003, 0xFFC0, 0x0040, 0xFFDF, 0x001F, 0x0020
    let psha_cases: &[(&str, u32)] = &[
        ("PSHA_Y0_0043", 0x0043_0000),
        ("PSHA_Y0_31C4", 0x31C4_0000),
        ("PSHA_Y0_8003", 0x8003_0000),
        ("PSHA_Y0_FFC0", 0xFFC0_0000),
        ("PSHA_Y0_0040", 0x0040_0000),
        ("PSHA_Y0_FFDF", 0xFFDF_0000),
        ("PSHA_Y0_001F", 0x001F_0000),
        ("PSHA_Y0_0020", 0x0020_0000),
    ];
    for &(label, y0) in psha_cases {
        a.mov_l_lit(0, 0x8001_0000);
        a.emit(0x408A);
        a.mov_l_lit(0, y0);
        a.emit(0x40AA);
        a.emit(0xF800);
        a.emit(0x9107); // PSHA X0, Y0, A0
        a.emit(0x007A);
        a.mov_l_store(0, 14);
        a.add_imm(14, 4);
        names.push(label.to_string());
        a.maybe_flush_lits();
    }

    // 3. Saturation tests with SR.S = 1 (0x1002):
    //    PSHA #12 on A0 vs X1, PSHA reg (+4) on A0 vs M0, PADD on A0 vs X0 (check result AND DSR.V!)
    a.mov_l_lit(0, 0x0000_1002); // DSP | S
    a.or_reg(13, 0);
    a.ldc_sr(0);

    // 3a. PSHA #12, X1 (0x10C9) with X1 = 0xBD00F09F
    a.mov_l_lit(0, 0xBD00_F09F);
    a.emit(0x409A); // x1
    a.mov_imm(0, 0);
    a.emit(0x406A); // dsr=0
    a.emit(0xF800);
    a.emit(0x10C9); // PSHA #12, X1
    a.emit(0x009A);
    a.mov_l_store(0, 14);
    a.add_imm(14, 4);
    names.push("SAT_PSHA_IMM_X1".to_string());
    a.emit(0x006A);
    a.mov_l_store(0, 14);
    a.add_imm(14, 4);
    names.push("SAT_PSHA_IMM_X1_DSR".to_string());

    // 3b. PSHA #12, A0 (0x10C7) with A0 = 0xBD00F09F
    a.mov_l_lit(0, 0xBD00_F09F);
    a.emit(0x407A); // a0
    a.mov_imm(0, 0);
    a.emit(0x406A);
    a.emit(0xF800);
    a.emit(0x10C7); // PSHA #12, A0
    a.emit(0x007A);
    a.mov_l_store(0, 14);
    a.add_imm(14, 4);
    names.push("SAT_PSHA_IMM_A0".to_string());
    a.emit(0x006A);
    a.mov_l_store(0, 14);
    a.add_imm(14, 4);
    names.push("SAT_PSHA_IMM_A0_DSR".to_string());

    // 3c. PSHA X1, Y0(+4), X0 (0x9148) with X1 = 0x9E8D_2384
    a.mov_l_lit(0, 0x9E8D_2384);
    a.emit(0x409A);
    a.mov_l_lit(0, 0x0004_0000);
    a.emit(0x40AA);
    a.mov_imm(0, 0);
    a.emit(0x406A);
    a.emit(0xF800);
    a.emit(0x9148); // PSHA X1, Y0, X0
    a.emit(0x008A); // x0
    a.mov_l_store(0, 14);
    a.add_imm(14, 4);
    names.push("SAT_PSHA_REG_X0".to_string());
    a.emit(0x006A);
    a.mov_l_store(0, 14);
    a.add_imm(14, 4);
    names.push("SAT_PSHA_REG_X0_DSR".to_string());

    // 3d. PSHA X1, Y0(+4), A0 (0x9147) with X1 = 0x9E8D_2384
    a.mov_l_lit(0, 0x9E8D_2384);
    a.emit(0x409A);
    a.mov_l_lit(0, 0x0004_0000);
    a.emit(0x40AA);
    a.mov_imm(0, 0);
    a.emit(0x406A);
    a.emit(0xF800);
    a.emit(0x9147); // PSHA X1, Y0, A0
    a.emit(0x007A);
    a.mov_l_store(0, 14);
    a.add_imm(14, 4);
    names.push("SAT_PSHA_REG_A0".to_string());
    a.emit(0x006A);
    a.mov_l_store(0, 14);
    a.add_imm(14, 4);
    names.push("SAT_PSHA_REG_A0_DSR".to_string());
    a.maybe_flush_lits();

    // 3e. PADD X0(0x7000_0000), Y0(0x7000_0000) -> A0 vs X0 with SR.S=1 (check DSR.V!)
    a.mov_l_lit(0, 0x7000_0000);
    a.emit(0x408A);
    a.emit(0x40AA);
    a.mov_imm(0, 0);
    a.emit(0x406A);
    a.emit(0xF800);
    a.emit(0xB107); // PADD X0, Y0, A0
    a.emit(0x007A);
    a.mov_l_store(0, 14);
    a.add_imm(14, 4);
    names.push("SAT_PADD_A0".to_string());
    a.emit(0x006A);
    a.mov_l_store(0, 14);
    a.add_imm(14, 4);
    names.push("SAT_PADD_A0_DSR".to_string());

    a.mov_l_lit(0, 0x7000_0000);
    a.emit(0x408A);
    a.emit(0x40AA);
    a.mov_imm(0, 0);
    a.emit(0x406A);
    a.emit(0xF800);
    a.emit(0xB108); // PADD X0, Y0, X0
    a.emit(0x008A);
    a.mov_l_store(0, 14);
    a.add_imm(14, 4);
    names.push("SAT_PADD_X0".to_string());
    a.emit(0x006A);
    a.mov_l_store(0, 14);
    a.add_imm(14, 4);
    names.push("SAT_PADD_X0_DSR".to_string());
    a.maybe_flush_lits();

    // 4. Undocumented PSHA Sy[22:21]==0b10 (0x40..0x5F) DSR flag semantics (N/Z/V/C/DC across bit39 vs bit31 vs sign(sx))
    a.mov_l_lit(0, 0x0000_1000); // DSP=1, S=0
    a.or_reg(13, 0);
    a.ldc_sr(0);
    let psha_undoc: &[(&str, u32, u32, u32, u16)] = &[
        // (label, x0, y0, init_dsr, alu_op2: 0x9107=A0, 0x910B=Y1)
        // res40 = 0xFF_FFFF_8000 (sx>0, bit39=1, bit31=1) -> batch=39 case=0
        ("PSHA4F_7FFF_Y1_CS5", 0x7FFF_FFFF, 0xF6CF_DA69, 0x0A, 0x910B),
        // res40 = 0x00_8000_0000 (sx>0, bit39=0, bit31=1) -> bit39 vs bit31
        ("PSHA41_4000_A0_CS0", 0x4000_0000, 0x0041_0000, 0x00, 0x9107),
        ("PSHA41_4000_Y1_CS0", 0x4000_0000, 0x0041_0000, 0x00, 0x910B),
        // res40 = 0x80_0000_0000 (sx>0, bit39=1, lo32=0) -> 40-bit vs 32-bit N & Z
        ("PSHA50_0080_A0_CS1", 0x0080_0000, 0x0050_0000, 0x02, 0x9107),
        ("PSHA50_0080_Y1_CS2", 0x0080_0000, 0x0050_0000, 0x04, 0x910B),
        // res40 = 0x00_8000_0000 (sx<0, bit39=0, bit31=1) -> sx<0 vs bit39 vs bit31
        ("PSHA48_8080_A0_CS0", 0x8080_0000, 0x0048_0000, 0x00, 0x9107),
        // res40 = 0x00_0000_0000 (sx<0, shifted out completely) -> Z=1, N=?
        ("PSHA49_8000_A0_CS0", 0x8000_0000, 0x0049_0000, 0x00, 0x9107),
        // res40 = 0x01_0000_0000 (sx>0, bit39=0, bit31=0, lo32=0, carry out of bit31=1)
        ("PSHA42_4000_A0_CS0", 0x4000_0000, 0x0042_0000, 0x00, 0x9107),
        // sx<0, res40 = 0x80_0000_0000 (s=8 on 0x8000_0000) -> carry out of bit31=1, bit39=1
        ("PSHA48_8000_A0_CS0", 0x8000_0000, 0x0048_0000, 0x00, 0x9107),
        // sx<0, res40 = 0x00_8000_0000 > 0 (s=9 on 0x8040_0000) -> bit39=0, bit31=1, sx<0
        ("PSHA49_8040_A0_CS0", 0x8040_0000, 0x0049_0000, 0x00, 0x9107),
        // sx<0, sy7=0x5F (s=31), CS=0 -> verify carry=0 even at top of 0x40..0x5F
        ("PSHA5F_8000_A0_CS0", 0x8000_0001, 0x005F_0000, 0x00, 0x9107),
        // sx=1, sy7=0x41 (s=1), CS=0 -> verify carry=0
        ("PSHA41_0001_A0_CS0", 0x0000_0001, 0x0041_0000, 0x00, 0x9107),
    ];
    for &(label, x0, y0, init_dsr, op2) in psha_undoc {
        a.mov_l_lit(0, x0);
        a.emit(0x408A);
        a.mov_l_lit(0, y0);
        a.emit(0x40AA);
        a.mov_l_lit(0, init_dsr);
        a.emit(0x406A);
        a.emit(0xF800);
        a.emit(op2);
        a.emit(0x006A); // sts dsr, r0
        a.mov_l_store(0, 14);
        a.add_imm(14, 4);
        names.push(label.to_string());
        a.maybe_flush_lits();
    }

    // 4b. Isolate SR.S=1 vs SR.S=0 and A1 guard bits for undocumented PSHA (0x40..0x5F)
    a.mov_reg(6, 2); // r2 = scratch_buf for movs.l @r2, a1/a1g
    let psha_undoc_sat: &[(&str, bool, u32, u8, u32)] = &[
        // (label, sat, a1_lo, a1g, y0)
        ("PSHA55_A1_SAT1", true, 0xBA3B_AF39, 0x8B, 0x5555_5555),
        ("PSHA55_A1_SAT0", false, 0xBA3B_AF39, 0x8B, 0x5555_5555),
        ("PSHA49_8040_SAT1", true, 0x8040_0000, 0xFF, 0x0049_0000),
        ("PSHA49_8040_SAT0", false, 0x8040_0000, 0xFF, 0x0049_0000),
        ("PSHA4F_7FFF_SAT1", true, 0x7FFF_FFFF, 0x00, 0xF6CF_DA69),
        ("PSHA49_8000_SAT1", true, 0x8000_0000, 0xFF, 0x0049_0000),
        ("PSHA41_4000_SAT1", true, 0x4000_0000, 0x00, 0x0041_0000),
        ("PSHA49_008040_SAT0", false, 0x8040_0000, 0x00, 0x0049_0000),
        ("PSHA49_008040_SAT1", true, 0x8040_0000, 0x00, 0x0049_0000),
        // Sweep sy8 bit 7 (0x5B vs 0xDB, 0x4F vs 0xCF, 0x55 vs 0xD5) + A0=5A:12F5B577 (seed=1337 batch=7 case=1)
        ("PSHA_10DB_SAT1", true, 0x12F5_B577, 0x5A, 0x10DB_EDEE),
        ("PSHA_005B_SAT1", true, 0x12F5_B577, 0x5A, 0x005B_0000),
        ("PSHA_00DB_SAT1", true, 0x12F5_B577, 0x5A, 0x00DB_0000),
        ("PSHA_0055_SAT1", true, 0x12F5_B577, 0x5A, 0x0055_0000),
        ("PSHA_00D5_SAT1", true, 0x12F5_B577, 0x5A, 0x00D5_0000),
        ("PSHA_004F_SAT1", true, 0x7FFF_FFFF, 0x00, 0x004F_0000),
        ("PSHA_00CF_SAT1", true, 0x7FFF_FFFF, 0x00, 0x00CF_0000),
        ("PSHA_005F_SAT1", true, 0x12F5_B577, 0x5A, 0x005F_0000),
        ("PSHA_00DF_SAT1", true, 0x12F5_B577, 0x5A, 0x00DF_0000),
        ("PSHA_10DB_SAT0", false, 0x12F5_B577, 0x5A, 0x10DB_EDEE),
        // Sweep sy7 = 0x56..=0x5B with sat=1 and sat=0 to find exact hardware boundary!
        ("PSHA_56_S1", true, 0x12F5_B577, 0x5A, 0x0056_0000),
        ("PSHA_57_S1", true, 0x12F5_B577, 0x5A, 0x0057_0000),
        ("PSHA_58_S1", true, 0x12F5_B577, 0x5A, 0x0058_0000),
        ("PSHA_59_S1", true, 0x12F5_B577, 0x5A, 0x0059_0000),
        ("PSHA_5A_S1", true, 0x12F5_B577, 0x5A, 0x005A_0000),
        ("PSHA_56_S0", false, 0x12F5_B577, 0x5A, 0x0056_0000),
        ("PSHA_57_S0", false, 0x12F5_B577, 0x5A, 0x0057_0000),
        ("PSHA_58_S0", false, 0x12F5_B577, 0x5A, 0x0058_0000),
        ("PSHA_59_S0", false, 0x12F5_B577, 0x5A, 0x0059_0000),
        ("PSHA_5A_S0", false, 0x12F5_B577, 0x5A, 0x005A_0000),
        // Also check negative sx with sy7 = 0x58, 0x5B, 0x5F and sat=0/1, and CS=0 carry!
        ("PSHA_58_NEG_S1", true, 0xBA3B_AF39, 0x8B, 0x0058_0000),
        ("PSHA_5B_NEG_S1", true, 0xBA3B_AF39, 0x8B, 0x005B_0000),
        ("PSHA_5B_POS1_S1", true, 0x0000_0001, 0x00, 0x005B_0000),
        ("PSHA_5B_POS1_S0", false, 0x0000_0001, 0x00, 0x005B_0000),
        // Why did PSHA5F_8000_A0_CS0 (X0=0x8000_0001, sy7=0x5F, dz=A0) have DSR_V=0?
        // Test A1=FF:8000_0001, A1=00:0000_0010, A1=00:0000_0020, A1=00:4000_0000 with sy7=0x59 and 0x5F!
        ("PSHA_5F_8001_S0", false, 0x8000_0001, 0xFF, 0x005F_0000),
        ("PSHA_5F_8001_S1", true, 0x8000_0001, 0xFF, 0x005F_0000),
        ("PSHA_5F_0010_S0", false, 0x0000_0010, 0x00, 0x005F_0000),
        ("PSHA_5F_0010_S1", true, 0x0000_0010, 0x00, 0x005F_0000),
        ("PSHA_59_0040_S0", false, 0x0000_0040, 0x00, 0x0059_0000),
        ("PSHA_59_0040_S1", true, 0x0000_0040, 0x00, 0x0059_0000),
        ("PSHA_59_0080_S0", false, 0x0000_0080, 0x00, 0x0059_0000),
        ("PSHA_59_0080_S1", true, 0x0000_0080, 0x00, 0x0059_0000),
        ("PSHA_59_4000_S0", false, 0x4000_0000, 0x00, 0x0059_0000),
        ("PSHA_59_4000_S1", true, 0x4000_0000, 0x00, 0x0059_0000),
        ("PSHA_58_4000_S0", false, 0x4000_0000, 0x00, 0x0058_0000),
        ("PSHA_58_4000_S1", true, 0x4000_0000, 0x00, 0x0058_0000),
        // Falsifiable prediction test: A1 = 0x02_0000_0000 -> r = 32 - (sy7 & 0x1F)
        // 0x5F (r=1 -> 0x01_0000_0000 > i32::MAX): SAT & V=1
        // 0x5E (r=2 -> 0x00_8000_0000 > i32::MAX): SAT & V=1
        // 0x5D (r=3 -> 0x00_4000_0000 <= i32::MAX): NO SAT & V=0
        ("PSHA_5F_G02_S1", true, 0x0000_0001, 0x02, 0x005F_0000),
        ("PSHA_5F_G02_S0", false, 0x0000_0001, 0x02, 0x005F_0000),
        ("PSHA_5E_G02_S1", true, 0x0000_0001, 0x02, 0x005E_0000),
        ("PSHA_5E_G02_S0", false, 0x0000_0001, 0x02, 0x005E_0000),
        ("PSHA_5D_G02_S1", true, 0x0000_0001, 0x02, 0x005D_0000),
        ("PSHA_5D_G02_S0", false, 0x0000_0001, 0x02, 0x005D_0000),
        // Boundary s=0 (sy7=0x40) with A1=0x5A_12F5_B577: r=32 (NO SAT/V) vs r=0 (SAT/V)?
        ("PSHA_40_G5A_S1", true, 0x12F5_B577, 0x5A, 0x0040_0000),
        ("PSHA_40_G5A_S0", false, 0x12F5_B577, 0x5A, 0x0040_0000),
    ];
    for &(label, sat_flag, a1_lo, a1g, y0) in psha_undoc_sat {
        a.mov_l_lit(0, !0x0000_0002u32);
        a.mov_reg(13, 1);
        a.and_reg(0, 1);
        a.mov_l_lit(0, if sat_flag { 0x0000_1002 } else { 0x0000_1000 });
        a.or_reg(1, 0);
        a.ldc_sr(0);
        a.mov_l_lit(0, a1_lo);
        a.mov_l_store(0, 2);
        a.emit(0xF656); // movs.l @r2, a1
        a.mov_l_lit(0, a1g as u32);
        a.mov_l_store(0, 2);
        a.emit(0xF6D6); // movs.l @r2, a1g
        a.mov_l_lit(0, y0);
        a.emit(0x40AA); // y0
        a.mov_l_lit(0, 0x0A); // CS=5
        a.emit(0x406A);
        a.emit(0xF800);
        a.emit(0x91CB); // PSHA A1, Y0, Y1 (xx=3, yy=0, dz=B)
        a.emit(0x00BA); // sts y1, r0
        a.mov_l_store(0, 14);
        a.add_imm(14, 4);
        names.push(format!("{label}_RES"));
        a.emit(0x006A); // sts dsr, r0
        a.mov_l_store(0, 14);
        a.add_imm(14, 4);
        names.push(label.to_string());
        a.maybe_flush_lits();
    }

    a.ldc_sr(13);
    a.mov_l_load_postinc(15, 14);
    a.mov_l_load_postinc(15, 13);
    a.mov_l_load_postinc(15, 8);
    a.lds_l_pr_pop(15);
    a.mov_imm(0, 0);
    a.rts();
    a.nop();
    (a.finish(0), names)
}

/// Probes SH7305 MMU, UTLB/ITLB, exceptions (EXPEVT/TEA/SPC/SSR/TRA/PTEH), user-mode traps,
/// MMUCR.URC/URB/SV, associative 0xF600 writes, and P0 UTLB WT=0 vs WT=1 cache policy.
/// Runs uncached in P2 with a local VBR sub-handler in scratch_buf and restores all state cleanly.
fn build_probe_mmu_exc() -> (Vec<u8>, Vec<String>) {
    // Build the two tiny 48-byte exception sub-handlers (vec_tag=1 for VBR+0x100, vec_tag=4 for VBR+0x400)
    let make_handler = |vec_tag: i8| -> Vec<u8> {
        let mut h = Asm::new();
        h.stc_vbr(0); // r0 (bank1) = VBR_PROBE
        h.mov_imm(1, vec_tag);
        h.mov_l_store_disp(1, 0, 1); // [0x04] = vec_tag
        h.mov_l_lit(2, 0xFF00_0000);
        h.mov_l_load_disp(2, 9, 1); // 0xFF00_0024 EXPEVT
        h.mov_l_store_disp(1, 0, 2); // [0x08] = EXPEVT
        h.mov_l_load_disp(2, 3, 1); // 0xFF00_000C TEA
        h.mov_l_store_disp(1, 0, 3); // [0x0C] = TEA
        h.stc_spc(1);
        h.mov_l_store_disp(1, 0, 4); // [0x10] = SPC
        h.stc_ssr(1);
        h.mov_l_store_disp(1, 0, 5); // [0x14] = SSR
        h.mov_l_load_disp(2, 8, 1); // 0xFF00_0020 TRA
        h.mov_l_store_disp(1, 0, 6); // [0x18] = TRA
        h.mov_l_load_disp(2, 0, 1); // 0xFF00_0000 PTEH
        h.mov_l_store_disp(1, 0, 7); // [0x1C] = PTEH
        h.mov_l_load_disp(0, 0, 1); // [0x00] = resume_pc
        h.ldc_spc(1);
        h.mov_l_load_disp(0, 8, 1); // [0x20] = priv_sr
        h.ldc_ssr(1);
        h.rte();
        h.nop();
        h.finish(0)
    };
    let h100 = make_handler(1);
    let h400 = make_handler(4);

    let mut a = Asm::new();
    let mut names = Vec::new();
    let rec = |a: &mut Asm, names: &mut Vec<String>, label: &str, reg: u16| {
        a.mov_l_store(reg, 14);
        a.add_imm(14, 4);
        names.push(label.to_string());
    };

    a.sts_l_pr_push(15);
    a.mov_l_push(8, 15);
    a.mov_l_push(9, 15);
    a.mov_l_push(10, 15);
    a.mov_l_push(11, 15);
    a.mov_l_push(12, 15);
    a.mov_l_push(13, 15);
    a.mov_l_push(14, 15);

    // r14 = out_buf (P2 uncached), r10 = VBR_PROBE = scratch_buf | 0x2000_0000 (P2 uncached)
    a.mov_l_lit(0, 0x2000_0000);
    a.mov_reg(4, 14);
    a.or_reg(0, 14);
    a.mov_reg(6, 10);
    a.or_reg(0, 10);

    // Save SR (r13), VBR (r12), PTEH, PTEL, MMUCR, and UTLB[62] at VBR_PROBE + 0x40..0x54
    a.stc_sr(13);
    a.stc_vbr(12);
    a.mov_l_lit(11, 0xFF00_0000);
    a.mov_reg(10, 2);
    a.add_imm(2, 0x40); // r2 = VBR_PROBE + 0x40
    a.mov_l_load_disp(11, 0, 0); // PTEH
    a.mov_l_store_disp(0, 2, 0); // [0x40]
    a.mov_l_load_disp(11, 1, 0); // PTEL
    a.mov_l_store_disp(0, 2, 1); // [0x44]
    a.mov_l_load_disp(11, 4, 0); // MMUCR
    a.mov_l_store_disp(0, 2, 2); // [0x48]
    a.mov_l_lit(1, 0xF600_3E00); // UTLB[62] addr
    a.mov_l_load(1, 0);
    a.mov_l_store_disp(0, 2, 3); // [0x4C]
    a.mov_l_lit(1, 0xF700_3E00); // UTLB[62] data
    a.mov_l_load(1, 0);
    a.mov_l_store_disp(0, 2, 4); // [0x50]

    // priv_sr = (orig_sr | MD(0x4000_0000) | IMASK(0xF0)) & !(BL|RB|DSP|S = 0x3000_1002)
    a.mov_l_lit(0, 0x4000_00F0);
    a.mov_reg(13, 8);
    a.or_reg(0, 8);
    a.mov_l_lit(0, !0x3000_1002u32);
    a.and_reg(0, 8);
    a.mov_l_store_disp(8, 10, 8); // VBR_PROBE[0x20] = priv_sr
    a.ldc_sr(8);

    // Copy h100 -> VBR_PROBE + 0x100, h400 -> VBR_PROBE + 0x400, and RTE;NOP -> VBR_PROBE + 0x600
    a.mov_l_lit(1, 0x100);
    a.add_reg(10, 1);
    for &chunk in h100.as_chunks::<4>().0 {
        let w = u32::from_be_bytes(chunk);
        a.mov_l_lit(0, w);
        a.mov_l_store(0, 1);
        a.add_imm(1, 4);
        a.maybe_flush_lits();
    }
    a.mov_l_lit(1, 0x400);
    a.add_reg(10, 1);
    for &chunk in h400.as_chunks::<4>().0 {
        let w = u32::from_be_bytes(chunk);
        a.mov_l_lit(0, w);
        a.mov_l_store(0, 1);
        a.add_imm(1, 4);
        a.maybe_flush_lits();
    }
    a.mov_l_lit(1, 0x600);
    a.add_reg(10, 1);
    a.mov_l_lit(0, 0x002B_0009); // rte; nop
    a.mov_l_store(0, 1);

    // Install VBR_PROBE
    a.ldc_vbr(10);
    a.maybe_flush_lits();

    // Helper: emit a 4-word fault slot where `set_resume_8` records resume_pc = PR + 8
    // and after resume records (vec_tag << 16 | EXPEVT), (SPC - slot_pc), TEA (optional)
    let emit_exc_rec = |a: &mut Asm,
                        names: &mut Vec<String>,
                        prefix: &str,
                        rec_tea: bool,
                        rec_tra: bool,
                        rec_pteh: bool| {
        // [0x04]=vec_tag, [0x08]=EXPEVT -> pack (vec_tag<<16)|EXPEVT
        a.mov_l_load_disp(10, 1, 0);
        a.emit(0x4028); // shll16 r0
        a.mov_l_load_disp(10, 2, 1);
        a.or_reg(1, 0);
        a.mov_l_store(0, 14);
        a.add_imm(14, 4);
        names.push(format!("{prefix}_VEC_EXPEVT"));

        // SPC - (resume_pc - 8)
        a.mov_l_load_disp(10, 4, 0); // SPC
        a.mov_l_load_disp(10, 0, 1); // resume_pc
        a.add_imm(1, -8);
        a.sub_reg(1, 0);
        a.mov_l_store(0, 14);
        a.add_imm(14, 4);
        names.push(format!("{prefix}_SPC_OFF"));

        if rec_tea {
            a.mov_l_load_disp(10, 3, 0);
            a.mov_l_store(0, 14);
            a.add_imm(14, 4);
            names.push(format!("{prefix}_TEA"));
        }
        if rec_tra {
            a.mov_l_load_disp(10, 6, 0);
            a.mov_l_store(0, 14);
            a.add_imm(14, 4);
            names.push(format!("{prefix}_TRA"));
        }
        if rec_pteh {
            a.mov_l_load_disp(10, 7, 0);
            a.mov_l_store(0, 14);
            a.add_imm(14, 4);
            names.push(format!("{prefix}_PTEH"));
        }
        a.maybe_flush_lits();
    };

    // --- Test 1: TRAPA #0x42 (0xC342) ---
    a.bsr("set_resume_8");
    a.nop();
    a.emit(0xC342); // trapa #0x42
    a.nop();
    a.nop();
    a.nop();
    emit_exc_rec(&mut a, &mut names, "TRAPA42", false, true, false);

    // --- Test 2: General Illegal Instruction (0x0000) ---
    a.bsr("set_resume_8");
    a.nop();
    a.emit(0x0000);
    a.nop();
    a.nop();
    a.nop();
    emit_exc_rec(&mut a, &mut names, "ILL_0000", false, false, false);

    // --- Test 3: Slot Illegal Instruction (BRA +0; RTS in delay slot) ---
    a.bsr("set_resume_8");
    a.nop();
    a.emit(0xA000); // bra +0
    a.emit(0x000B); // rts (illegal in delay slot!)
    a.nop();
    a.nop();
    emit_exc_rec(&mut a, &mut names, "SLOT_ILL_RTS", false, false, false);

    // --- Test 4: Slot Illegal Instruction (BRA +0; TRAPA #0x10 in delay slot) ---
    a.bsr("set_resume_8");
    a.nop();
    a.emit(0xA000);
    a.emit(0xC310); // trapa #0x10 (illegal in delay slot!)
    a.nop();
    a.nop();
    emit_exc_rec(&mut a, &mut names, "SLOT_ILL_TRAPA", false, false, false);

    // --- Test 5: CPU Address Error Read (unaligned MOV.L @r1, r2 at 0xA802_1801) ---
    a.mov_l_lit(1, 0x0001);
    a.add_reg(10, 1);
    a.bsr("set_resume_8");
    a.nop();
    a.mov_l_load(1, 2);
    a.nop();
    a.nop();
    a.nop();
    // Record TEA - VBR_PROBE so it's address-independent
    a.mov_l_load_disp(10, 3, 0);
    a.sub_reg(10, 0);
    a.mov_l_store_disp(0, 10, 3);
    emit_exc_rec(&mut a, &mut names, "ADDR_ERR_R32", true, false, false);

    // --- Test 6: CPU Address Error Write (unaligned MOV.L r2, @r1 at VBR_PROBE + 2) ---
    a.mov_imm(1, 2);
    a.add_reg(10, 1);
    a.bsr("set_resume_8");
    a.nop();
    a.mov_l_store(2, 1);
    a.nop();
    a.nop();
    a.nop();
    a.mov_l_load_disp(10, 3, 0);
    a.sub_reg(10, 0);
    a.mov_l_store_disp(0, 10, 3);
    emit_exc_rec(&mut a, &mut names, "ADDR_ERR_W32", true, false, false);

    // --- Test 7: CPU Address Error in Delay Slot (BRA +0; MOV.L @r1, r2) ---
    a.mov_imm(1, 1);
    a.add_reg(10, 1);
    a.bsr("set_resume_8");
    a.nop();
    a.emit(0xA000); // bra +0
    a.mov_l_load(1, 2);
    a.nop();
    a.nop();
    emit_exc_rec(&mut a, &mut names, "ADDR_ERR_SLOT", false, false, false);

    // --- Ensure MMUCR.AT = 1 for MMU tests (preserve ASID = 0x55 in PTEH for clean checking) ---
    a.mov_l_lit(0, 0x0000_0055); // PTEH.ASID = 0x55
    a.mov_l_store_disp(0, 11, 0);
    // Read current MMUCR; set AT=1, SV=0
    a.mov_l_load_disp(11, 4, 0);
    a.mov_l_lit(1, !0x0000_0104u32); // clear SV(bit8) and TI(bit2)
    a.and_reg(1, 0);
    a.mov_imm(1, 1);
    a.or_reg(1, 0); // AT=1
    a.mov_l_store_disp(0, 11, 4);

    // --- Test 8: UTLB Read Miss (0x040) on unmapped P0 0x0201_0000 ---
    a.mov_l_lit(1, 0x0201_0000);
    a.bsr("set_resume_8");
    a.nop();
    a.mov_l_load(1, 2);
    a.nop();
    a.nop();
    a.nop();
    emit_exc_rec(&mut a, &mut names, "TLB_RMISS", true, false, true);

    // --- Test 9: UTLB Write Miss (0x060) on unmapped P0 0x0201_0004 ---
    a.mov_l_lit(1, 0x0201_0004);
    a.bsr("set_resume_8");
    a.nop();
    a.mov_l_store(2, 1);
    a.nop();
    a.nop();
    a.nop();
    emit_exc_rec(&mut a, &mut names, "TLB_WMISS", true, false, true);

    // Compute aligned 128-byte test block inside scratch+0x680..0x7FF so (block & 0xFFF) <= 0xF80
    // r6_test (stored at VBR_PROBE[0x54]) = P2 addr of test block
    // r9 = PPN = r6_test & 0x1FFF_F000, r7 = P0 vaddr = 0x0200_0000 | (r6_test & 0x0FFF)
    a.mov_l_lit(1, 0x700);
    a.add_reg(10, 1);
    a.mov_l_lit(0, !0x7Fu32);
    a.and_reg(0, 1); // r1 = 128B-aligned P2 addr in scratch+0x680..0x700 (never crosses 4KiB!)
    a.mov_reg(10, 2);
    a.add_imm(2, 0x40);
    a.mov_l_store_disp(1, 2, 5); // VBR_PROBE[0x54] = P2 test block base
    a.mov_l_lit(0, 0x1FFF_F000);
    a.mov_reg(1, 9);
    a.and_reg(0, 9); // r9 = PPN (4 KiB aligned)
    a.mov_l_lit(0, 0xFFF);
    a.mov_reg(1, 7);
    a.and_reg(0, 7);
    a.mov_l_lit(0, 0x0200_0000);
    a.or_reg(0, 7); // r7 = P0 vaddr of P2 test block!

    // --- Test 10: Initial Page Write (0x080): UTLB[62] VPN=0x0200_0000 ASID=0x55 V=1 D=0 PR=3 (RW) SZ=4K(01) SH=0 C=0 ---
    // UTLB[62] addr (0xF600_3E00) = VPN | (0<<9 D) | (1<<8 V) | ASID(0x55)
    // UTLB[62] data (0xF700_3E00) = PPN | (1<<8 V) | (0<<7 SZ1) | (3<<5 PR) | (1<<4 SZ0) | (0<<3 C) | (0<<2 D) | (0<<1 SH) | 0(WT)
    a.mov_l_lit(1, 0xF600_3E00);
    a.mov_l_lit(0, 0x0200_0155); // VPN=0x0200_0000, D=0, V=1, ASID=0x55
    a.mov_l_store(0, 1);
    a.mov_l_lit(1, 0xF700_3E00);
    a.mov_l_lit(0, 0x0000_0170); // V=1, PR=3, SZ=01(4K), C=0, D=0, SH=0
    a.or_reg(9, 0);
    a.mov_l_store(0, 1);
    // Reset PTEH.ASID = 0x55
    a.mov_l_lit(0, 0x0000_0055);
    a.mov_l_store_disp(0, 11, 0);
    a.bsr("set_resume_8");
    a.nop();
    a.mov_l_store(2, 7); // write to D=0 page -> EXPEVT=0x080
    a.nop();
    a.nop();
    a.nop();
    // Make TEA & PTEH address-independent relative to r7
    a.mov_l_load_disp(10, 3, 0);
    a.sub_reg(7, 0);
    a.mov_l_store_disp(0, 10, 3); // TEA - r7 (expect 0)
    a.mov_l_load_disp(10, 7, 0);
    a.mov_l_lit(1, !0x3FFu32);
    a.and_reg(7, 1);
    a.sub_reg(1, 0);
    a.mov_l_store_disp(0, 10, 7); // PTEH - (r7 & !0x3FF) (expect 0x55)
    emit_exc_rec(&mut a, &mut names, "TLB_INIT_WR", true, false, true);

    // --- Test 11: TLB Write Protection (0x0C0): UTLB[62] PR=0 (Kernel R only), D=1 ---
    a.mov_l_lit(1, 0xF600_3E00);
    a.mov_l_lit(0, 0x0200_0355); // D=1, V=1, ASID=0x55
    a.mov_l_store(0, 1);
    a.mov_l_lit(1, 0xF700_3E00);
    a.mov_l_lit(0, 0x0000_0114); // V=1, PR=0, SZ=01(4K), D=1
    a.or_reg(9, 0);
    a.mov_l_store(0, 1);
    a.bsr("set_resume_8");
    a.nop();
    a.mov_l_store(2, 7); // kernel write to PR=0 -> EXPEVT=0x0C0
    a.nop();
    a.nop();
    a.nop();
    a.mov_l_load_disp(10, 3, 0);
    a.sub_reg(7, 0);
    a.mov_l_store_disp(0, 10, 3); // TEA - r7 (expect 0)
    emit_exc_rec(&mut a, &mut names, "TLB_WPROT_K", true, false, false);

    // --- Test 12: Associative UTLB Write (0xF600_0080) clears V=0 -> next read is TLB Miss (0x040)! ---
    a.mov_l_lit(1, 0xF600_0080);
    a.mov_l_lit(0, 0x0200_0055); // VPN=0x0200_0000, D=0, V=0, ASID=0x55
    a.mov_l_store(0, 1);
    a.mov_l_lit(1, 0xF600_3E00);
    a.mov_l_load(1, 0); // read back UTLB[62] addr array (check V bit cleared!)
    rec(&mut a, &mut names, "ASSOC_UTLB62_ADDR", 0);
    a.bsr("set_resume_8");
    a.nop();
    a.mov_l_load(7, 2); // should TLB miss (0x040)!
    a.nop();
    a.nop();
    a.nop();
    emit_exc_rec(&mut a, &mut names, "ASSOC_RMISS", false, false, false);

    // --- Test 13: MMUCR.SV (bit 8) ignores ASID mismatch when SV=1 ---
    // Map UTLB[62] with ASID=0xAA, SH=0, V=1, D=1, PR=3, C=0; set PTEH.ASID=0x55
    a.mov_l_lit(1, 0xF600_3E00);
    a.mov_l_lit(0, 0x0200_03AA); // D=1, V=1, ASID=0xAA
    a.mov_l_store(0, 1);
    a.mov_l_lit(1, 0xF700_3E00);
    a.mov_l_lit(0, 0x0000_0174); // V=1, PR=3, SZ=01(4K), D=1, SH=0, C=0
    a.or_reg(9, 0);
    a.mov_l_store(0, 1);
    // Write marker 0x1357_2468 via P2 (test block base at VBR_PROBE[0x54])
    a.mov_reg(10, 2);
    a.add_imm(2, 0x40);
    a.mov_l_load_disp(2, 5, 1);
    a.mov_l_lit(0, 0x1357_2468);
    a.mov_l_store(0, 1);
    // With SV=0 and PTEH.ASID=0x55 -> read 0x0200_0F00 must miss!
    a.mov_l_lit(0, 0x0000_0055);
    a.mov_l_store_disp(0, 11, 0);
    a.bsr("set_resume_8");
    a.nop();
    a.mov_l_load(7, 2);
    a.nop();
    a.nop();
    a.nop();
    emit_exc_rec(&mut a, &mut names, "SV0_ASID_MISMATCH", false, false, false);
    // Now set MMUCR.SV=1 -> same read must HIT and return 0x1357_2468!
    a.mov_l_load_disp(11, 4, 0);
    a.mov_l_lit(1, 0x0000_0100);
    a.or_reg(1, 0);
    a.mov_l_store_disp(0, 11, 4);
    a.mov_l_load(7, 2);
    rec(&mut a, &mut names, "SV1_ASID_IGNORED_VAL", 2);
    // Clear MMUCR.SV=0
    a.mov_l_load_disp(11, 4, 0);
    a.mov_l_lit(1, !0x0000_0100u32);
    a.and_reg(1, 0);
    a.mov_l_store_disp(0, 11, 4);

    // --- Test 14: LDTLB & MMUCR.URC / URB behavior ---
    // Set MMUCR.URB = 63, URC = 62, AT = 1; load PTEH/PTEL for UTLB[62] and execute LDTLB (0x0038)!
    a.mov_l_lit(0, (63 << 18) | (62 << 10) | 1);
    a.mov_l_store_disp(0, 11, 4);
    a.mov_l_lit(0, 0x0200_0055);
    a.mov_l_store_disp(0, 11, 0); // PTEH
    a.mov_l_lit(0, 0x0000_0176); // V=1, PR=3, SZ=01(4K), D=1, SH=1, C=0
    a.or_reg(9, 0);
    a.mov_l_store_disp(0, 11, 1); // PTEL
    a.emit(0x0038); // ldtlb
    a.mov_l_load_disp(11, 4, 0); // read MMUCR right after LDTLB!
    a.mov_l_lit(1, 0x00FC_FC00); // mask URB | URC
    a.and_reg(1, 0);
    rec(&mut a, &mut names, "MMUCR_AFTER_LDTLB", 0);
    // Also read UTLB[62] addr array to confirm LDTLB wrote slot 62
    a.mov_l_lit(1, 0xF600_3E00);
    a.mov_l_load(1, 0);
    rec(&mut a, &mut names, "LDTLB_SLOT62_ADDR", 0);

    // --- Test 15: User Mode (SR.MD=0) Privilege Traps ---
    // Place 2 user-mode test snippets in P2 test block (mapped at P0 `r7` with PR=3, SH=1, C=0):
    // 15a: `mov.l @r4, r1; nop` with r4 = 0x8800_0000 (P1 read in user mode -> EXPEVT=0x0E0, TEA=0x8800_0000)
    a.mov_reg(10, 2);
    a.add_imm(2, 0x40);
    a.mov_l_load_disp(2, 5, 1);
    a.mov_l_lit(0, 0x6142_0009); // mov.l @r4, r1 ; nop
    a.mov_l_store(0, 1);
    // Invalidate ITLB entry for 0x0200_0000 first so ITLB refills cleanly
    a.mov_l_lit(1, 0xF200_0080);
    a.mov_l_lit(0, 0x0200_0055); // V=0
    a.mov_l_store(0, 1);
    a.mov_l_lit(4, 0x8800_0000);
    a.mov_l_lit(2, !0x4000_0000u32); // clear MD
    a.mov_reg(8, 3);
    a.and_reg(2, 3); // r3 = user_sr (MD=0, BL=0, RB=0, IMASK=0xF)
    a.bsr("set_resume_8");
    a.nop();
    a.ldc_spc(7); // SPC = P0 test block
    a.ldc_ssr(3); // SSR = user_sr (MD=0)
    a.rte();
    a.nop();
    // Record raw VEC|EXPEVT, TEA, and SSR.MD bit (should be 0!)
    a.mov_l_load_disp(10, 1, 0);
    a.emit(0x4028); // shll16 r0
    a.mov_l_load_disp(10, 2, 1);
    a.or_reg(1, 0);
    rec(&mut a, &mut names, "USER_P1_READ_EXPEVT", 0);
    a.mov_l_load_disp(10, 3, 0);
    rec(&mut a, &mut names, "USER_P1_READ_TEA", 0);
    a.mov_l_load_disp(10, 5, 0);
    a.mov_l_lit(1, 0x4000_0000);
    a.and_reg(1, 0);
    rec(&mut a, &mut names, "USER_P1_READ_SSR_MD", 0);

    // 15b: User mode executing privileged `SLEEP` (0x001B) -> EXPEVT=0x180
    a.mov_reg(10, 2);
    a.add_imm(2, 0x40);
    a.mov_l_load_disp(2, 5, 1);
    a.mov_l_lit(0, 0x001B_0009); // sleep ; nop
    a.mov_l_store(0, 1);
    a.bsr("set_resume_8");
    a.nop();
    a.ldc_spc(7);
    a.ldc_ssr(3);
    a.rte();
    a.nop();
    a.mov_l_load_disp(10, 1, 0);
    a.emit(0x4028); // shll16 r0
    a.mov_l_load_disp(10, 2, 1);
    a.or_reg(1, 0);
    rec(&mut a, &mut names, "USER_SLEEP_EXPEVT", 0);

    // --- Test 16: P0 UTLB Copy-Back (C=1, WT=0) vs Write-Through (C=1, WT=1) ---
    // Record CCR first
    a.mov_l_load_disp(11, 7, 0); // 0xFF00_001C CCR
    rec(&mut a, &mut names, "P0_TEST_CCR", 0);
    // Map UTLB[62] C=1, WT=0, D=1, PR=3, SH=1, V=1 -> PTEL = PPN | 0x017E
    a.mov_l_lit(1, 0xF700_3E00);
    a.mov_l_lit(0, 0x0000_017E); // C=1(8), D=1(4), SH=1(2), WT=0(0)
    a.or_reg(9, 0);
    a.mov_l_store(0, 1);
    // Test address: r5 = r7 + 0x40 (P0), r6 = P2 test block + 0x40 (P2 uncached)
    a.mov_reg(7, 5);
    a.add_imm(5, 0x40);
    a.mov_reg(10, 2);
    a.add_imm(2, 0x40);
    a.mov_l_load_disp(2, 5, 6);
    a.add_imm(6, 0x40);
    a.emit(0x0593); // ocbi @r5
    a.mov_l_lit(0, 0x1111_AAAA);
    a.mov_l_store(0, 6); // P2 = 0x1111_AAAA
    a.mov_l_load(5, 0); // P0 read -> warm O-cache line
    a.mov_l_lit(0, 0x2222_BBBB);
    a.mov_l_store(0, 5); // P0 write (WT=0!)
    a.mov_l_load(6, 0); // P2 read BEFORE ocbwb
    rec(&mut a, &mut names, "P0_WT0_P2_BEFORE_WB", 0);
    a.emit(0x05A3); // ocbwb @r5
    a.mov_l_load(6, 0); // P2 read AFTER ocbwb
    rec(&mut a, &mut names, "P0_WT0_P2_AFTER_WB", 0);
    a.ocbp(5);

    // Now test WT=1: PTEL = PPN | 0x017F (C=1, D=1, SH=1, WT=1)
    a.mov_l_lit(1, 0xF700_3E00);
    a.mov_l_lit(0, 0x0000_017F);
    a.or_reg(9, 0);
    a.mov_l_store(0, 1);
    a.emit(0x0593); // ocbi @r5
    a.mov_l_lit(0, 0x3333_CCCC);
    a.mov_l_store(0, 6); // P2 = 0x3333_CCCC
    a.mov_l_load(5, 0); // P0 read -> warm O-cache line
    a.mov_l_lit(0, 0x4444_DDDD);
    a.mov_l_store(0, 5); // P0 write (WT=1!)
    a.mov_l_load(6, 0); // P2 read BEFORE ocbwb
    rec(&mut a, &mut names, "P0_WT1_P2_BEFORE_WB", 0);
    a.ocbp(5);

    // ---- Restore ALL state cleanly ----
    a.mov_reg(10, 2);
    a.add_imm(2, 0x40); // r2 = VBR_PROBE + 0x40
    // Invalidate ITLB entry for 0x0200_0000
    a.mov_l_lit(1, 0xF200_0080);
    a.mov_l_lit(0, 0x0200_0055);
    a.mov_l_store(0, 1);
    // Restore UTLB[62]
    a.mov_l_lit(1, 0xF600_3E00);
    a.mov_l_load_disp(2, 3, 0);
    a.mov_l_store(0, 1);
    a.mov_l_lit(1, 0xF700_3E00);
    a.mov_l_load_disp(2, 4, 0);
    a.mov_l_store(0, 1);
    // Restore PTEH, PTEL, MMUCR, VBR, SR
    a.mov_l_load_disp(2, 0, 0);
    a.mov_l_store_disp(0, 11, 0);
    a.mov_l_load_disp(2, 1, 0);
    a.mov_l_store_disp(0, 11, 1);
    a.mov_l_load_disp(2, 2, 0);
    a.mov_l_store_disp(0, 11, 4);
    a.ldc_vbr(12);
    a.ldc_sr(13);

    a.mov_l_load_postinc(15, 14);
    a.mov_l_load_postinc(15, 13);
    a.mov_l_load_postinc(15, 12);
    a.mov_l_load_postinc(15, 11);
    a.mov_l_load_postinc(15, 10);
    a.mov_l_load_postinc(15, 9);
    a.mov_l_load_postinc(15, 8);
    a.lds_l_pr_pop(15);
    a.mov_imm(0, 0);
    a.rts();
    a.nop();

    // Subroutine: set_resume_8 (VBR_PROBE[0] = PR + 8, VBR_PROBE[4] = 0)
    a.label("set_resume_8");
    a.emit(0x002A); // sts pr, r0
    a.add_imm(0, 8);
    a.mov_l_store_disp(0, 10, 0);
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 10, 1);
    a.rts();
    a.nop();

    (a.finish(0), names)
}

/// Probes SH7305 DMAC (0xFE00_8000), SDHI clock-gating (0xA4CF), ADC conversion (0xA461),
/// and PMU (0xA44C) live against physical silicon. Restores all modified registers cleanly.
fn build_probe_dmac_periph() -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new();
    let mut names = Vec::new();
    let rec = |a: &mut Asm, names: &mut Vec<String>, label: &str, reg: u16| {
        a.mov_l_store(reg, 14);
        a.add_imm(14, 4);
        names.push(label.to_string());
    };

    a.sts_l_pr_push(15);
    a.mov_l_push(8, 15);
    a.mov_l_push(9, 15);
    a.mov_l_push(10, 15);
    a.mov_l_push(11, 15);
    a.mov_l_push(12, 15);
    a.mov_l_push(13, 15);
    a.mov_l_push(14, 15);

    // r14 = out_buf (P2), r10 = scratch_buf (P2), r9 = physical scratch_buf (29-bit)
    a.mov_l_lit(0, 0x2000_0000);
    a.mov_reg(4, 14);
    a.or_reg(0, 14);
    a.mov_reg(6, 10);
    a.or_reg(0, 10);
    a.mov_l_lit(0, 0x1FFF_FFFF);
    a.mov_reg(10, 9);
    a.and_reg(0, 9);

    // r11 = DMAC base (0xFE00_8000); first test DMAC gated OFF (MSTPCR0 bit 21 = 1), then un-gate!
    a.mov_l_lit(11, 0xFE00_8000);
    a.mov_l_lit(1, 0xA415_0030); // MSTPCR0
    a.mov_l_load(1, 8); // r8 = saved MSTPCR0
    a.mov_l_lit(0, 0x0020_0000);
    a.or_reg(8, 0);
    a.mov_l_store(0, 1); // gate DMAC OFF
    a.mov_l_lit(2, 0xFE00_8028);
    a.mov_l_load(2, 0);
    rec(&mut a, &mut names, "DMAC_GATED_TCR0", 0);
    // Un-gate DMAC (clear MSTPCR0 bit 21)
    a.mov_l_lit(0, !0x0020_0000u32);
    a.and_reg(8, 0);
    a.mov_l_store(0, 1);

    // Save DMAOR (+0x60, 16-bit) and CH0 regs (+0x20..+0x2C) at scratch+0x00..0x14
    a.mov_l_lit(1, 0xFE00_8060);
    a.mov_w_load(1, 0);
    a.extu_w(0, 0);
    a.mov_l_store_disp(0, 10, 0); // saved DMAOR
    a.mov_l_lit(1, 0xFE00_8020);
    for i in 0..4u16 {
        a.mov_l_load_disp(1, i, 0);
        a.mov_l_store_disp(0, 10, 1 + i);
    }

    // Prepare 16-byte source pattern at scratch+0x100 (P2) and zero destination at scratch+0x200 (P2)
    a.mov_l_lit(2, 0x100);
    a.add_reg(10, 2); // r2 = src P2
    a.mov_l_lit(3, 0x200);
    a.add_reg(10, 3); // r3 = dst P2
    a.mov_l_lit(0, 0x1122_3344);
    a.mov_l_store_disp(0, 2, 0);
    a.mov_l_lit(0, 0x5566_7788);
    a.mov_l_store_disp(0, 2, 1);
    a.mov_l_lit(0, 0x99AA_BBCC);
    a.mov_l_store_disp(0, 2, 2);
    a.mov_l_lit(0, 0xDDEE_FF00);
    a.mov_l_store_disp(0, 2, 3);
    a.mov_imm(0, 0);
    for i in 0..4u16 {
        a.mov_l_store_disp(0, 3, i);
    }
    a.maybe_flush_lits();

    // 1. Disable DMAOR (DME=0), arm CH0 for 4x 4-byte copy (SM=1, DM=1, TS=2 [4B], RS=4 [auto], DE=1)
    // CHCR = (1<<14 DM) | (1<<12 SM) | (4<<8 RS=auto) | (2<<3 TS=4B) | 1(DE) = 0x5411
    a.mov_l_lit(1, 0xFE00_8060);
    a.mov_imm(0, 0);
    a.mov_w_store(0, 1); // DMAOR = 0
    a.mov_l_lit(1, 0xFE00_8020);
    a.mov_l_lit(0, 0x100);
    a.add_reg(9, 0);
    a.mov_l_store_disp(0, 1, 0); // SAR0 = phys(src)
    a.mov_l_lit(0, 0x200);
    a.add_reg(9, 0);
    a.mov_l_store_disp(0, 1, 1); // DAR0 = phys(dst)
    a.mov_imm(0, 4);
    a.mov_l_store_disp(0, 1, 2); // TCR0 = 4
    a.mov_l_lit(0, 0x0000_5411); // DM=1, SM=1, RS=4 (auto), TS=2 (4B), DE=1
    a.mov_l_store_disp(0, 1, 3); // CHCR0
    // With DMAOR.DME=0, transfer must NOT have run yet!
    a.mov_l_load_disp(1, 2, 0);
    rec(&mut a, &mut names, "DMAC_DME0_TCR", 0);
    a.mov_l_load_disp(3, 0, 0);
    rec(&mut a, &mut names, "DMAC_DME0_DST0", 0);

    // 2. Now enable DMAOR.DME=1 (0x0001) -> armed CH0 runs!
    a.mov_l_lit(5, 0xFE00_8060);
    a.mov_imm(0, 1);
    a.mov_w_store(0, 5);
    // Tiny settle spin for hardware DMA completion (16 bytes takes <20 cycles)
    a.mov_imm(0, 32);
    a.label("dmac_wait_1");
    a.dt(0);
    a.bf("dmac_wait_1");
    a.mov_l_load_disp(1, 2, 0);
    rec(&mut a, &mut names, "DMAC_4B_TCR_AFTER", 0);
    a.mov_l_load_disp(1, 3, 0);
    a.mov_imm(5, 3);
    a.and_reg(5, 0); // mask TE|DE
    rec(&mut a, &mut names, "DMAC_4B_CHCR_TEDE", 0);
    a.mov_l_load_disp(1, 0, 0);
    a.sub_reg(9, 0); // SAR0 - phys_scratch (expect 0x110)
    rec(&mut a, &mut names, "DMAC_4B_SAR_OFF", 0);
    a.mov_l_load_disp(1, 1, 0);
    a.sub_reg(9, 0); // DAR0 - phys_scratch (expect 0x210)
    rec(&mut a, &mut names, "DMAC_4B_DAR_OFF", 0);
    a.mov_l_load_disp(3, 0, 0);
    rec(&mut a, &mut names, "DMAC_4B_DST0", 0);
    a.mov_l_load_disp(3, 3, 0);
    rec(&mut a, &mut names, "DMAC_4B_DST3", 0);
    a.maybe_flush_lits();

    // 3. Test 16-byte burst (TS=3 -> bits 4..3 = 3 -> 0x5419) with count=1 into dst+0x20
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 1, 3); // clear CHCR0
    a.mov_l_lit(0, 0x100);
    a.add_reg(9, 0);
    a.mov_l_store_disp(0, 1, 0); // SAR0 = phys(src)
    a.mov_l_lit(0, 0x220);
    a.add_reg(9, 0);
    a.mov_l_store_disp(0, 1, 1); // DAR0 = phys(dst+0x20)
    a.mov_imm(0, 1);
    a.mov_l_store_disp(0, 1, 2); // TCR0 = 1 (1 x 16B)
    a.mov_l_lit(0, 0x0000_5419); // DM=1, SM=1, RS=4, TS=3 (16B), DE=1
    a.mov_l_store_disp(0, 1, 3);
    a.mov_imm(0, 32);
    a.label("dmac_wait_2");
    a.dt(0);
    a.bf("dmac_wait_2");
    a.mov_l_load_disp(3, 8, 0); // dst+0x20
    rec(&mut a, &mut names, "DMAC_16B_DST0", 0);
    a.mov_l_load_disp(3, 11, 0); // dst+0x2C
    rec(&mut a, &mut names, "DMAC_16B_DST3", 0);
    a.mov_l_load_disp(1, 0, 0);
    a.sub_reg(9, 0); // expect 0x110
    rec(&mut a, &mut names, "DMAC_16B_SAR_OFF", 0);

    // 4. Verify SH7305 CHCR.TE read-1-then-write-0 rule, then run fixed-source fill (SM=0, DM=1, TS=2 [4B], count=2)
    // First write 0 WITHOUT reading CHCR0 -> TE stays 1!
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 1, 3);
    a.mov_l_load_disp(1, 3, 0); // now read CHCR0 -> should STILL have TE=1 (0x2)!
    a.mov_imm(5, 3);
    a.and_reg(5, 0);
    rec(&mut a, &mut names, "DMAC_TE_STICKY_UNREAD", 0);
    // Now that TE=1 was read, writing 0 clears TE!
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 1, 3);
    a.mov_l_lit(0, 0x104);
    a.add_reg(9, 0);
    a.mov_l_store_disp(0, 1, 0); // SAR0 = phys(src+4) -> 0x5566_7788
    a.mov_l_lit(0, 0x230);
    a.add_reg(9, 0);
    a.mov_l_store_disp(0, 1, 1); // DAR0 = phys(dst+0x30)
    a.mov_imm(0, 2);
    a.mov_l_store_disp(0, 1, 2); // TCR0 = 2
    a.mov_l_lit(0, 0x0000_4411); // DM=1, SM=0, RS=4, TS=2 (4B), DE=1
    a.mov_l_store_disp(0, 1, 3);
    a.mov_imm(0, 32);
    a.label("dmac_wait_3");
    a.dt(0);
    a.bf("dmac_wait_3");
    a.mov_l_load_disp(3, 12, 0); // dst+0x30
    rec(&mut a, &mut names, "DMAC_FIX_DST0", 0);
    a.mov_l_load_disp(3, 13, 0); // dst+0x34
    rec(&mut a, &mut names, "DMAC_FIX_DST1", 0);
    a.mov_l_load_disp(1, 0, 0);
    a.sub_reg(9, 0); // SAR0 unchanged -> expect 0x104
    rec(&mut a, &mut names, "DMAC_FIX_SAR_OFF", 0);

    // Restore DMAC CH0 and DMAOR (read CHCR0 first so TE clears cleanly)
    a.mov_l_load_disp(1, 3, 0);
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 1, 3);
    for i in 0..4u16 {
        a.mov_l_load_disp(10, 1 + i, 0);
        a.mov_l_store_disp(0, 1, i);
    }
    a.mov_l_lit(5, 0xFE00_8060);
    a.mov_l_load_disp(10, 0, 0);
    a.mov_w_store(0, 5);
    // Restore MSTPCR0 (r8)
    a.mov_l_lit(1, 0xA415_0030);
    a.mov_l_store(8, 1);
    a.maybe_flush_lits();

    // 5. SDHI (0xA4CF) clock-gating via MSTPCR2 bit 17 (0x0002_0000)
    a.mov_l_lit(1, 0xA415_0038); // MSTPCR2
    a.mov_l_load(1, 12); // r12 = saved MSTPCR2
    a.mov_l_lit(2, 0xA4CF_0020); // SD_INFO1_MASK
    // Gate OFF bit 17 -> read must be 0
    a.mov_l_lit(0, 0x0002_0000);
    a.or_reg(12, 0);
    a.mov_l_store(0, 1);
    a.mov_w_load(2, 0);
    a.extu_w(0, 0);
    rec(&mut a, &mut names, "SDHI_GATED_READ", 0);
    // Gate ON bit 17 = 0 -> write 0x031D & 0x837F, read back!
    a.mov_l_lit(0, !0x0002_0000u32);
    a.and_reg(12, 0);
    a.mov_l_store(0, 1);
    a.mov_l_lit(0, 0x031D);
    a.mov_w_store(0, 2);
    a.mov_w_load(2, 0);
    a.extu_w(0, 0);
    rec(&mut a, &mut names, "SDHI_INFO1_MASK_RW", 0);
    a.mov_l_lit(3, 0xA4CF_0022);
    a.mov_l_lit(0, 0x837F);
    a.mov_w_store(0, 3);
    a.mov_w_load(3, 0);
    a.extu_w(0, 0);
    rec(&mut a, &mut names, "SDHI_INFO2_MASK_RW", 0);
    // Restore MSTPCR2
    a.mov_l_store(12, 1);
    a.maybe_flush_lits();

    // 6. ADC (0xA461_0088) single conversion completion flags (ADF=bit15, ADST=bit13)
    a.mov_l_lit(1, 0xA461_0088);
    a.mov_w_load(1, 13); // save ADCSR
    a.mov_l_lit(0, 0x2040); // ADST=1, CKS=1, ch=0
    a.mov_w_store(0, 1);
    a.mov_l_lit(2, 20000);
    a.label("adc_poll");
    a.mov_w_load(1, 0);
    a.mov_l_lit(3, 0x8000);
    a.tst_reg(3, 0);
    a.bf("adc_done");
    a.dt(2);
    a.bf("adc_poll");
    a.label("adc_done");
    a.mov_l_lit(3, 0xA000); // mask ADF(0x8000) | ADST(0x2000)
    a.and_reg(3, 0);
    rec(&mut a, &mut names, "ADC_DONE_ADF_ADST", 0);
    a.mov_w_store(13, 1); // restore ADCSR

    // 7. PMU (0xA44C) non-destructive read check
    a.mov_l_lit(1, 0xA44C_0004);
    a.mov_w_load(1, 0);
    a.extu_w(0, 0);
    rec(&mut a, &mut names, "PMU_0004", 0);
    a.mov_l_lit(1, 0xA44C_0006);
    a.mov_b_load(1, 0);
    a.extu_b(0, 0);
    rec(&mut a, &mut names, "PMU_0006", 0);

    a.mov_l_load_postinc(15, 14);
    a.mov_l_load_postinc(15, 13);
    a.mov_l_load_postinc(15, 12);
    a.mov_l_load_postinc(15, 11);
    a.mov_l_load_postinc(15, 10);
    a.mov_l_load_postinc(15, 9);
    a.mov_l_load_postinc(15, 8);
    a.lds_l_pr_pop(15);
    a.mov_imm(0, 0);
    a.rts();
    a.nop();
    (a.finish(0), names)
}

/// Targeted probe answering exact SH7305 silicon questions uncovered by stateful MBT:
/// 1. DMAC decrement mode (SM=2/DM=2) across TS=0(1B),1(2B),2(4B),3(16B),4(32B) + DMAOR.AE
/// 2. LDRS/LDRE/SETRC behavior when SR.DSP=0
/// 3. RTE delay-slot SR visibility (RB/BL/MD)
fn build_probe_silicon_mbt() -> (Vec<u8>, Vec<String>) {
    let exc_handler = {
        let mut h = Asm::new();
        h.stc_vbr(0);
        h.mov_l_lit(1, 0xFF00_0024); // EXPEVT
        h.mov_l_load(1, 2);
        h.mov_l_store_disp(2, 0, 1); // [0x04] = EXPEVT
        h.mov_l_load_disp(0, 0, 2); // [0x00] = RESUME_PC
        h.ldc_spc(2);
        h.mov_l_load_disp(0, 2, 2); // [0x08] = CLEAN_SR
        h.ldc_ssr(2);
        h.rte();
        h.nop();
        let mut b = h.finish(0);
        while !b.len().is_multiple_of(4) {
            b.push(0);
        }
        b
    };

    let mut a = Asm::new();
    let mut names = Vec::new();
    let rec = |a: &mut Asm, names: &mut Vec<String>, label: &str, reg: u16| {
        a.mov_l_store(reg, 14);
        a.add_imm(14, 4);
        names.push(label.to_string());
    };

    a.sts_l_pr_push(15);
    for r in 8..=14 {
        a.mov_l_push(r, 15);
    }

    // r14 = P2 out_buf, r10 = P2 scratch_buf (also VBR), r9 = phys(scratch_buf)
    a.mov_l_lit(0, 0x2000_0000);
    a.mov_reg(4, 14);
    a.or_reg(0, 14);
    a.mov_reg(6, 10);
    a.or_reg(0, 10);
    a.mov_l_lit(0, 0x1FFF_FFFF);
    a.mov_reg(10, 9);
    a.and_reg(0, 9);

    // Save MSTPCR0 (r8), DMAOR, CH0 regs at scratch+0x40..0x54
    a.mov_l_lit(1, 0xA415_0030);
    a.mov_l_load(1, 8);
    a.mov_l_lit(0, !0x0020_0000u32);
    a.and_reg(8, 0);
    a.mov_l_store(0, 1);

    a.mov_l_lit(12, 0xFE00_8060); // DMAOR
    a.mov_l_lit(11, 0xFE00_8020); // CH0
    a.mov_w_load(12, 0);
    a.extu_w(0, 0);
    a.mov_l_lit(2, 0x40);
    a.add_reg(10, 2);
    a.mov_l_store_disp(0, 2, 0);
    for i in 0..4u16 {
        a.mov_l_load_disp(11, i, 0);
        a.mov_l_store_disp(0, 2, 1 + i);
    }

    // ---- Part 1: DMAC decrement probes (TS = 0,1,2,3,4 with SM=1, DM=2 and SM=2, DM=1) ----
    // Seed src at scratch+0x200..0x280 with 0x1111_0000, 0x2222_0001, ...
    for &(label, ts, sm, dm, count) in &[
        ("DMAC_1B_DM2", 0u32, 1u32, 2u32, 4u8),
        ("DMAC_2B_DM2", 1, 1, 2, 2),
        ("DMAC_4B_DM2", 2, 1, 2, 2),
        ("DMAC_4B_SM2", 2, 2, 1, 2),
        ("DMAC_16B_DM2", 3, 1, 2, 2),
        ("DMAC_16B_SM2", 3, 2, 1, 2),
        ("DMAC_32B_DM2", 4, 1, 2, 2),
        ("DMAC_32B_SM2", 4, 2, 1, 2),
    ] {
        // Clear CHCR0 & DMAOR (read first so TE/AE clear)
        a.mov_l_load_disp(11, 3, 0);
        a.mov_w_load(12, 0);
        a.mov_imm(0, 0);
        a.mov_l_store_disp(0, 11, 3);
        a.mov_imm(0, 1);
        a.mov_w_store(0, 12); // DMAOR = 1

        // Seed src at scratch+0x200..0x280: words 0xA000_0000 + i*0x0101_0101
        a.mov_l_lit(2, 0x200);
        a.add_reg(10, 2);
        a.mov_l_lit(3, 0xA102_0304);
        a.mov_l_lit(5, 0x0101_0101);
        a.mov_imm(7, 32);
        let l1 = a.uid("ps");
        a.label(&l1);
        a.mov_l_store(3, 2);
        a.add_reg(5, 3);
        a.add_imm(2, 4);
        a.dt(7);
        a.bf(&l1);

        // Zero dst at scratch+0x300..0x3C0
        a.mov_l_lit(2, 0x300);
        a.add_reg(10, 2);
        a.mov_imm(0, 0);
        a.mov_imm(7, 48);
        let l2 = a.uid("pd");
        a.label(&l2);
        a.mov_l_store(0, 2);
        a.add_imm(2, 4);
        a.dt(7);
        a.bf(&l2);

        // SAR = phys + 0x240, DAR = phys + 0x340 (both 64B aligned!)
        a.mov_l_lit(0, 0x240);
        a.add_reg(9, 0);
        a.mov_l_store_disp(0, 11, 0);
        a.mov_l_lit(0, 0x340);
        a.add_reg(9, 0);
        a.mov_l_store_disp(0, 11, 1);
        a.mov_imm(0, count as i8);
        a.mov_l_store_disp(0, 11, 2);
        let chcr =
            (dm << 14) | (sm << 12) | (4 << 8) | (((ts >> 2) & 1) << 20) | ((ts & 3) << 3) | 1;
        a.mov_l_lit(0, chcr);
        a.mov_l_store_disp(0, 11, 3);
        a.mov_imm(0, 48);
        let lw = a.uid("pw");
        a.label(&lw);
        a.dt(0);
        a.bf(&lw);

        // Record: DMAOR, (CHCR&3)<<16 | TCR, SAR_end - phys, DAR_end - phys, dst[0x338], dst[0x33C], dst[0x340], dst[0x344]
        a.mov_w_load(12, 0);
        a.extu_w(0, 0);
        rec(&mut a, &mut names, &format!("{label}_DMAOR"), 0);
        a.mov_l_load_disp(11, 3, 0);
        a.mov_imm(5, 3);
        a.and_reg(5, 0);
        a.emit(0x4028); // shll16 r0
        a.mov_l_load_disp(11, 2, 1);
        a.or_reg(1, 0);
        rec(&mut a, &mut names, &format!("{label}_TEDE_TCR"), 0);
        a.mov_l_load_disp(11, 0, 0);
        a.sub_reg(9, 0);
        rec(&mut a, &mut names, &format!("{label}_SAR_END"), 0);
        a.mov_l_load_disp(11, 1, 0);
        a.sub_reg(9, 0);
        rec(&mut a, &mut names, &format!("{label}_DAR_END"), 0);
        a.mov_l_lit(2, 0x338);
        a.add_reg(10, 2);
        a.mov_l_load_disp(2, 0, 0);
        rec(&mut a, &mut names, &format!("{label}_D338"), 0);
        a.mov_l_load_disp(2, 1, 0);
        rec(&mut a, &mut names, &format!("{label}_D33C"), 0);
        a.mov_l_load_disp(2, 2, 0);
        rec(&mut a, &mut names, &format!("{label}_D340"), 0);
        a.mov_l_load_disp(2, 3, 0);
        rec(&mut a, &mut names, &format!("{label}_D344"), 0);
        a.maybe_flush_lits();
    }

    // Restore DMAC & MSTPCR0
    a.mov_l_load_disp(11, 3, 0);
    a.mov_w_load(12, 0);
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 11, 3);
    a.mov_l_lit(2, 0x40);
    a.add_reg(10, 2);
    for i in 0..4u16 {
        a.mov_l_load_disp(2, 1 + i, 0);
        a.mov_l_store_disp(0, 11, i);
    }
    a.mov_l_load_disp(2, 0, 0);
    a.mov_w_store(0, 12);
    a.mov_l_lit(1, 0xA415_0030);
    a.mov_l_store(8, 1);

    // ---- Part 2: LDRS / LDRE / SETRC when SR.DSP == 0 ----
    a.stc_vbr(12);
    a.stc_sr(13);
    a.mov_l_lit(0, 0x4000_00F0); // MD=1, RB=0, BL=0, DSP=0, IMASK=15
    a.mov_l_store_disp(0, 10, 2); // [0x08] = CLEAN_SR
    a.ldc_sr(0);
    // Install exc_handler at VBR + 0x100
    a.mov_l_lit(1, 0x100);
    a.add_reg(10, 1);
    for &ch in exc_handler.as_chunks::<4>().0 {
        a.mov_l_lit(0, u32::from_be_bytes(ch));
        a.mov_l_store(0, 1);
        a.add_imm(1, 4);
        a.maybe_flush_lits();
    }
    a.ldc_vbr(10);

    for &(label, op) in &[
        ("DSP0_LDRS", 0x8C01u16),
        ("DSP0_LDRE", 0x8E01u16),
        ("DSP0_SETRC", 0x4114u16),
    ] {
        a.mov_imm(0, 0);
        a.mov_l_store_disp(0, 10, 1); // clear EXPEVT
        a.mov_imm(1, 0); // r1 = 0 for SETRC
        a.bsr("pmbt_set_resume_4");
        a.nop();
        a.emit(op);
        a.nop();
        a.mov_l_load_disp(10, 1, 0);
        rec(&mut a, &mut names, label, 0);
        // Clean SR in case SETRC didn't trap
        a.mov_l_lit(0, 0x4000_00F0);
        a.ldc_sr(0);
    }

    // ---- Part 3: RTE delay slot reading P2 memory when SSR.MD == 0 (kernel -> user) ----
    // Set VBR[0x00] = after_test, SPC = after_test, SSR = 0x0000_00F0 (MD=0, user mode!),
    // execute `RTE; MOV.L @r10, r2` (P2 read in RTE delay slot!) -> does it succeed or trap 0x0E0?!
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 10, 1); // clear EXPEVT
    a.mov_l_lit(0, 0x0000_00F0); // MD=0, user mode!
    a.ldc_ssr(0);
    a.bsr("pmbt_set_resume_8");
    a.nop();
    // Note: SPC must be a U0 address OR we test whether delay slot traps BEFORE jumping to SPC!
    // Wait: if delay slot succeeds, jumping to P2 in user mode will trap with 0x0E0 on fetch anyway!
    // To distinguish delay-slot fault vs target-fetch fault, put `MOV #77, R3` as target? No, check SPC in exc_handler!
    // Even simpler: test `RTE; STC SR, R2` with `SSR = 0x0000_00F0` (MD=0) and SPC = P2 (+8)!
    // If `STC SR, R2` runs with MD=0 -> EXPEVT=0x1A0 or 0x180 (illegal!); if it runs with MD=1 -> succeeds, then fetch at SPC traps with EXPEVT=0x0E0!
    a.ldc_spc(1);
    a.mov_imm(2, 0);
    a.rte();
    a.stc_sr(2); // privileged op in RTE delay slot while SSR.MD=0!
    a.nop();
    a.nop();
    a.mov_l_load_disp(10, 1, 0);
    rec(&mut a, &mut names, "RTE_MD0_SLOT_STC_EXPEVT", 0);
    rec(&mut a, &mut names, "RTE_MD0_SLOT_STC_R2", 2);

    a.ldc_vbr(12);
    a.ldc_sr(13);
    for r in (8..=14).rev() {
        a.mov_l_load_postinc(15, r);
    }
    a.lds_l_pr_pop(15);
    a.mov_imm(0, 0);
    a.rts();
    a.nop();

    a.label("pmbt_set_resume_4");
    a.sts_pr(1);
    a.add_imm(1, 4);
    a.mov_l_store_disp(1, 10, 0);
    a.rts();
    a.nop();

    a.label("pmbt_set_resume_8");
    a.sts_pr(1);
    a.add_imm(1, 8);
    a.mov_l_store_disp(1, 10, 0);
    a.rts();
    a.nop();

    (a.finish(0), names)
}

// ---------------------------------------------------------------------------
// Silicon-Backed Stateful MBT Fuzzers (DMAC, O-Cache+MMU, CPU Control-Flow)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum SilDmacOp {
    SetGated(bool),
    WriteDmaor {
        dme: bool,
    },
    ConfigArm {
        from_xram: bool,
        src_off: u16,
        dst_off: u16,
        count: u8,
        ts: u8, // 0=1B, 1=2B, 2=4B, 3=16B, 4=32B
        sm: u8, // 0=fixed, 1=inc, 2=dec
        dm: u8, // 0=fixed, 1=inc, 2=dec
        de: bool,
    },
    ReadChcr,
    ClearChcr,
}

#[derive(Clone, Debug)]
struct SilDmacCase {
    ops: Vec<SilDmacOp>,
}

fn gen_sil_dmac_case(rng: &mut Rng) -> SilDmacCase {
    let mut ops = Vec::with_capacity(8);
    // Start with an explicit DMAOR choice so sequences explore both DME=0->1 and immediate firing
    ops.push(SilDmacOp::WriteDmaor {
        dme: rng.next_usize(2) == 1,
    });
    for _ in 0..7 {
        let op = match rng.next_usize(10) {
            0 => SilDmacOp::SetGated(rng.next_usize(3) == 0),
            1..=2 => SilDmacOp::WriteDmaor {
                dme: rng.next_usize(3) != 0,
            },
            3..=6 => {
                let ts = rng.next_usize(5) as u8;
                let align: u16 = match ts {
                    0 => 1,
                    1 => 2,
                    2 => 4,
                    3 => 16,
                    _ => 32,
                };
                // Keep src in 0x140..0x1C0 (safe for 32B dec×2 inside 0x100..0x200)
                // and dst in 0x240..0x2C0 (inside 0x200..0x300)
                let src_off = 0x140 + ((rng.next_usize(4) as u16) * align).min(0x40);
                let dst_off = 0x240 + ((rng.next_usize(4) as u16) * align).min(0x40);
                let count = if ts >= 3 {
                    1 + (rng.next_usize(2) as u8)
                } else {
                    1 + (rng.next_usize(4) as u8)
                };
                SilDmacOp::ConfigArm {
                    from_xram: rng.next_usize(3) == 0,
                    src_off,
                    dst_off,
                    count,
                    ts,
                    sm: rng.next_usize(3) as u8,
                    dm: rng.next_usize(3) as u8,
                    de: rng.next_usize(4) != 0,
                }
            }
            7..=8 => SilDmacOp::ReadChcr,
            _ => SilDmacOp::ClearChcr,
        };
        ops.push(op);
    }
    SilDmacCase { ops }
}

fn build_sil_dmac_batch(cases: &[SilDmacCase]) -> Vec<u8> {
    let mut a = Asm::new();
    a.sts_l_pr_push(15);
    for r in 8..=14 {
        a.mov_l_push(r, 15);
    }

    // r14 = P2 out_buf, r10 = P2 scratch_buf, r9 = phys(scratch_buf)
    a.mov_l_lit(0, 0x2000_0000);
    a.mov_reg(4, 14);
    a.or_reg(0, 14);
    a.mov_reg(6, 10);
    a.or_reg(0, 10);
    a.mov_l_lit(0, 0x1FFF_FFFF);
    a.mov_reg(10, 9);
    a.and_reg(0, 9);

    // Save MSTPCR0 (r8) and un-gate DMAC (clear bit 21)
    a.mov_l_lit(1, 0xA415_0030);
    a.mov_l_load(1, 8);
    a.mov_l_lit(0, !0x0020_0000u32);
    a.and_reg(8, 0);
    a.mov_l_store(0, 1);

    // Save DMAOR + CH0 regs at scratch+0x00..0x14, and XRAM[0..0x100] at scratch+0x400..0x500
    a.mov_l_lit(1, 0xFE00_8060);
    a.mov_w_load(1, 0);
    a.extu_w(0, 0);
    a.mov_l_store_disp(0, 10, 0);
    a.mov_l_lit(1, 0xFE00_8020);
    for i in 0..4u16 {
        a.mov_l_load_disp(1, i, 0);
        a.mov_l_store_disp(0, 10, 1 + i);
    }
    a.mov_l_lit(2, 0xE500_7000);
    a.mov_l_lit(3, 0x400);
    a.add_reg(10, 3);
    a.mov_imm(5, 64);
    a.label("save_xram");
    a.mov_l_load_postinc(2, 0);
    a.mov_l_store(0, 3);
    a.add_imm(3, 4);
    a.dt(5);
    a.bf("save_xram");
    a.maybe_flush_lits();

    // Seed XRAM[0x00..0x100] with deterministic pattern
    a.mov_l_lit(2, 0xE500_7000);
    a.mov_l_lit(3, 0xA500_0001);
    a.mov_l_lit(5, 0x0102_0304);
    a.mov_imm(11, 64);
    a.label("seed_xram");
    a.mov_l_store(3, 2);
    a.add_reg(5, 3);
    a.add_imm(2, 4);
    a.dt(11);
    a.bf("seed_xram");
    a.maybe_flush_lits();

    // r11 = CH0 base (0xFE00_8020), r12 = DMAOR (0xFE00_8060), r13 = MSTPCR0 (0xA415_0030)
    a.mov_l_lit(11, 0xFE00_8020);
    a.mov_l_lit(12, 0xFE00_8060);
    a.mov_l_lit(13, 0xA415_0030);
    a.maybe_flush_lits();

    for case in cases {
        // Reset DMAC state cleanly before each case (ungate + read-back barrier, read CHCR0 & DMAOR so TE/AE clear, zero CHCR0 & DMAOR)
        a.mov_l_lit(0, !0x0020_0000u32);
        a.and_reg(8, 0);
        a.mov_l_store(0, 13);
        a.mov_l_load(13, 0); // SH-4A MSTPCR0 read-back barrier before touching DMAC
        a.mov_l_load_disp(11, 3, 0);
        a.mov_w_load(12, 0);
        a.mov_imm(0, 0);
        a.mov_l_store_disp(0, 11, 3);
        a.mov_w_store(0, 12);

        // Seed src (scratch+0x100..0x200) and zero dst (scratch+0x200..0x300)
        a.mov_l_lit(2, 0x100);
        a.add_reg(10, 2);
        a.mov_l_lit(3, 0x1122_3344);
        a.mov_l_lit(5, 0x0305_0709);
        a.mov_imm(7, 64);
        let lp_src = a.uid("dmac_src");
        a.label(&lp_src);
        a.mov_l_store(3, 2);
        a.add_reg(5, 3);
        a.add_imm(2, 4);
        a.dt(7);
        a.bf(&lp_src);

        a.mov_l_lit(2, 0x200);
        a.add_reg(10, 2);
        a.mov_imm(0, 0);
        a.mov_imm(7, 64);
        let lp_dst = a.uid("dmac_dst");
        a.label(&lp_dst);
        a.mov_l_store(0, 2);
        a.add_imm(2, 4);
        a.dt(7);
        a.bf(&lp_dst);
        a.maybe_flush_lits();

        for op in &case.ops {
            match *op {
                SilDmacOp::SetGated(g) => {
                    if g {
                        a.mov_l_lit(0, 0x0020_0000);
                        a.or_reg(8, 0);
                    } else {
                        a.mov_l_lit(0, !0x0020_0000u32);
                        a.and_reg(8, 0);
                    }
                    a.mov_l_store(0, 13);
                }
                SilDmacOp::WriteDmaor { dme } => {
                    a.mov_imm(0, if dme { 1 } else { 0 });
                    a.mov_w_store(0, 12);
                    if dme {
                        a.mov_imm(0, 48);
                        let w = a.uid("dw");
                        a.label(&w);
                        a.dt(0);
                        a.bf(&w);
                    }
                }
                SilDmacOp::ConfigArm {
                    from_xram,
                    src_off,
                    dst_off,
                    count,
                    ts,
                    sm,
                    dm,
                    de,
                } => {
                    if from_xram {
                        a.mov_l_lit(0, 0xE500_7000 + ((src_off - 0x100) as u32));
                    } else {
                        a.mov_l_lit(0, src_off as u32);
                        a.add_reg(9, 0);
                    }
                    a.mov_l_store_disp(0, 11, 0); // SAR0
                    a.mov_l_lit(0, dst_off as u32);
                    a.add_reg(9, 0);
                    a.mov_l_store_disp(0, 11, 1); // DAR0
                    a.mov_imm(0, count as i8);
                    a.mov_l_store_disp(0, 11, 2); // TCR0
                    let chcr = ((dm as u32) << 14)
                        | ((sm as u32) << 12)
                        | (4 << 8)
                        | ((((ts >> 2) & 1) as u32) << 20)
                        | (((ts & 3) as u32) << 3)
                        | if de { 1 } else { 0 };
                    a.mov_l_lit(0, chcr);
                    a.mov_l_store_disp(0, 11, 3); // CHCR0
                    if de {
                        a.mov_imm(0, 48);
                        let w = a.uid("dw");
                        a.label(&w);
                        a.dt(0);
                        a.bf(&w);
                    }
                }
                SilDmacOp::ReadChcr => {
                    a.mov_l_load_disp(11, 3, 0);
                }
                SilDmacOp::ClearChcr => {
                    a.mov_imm(0, 0);
                    a.mov_l_store_disp(0, 11, 3);
                }
            }
            a.maybe_flush_lits();
        }

        // Record 8 words: [CHCR0 & 3, TCR0, SAR0_rel, DAR0_rel, dst_hash, dst[0x240], dst[0x260], dst[0x280]]
        // Un-gate first only AFTER reading live CHCR0/TCR0? Actually record live gated/ungated CHCR0 & TCR0 first!
        a.mov_l_load_disp(11, 3, 0);
        a.mov_imm(5, 3);
        a.and_reg(5, 0);
        a.mov_l_store_disp(0, 14, 0);

        a.mov_l_load_disp(11, 2, 0);
        a.mov_l_store_disp(0, 14, 1);

        // Compute FNV-1a-like hash over all 64 words of dst (scratch+0x200..0x300)
        a.mov_l_lit(2, 0x200);
        a.add_reg(10, 2);
        a.mov_l_lit(3, 0x811C_9DC5);
        a.mov_imm(7, 64);
        let lp_h = a.uid("dh");
        a.label(&lp_h);
        a.mov_l_load_postinc(2, 0);
        a.emit(0x230A); // xor r0, r3
        a.add_imm(3, 17);
        a.emit(0x4304); // rotl r3 (rotate, not shift, so all 64 words contribute!)
        a.dt(7);
        a.bf(&lp_h);
        a.mov_l_store_disp(3, 14, 2);

        // Also store DMAOR & dst words at 0x240, 0x250, 0x260, 0x270
        a.mov_w_load(12, 0);
        a.extu_w(0, 0);
        a.mov_l_store_disp(0, 14, 3);
        a.mov_l_lit(2, 0x240);
        a.add_reg(10, 2);
        for w in 0..4u16 {
            a.mov_l_load_disp(2, w * 4, 0);
            a.mov_l_store_disp(0, 14, 4 + w);
        }
        a.add_imm(14, 32);
        a.maybe_flush_lits();
    }

    // Restore XRAM, DMAC CH0, DMAOR, MSTPCR0 cleanly
    a.mov_l_lit(0, !0x0020_0000u32);
    a.and_reg(8, 0);
    a.mov_l_store(0, 13);
    a.mov_l_load_disp(11, 3, 0);
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 11, 3);
    for i in 0..4u16 {
        a.mov_l_load_disp(10, 1 + i, 0);
        a.mov_l_store_disp(0, 11, i);
    }
    a.mov_l_load_disp(10, 0, 0);
    a.mov_w_store(0, 12);
    a.mov_l_store(8, 13);

    a.mov_l_lit(2, 0xE500_7000);
    a.mov_l_lit(3, 0x400);
    a.add_reg(10, 3);
    a.mov_imm(5, 64);
    a.label("rest_xram");
    a.mov_l_load_postinc(3, 0);
    a.mov_l_store(0, 2);
    a.add_imm(2, 4);
    a.dt(5);
    a.bf("rest_xram");

    for r in (8..=14).rev() {
        a.mov_l_load_postinc(15, r);
    }
    a.lds_l_pr_pop(15);
    a.mov_imm(0, 0);
    a.rts();
    a.nop();
    a.finish(0)
}

fn run_fuzz_dmac(batches: usize, seed: u64, emu_only: bool) {
    const CASES_PER_BATCH: usize = 8;
    let mut rng = Rng::new(seed);
    let mut client = if emu_only {
        None
    } else {
        Some(UsbRpcClient::open().unwrap_or_else(|e| {
            eprintln!("USB Error: {e}");
            process::exit(1);
        }))
    };

    let mut total_cases = 0usize;
    let mut total_diffs = 0usize;
    const WORD_NAMES: [&str; 8] = [
        "CHCR_TEDE",
        "TCR0",
        "DST_HASH",
        "DMAOR",
        "DST_240",
        "DST_250",
        "DST_260",
        "DST_270",
    ];

    for b in 0..batches {
        let cases: Vec<SilDmacCase> = (0..CASES_PER_BATCH)
            .map(|_| gen_sil_dmac_case(&mut rng))
            .collect();
        let code = build_sil_dmac_batch(&cases);
        assert!(
            code.len() as u32 <= MAX_PAYLOAD - 16,
            "DMAC batch code {} > MAX_PAYLOAD",
            code.len()
        );
        let out_len = (CASES_PER_BATCH * 8 * 4) as u32;
        let (emu_out, emu_fault) =
            exec_in_emu(EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED, out_len, &code);
        assert!(
            emu_fault.is_none(),
            "DMAC fuzz batch {b} faulted in emulator: {emu_fault:X?}"
        );
        total_cases += cases.len();

        if let Some(c) = &mut client {
            let resp = c
                .exec(EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED, out_len, &code)
                .unwrap_or_else(|e| panic!("USB EXEC DMAC batch {b} failed: {e}"));
            if resp.status == STATUS_EXEC_EXCEPTION {
                let expevt = u32::from_be_bytes(resp.payload[0..4].try_into().unwrap());
                let tea = u32::from_be_bytes(resp.payload[4..8].try_into().unwrap());
                let spc = u32::from_be_bytes(resp.payload[8..12].try_into().unwrap());
                panic!(
                    "DMAC fuzz batch {b} SILICON EXCEPTION: EXPEVT=0x{expevt:X} TEA=0x{tea:08X} SPC=0x{spc:08X}"
                );
            }
            assert_eq!(resp.status, STATUS_OK);
            let real_out: Vec<u32> = resp
                .payload
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&ch| u32::from_be_bytes(ch))
                .collect();

            for (ci, case) in cases.iter().enumerate() {
                let base = ci * 8;
                if (0..8).any(|w| real_out[base + w] != emu_out[base + w]) {
                    total_diffs += 1;
                    if total_diffs <= 10 {
                        println!("DMAC DIFF batch={b} case={ci} ops={:?}", case.ops);
                        for w in 0..8 {
                            if real_out[base + w] != emu_out[base + w] {
                                println!(
                                    "    {:<10} real=0x{:08X}  emu=0x{:08X}",
                                    WORD_NAMES[w],
                                    real_out[base + w],
                                    emu_out[base + w]
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    println!(
        "DMAC stateful fuzz summary: {batches} batches, {total_cases} cases, {total_diffs} diffs"
    );
}

// ---- Silicon-Backed O-Cache + MMU (P0 Copy-Back / Write-Through, P1, P2) Fuzzer ----

#[derive(Clone, Copy, Debug)]
enum SilCacheSpace {
    P0,
    P1,
    P2,
}

#[derive(Clone, Debug)]
enum SilCacheOp {
    Write32 {
        space: SilCacheSpace,
        line: u8,
        word: u8,
        val: u32,
    },
    Write8 {
        space: SilCacheSpace,
        line: u8,
        byte: u8,
        val: u8,
    },
    Read32 {
        space: SilCacheSpace,
        line: u8,
        word: u8,
    },
    Ocbi {
        space: SilCacheSpace,
        line: u8,
    },
    Ocbp {
        space: SilCacheSpace,
        line: u8,
    },
    Ocbwb {
        space: SilCacheSpace,
        line: u8,
    },
}

#[derive(Clone, Debug)]
struct SilCacheCase {
    p0_wt: bool, // PTEL.WT for UTLB[62] mapping
    ops: Vec<SilCacheOp>,
}

fn gen_sil_cache_case(rng: &mut Rng) -> SilCacheCase {
    let p0_wt = rng.next_usize(2) == 1;
    let mut ops = Vec::with_capacity(12);
    for _ in 0..12 {
        let space = match rng.next_usize(3) {
            0 => SilCacheSpace::P0,
            1 => SilCacheSpace::P1,
            _ => SilCacheSpace::P2,
        };
        let line = rng.next_usize(4) as u8;
        let op = match rng.next_usize(10) {
            0..=2 => SilCacheOp::Write32 {
                space,
                line,
                word: rng.next_usize(4) as u8,
                val: rng.next_u32(),
            },
            3..=4 => SilCacheOp::Write8 {
                space,
                line,
                byte: rng.next_usize(16) as u8,
                val: rng.next_u32() as u8,
            },
            5..=6 => SilCacheOp::Read32 {
                space,
                line,
                word: rng.next_usize(4) as u8,
            },
            7 => SilCacheOp::Ocbi { space, line },
            8 => SilCacheOp::Ocbp { space, line },
            _ => SilCacheOp::Ocbwb { space, line },
        };
        ops.push(op);
    }
    SilCacheCase { p0_wt, ops }
}

fn build_sil_cache_batch(cases: &[SilCacheCase]) -> Vec<u8> {
    let mut a = Asm::new();
    a.sts_l_pr_push(15);
    for r in 8..=14 {
        a.mov_l_push(r, 15);
    }

    // r14 = P2 out_buf, r10 = P2 scratch_buf, r11 = CCN base (0xFF00_0000)
    a.mov_l_lit(0, 0x2000_0000);
    a.mov_reg(4, 14);
    a.or_reg(0, 14);
    a.mov_reg(6, 10);
    a.or_reg(0, 10);
    a.mov_l_lit(11, 0xFF00_0000);

    // Save PTEH, PTEL, MMUCR, UTLB[62] addr/data at scratch+0x00..0x14
    a.mov_l_load_disp(11, 0, 0);
    a.mov_l_store_disp(0, 10, 0); // PTEH
    a.mov_l_load_disp(11, 1, 0);
    a.mov_l_store_disp(0, 10, 1); // PTEL
    a.mov_l_load_disp(11, 4, 0);
    a.mov_l_store_disp(0, 10, 2); // MMUCR
    a.mov_l_lit(1, 0xF600_3E00);
    a.mov_l_load(1, 0);
    a.mov_l_store_disp(0, 10, 3); // UTLB[62] addr
    a.mov_l_lit(1, 0xF700_3E00);
    a.mov_l_load(1, 0);
    a.mov_l_store_disp(0, 10, 4); // UTLB[62] data

    // Choose a 128B-aligned block inside scratch+0x200..0x700 that does NOT cross a 4KiB page boundary:
    // r8 = P2 block base (128B aligned), r9 = P1 block base, r12 = P0 vaddr (0x0200_0000 | (r8 & 0xFFF))
    a.mov_l_lit(8, 0x300);
    a.add_reg(10, 8);
    a.mov_l_lit(0, !0x7Fu32);
    a.and_reg(0, 8); // r8 = 128B-aligned P2 addr (never crosses 4KiB!)
    a.mov_l_lit(0, !0x2000_0000u32);
    a.mov_reg(8, 9);
    a.and_reg(0, 9); // r9 = P1 addr (0x88xx_xxxx)
    a.mov_l_lit(0, 0x0000_0FFF);
    a.mov_reg(8, 12);
    a.and_reg(0, 12);
    a.mov_l_lit(0, 0x0200_0000);
    a.or_reg(0, 12); // r12 = P0 vaddr

    // r13 = PPN = r8 & 0x1FFF_F000
    a.mov_l_lit(0, 0x1FFF_F000);
    a.mov_reg(8, 13);
    a.and_reg(0, 13);

    // Enable MMU (AT=1, SV=0), ASID=0x55
    a.mov_l_lit(0, 0x0000_0055);
    a.mov_l_store_disp(0, 11, 0); // PTEH
    a.mov_l_load_disp(11, 4, 0);
    a.mov_l_lit(1, !0x0000_0104u32);
    a.and_reg(1, 0);
    a.mov_imm(1, 1);
    a.or_reg(1, 0);
    a.mov_l_store_disp(0, 11, 4); // MMUCR.AT = 1
    // Write UTLB[62] addr: VPN=0x0200_0000, V=1, D=1, ASID=0x55
    a.mov_l_lit(1, 0xF600_3E00);
    a.mov_l_lit(0, 0x0200_0355);
    a.mov_l_store(0, 1);
    a.maybe_flush_lits();

    for case in cases {
        // Set UTLB[62] data: PPN | V=1(0x100) | SZ=1 4K(0x10) | PR=3(0x60) | C=1(0x08) | D=1(0x04) | SH=1(0x02) | WT
        let ptel_flags: u32 = if case.p0_wt { 0x017F } else { 0x017E };
        a.mov_l_lit(1, 0xF700_3E00);
        a.mov_l_lit(0, ptel_flags);
        a.or_reg(13, 0);
        a.mov_l_store(0, 1);

        // Invalidate all 4 lines in O-cache and seed RAM cleanly via P2
        for l in 0..4u32 {
            a.mov_reg(9, 1);
            if l > 0 {
                a.add_imm(1, (l * 32) as i8);
            }
            a.emit(0x0193); // ocbi @r1
        }
        a.mov_reg(8, 2);
        a.mov_l_lit(3, 0x1020_3040);
        a.mov_l_lit(5, 0x0103_0507);
        a.mov_imm(7, 32);
        let lp_seed = a.uid("cs");
        a.label(&lp_seed);
        a.mov_l_store(3, 2);
        a.add_reg(5, 3);
        a.add_imm(2, 4);
        a.dt(7);
        a.bf(&lp_seed);

        // r7 = rolling read digest
        a.mov_l_lit(7, 0x5A5A_A5A5);
        a.maybe_flush_lits();

        for op in &case.ops {
            let space_reg = |sp: SilCacheSpace| -> u16 {
                match sp {
                    SilCacheSpace::P0 => 12,
                    SilCacheSpace::P1 => 9,
                    SilCacheSpace::P2 => 8,
                }
            };
            match *op {
                SilCacheOp::Write32 {
                    space,
                    line,
                    word,
                    val,
                } => {
                    let off = (line as i8) * 32 + (word as i8) * 4;
                    a.mov_reg(space_reg(space), 1);
                    if off != 0 {
                        a.add_imm(1, off);
                    }
                    a.mov_l_lit(0, val);
                    a.mov_l_store(0, 1);
                }
                SilCacheOp::Write8 {
                    space,
                    line,
                    byte,
                    val,
                } => {
                    let off = (line as i8) * 32 + (byte as i8);
                    a.mov_reg(space_reg(space), 1);
                    if off != 0 {
                        a.add_imm(1, off);
                    }
                    a.mov_imm(0, val as i8);
                    a.mov_b_store(0, 1);
                }
                SilCacheOp::Read32 { space, line, word } => {
                    let off = (line as i8) * 32 + (word as i8) * 4;
                    a.mov_reg(space_reg(space), 1);
                    if off != 0 {
                        a.add_imm(1, off);
                    }
                    a.mov_l_load(1, 0);
                    a.emit(0x270A); // xor r0, r7
                    a.add_imm(7, 13);
                    a.shll(7);
                }
                SilCacheOp::Ocbi { space, line } => {
                    let off = (line as i8) * 32;
                    a.mov_reg(space_reg(space), 1);
                    if off != 0 {
                        a.add_imm(1, off);
                    }
                    a.emit(0x0193); // ocbi @r1
                }
                SilCacheOp::Ocbp { space, line } => {
                    let off = (line as i8) * 32;
                    a.mov_reg(space_reg(space), 1);
                    if off != 0 {
                        a.add_imm(1, off);
                    }
                    a.ocbp(1);
                }
                SilCacheOp::Ocbwb { space, line } => {
                    let off = (line as i8) * 32;
                    a.mov_reg(space_reg(space), 1);
                    if off != 0 {
                        a.add_imm(1, off);
                    }
                    a.emit(0x01B3); // ocbwb @r1
                }
            }
            a.maybe_flush_lits();
        }

        // Record 6 words:
        // [0] = rolling read digest (r7)
        // [1] = P2 RAM hash BEFORE OCBP (checks copy-back vs write-through!)
        // [2..6] = P2 RAM first word of each of the 4 lines AFTER OCBP (checks dirty writeback!)
        a.mov_l_store_disp(7, 14, 0);

        a.mov_reg(8, 2);
        a.mov_l_lit(3, 0x811C_9DC5);
        a.mov_imm(5, 32);
        let lp_pre = a.uid("cpre");
        a.label(&lp_pre);
        a.mov_l_load_postinc(2, 0);
        a.emit(0x230A); // xor r0, r3
        a.add_imm(3, 7);
        a.shll(3);
        a.dt(5);
        a.bf(&lp_pre);
        a.mov_l_store_disp(3, 14, 1);

        // OCBP all 4 lines via P1, then hash/record post-flush P2 RAM
        for l in 0..4u32 {
            a.mov_reg(9, 1);
            if l > 0 {
                a.add_imm(1, (l * 32) as i8);
            }
            a.ocbp(1);
        }
        for l in 0..4u16 {
            a.mov_l_load_disp(8, l * 8, 0);
            a.mov_l_store_disp(0, 14, 2 + l);
        }
        a.add_imm(14, 24);
        a.maybe_flush_lits();
    }

    // Restore UTLB[62], PTEH, PTEL, MMUCR cleanly
    a.mov_l_lit(1, 0xF600_3E00);
    a.mov_l_load_disp(10, 3, 0);
    a.mov_l_store(0, 1);
    a.mov_l_lit(1, 0xF700_3E00);
    a.mov_l_load_disp(10, 4, 0);
    a.mov_l_store(0, 1);
    a.mov_l_load_disp(10, 0, 0);
    a.mov_l_store_disp(0, 11, 0);
    a.mov_l_load_disp(10, 1, 0);
    a.mov_l_store_disp(0, 11, 1);
    a.mov_l_load_disp(10, 2, 0);
    a.mov_l_store_disp(0, 11, 4);

    for r in (8..=14).rev() {
        a.mov_l_load_postinc(15, r);
    }
    a.lds_l_pr_pop(15);
    a.mov_imm(0, 0);
    a.rts();
    a.nop();
    a.finish(0)
}

fn run_fuzz_cache(batches: usize, seed: u64, emu_only: bool) {
    const CASES_PER_BATCH: usize = 8;
    let mut rng = Rng::new(seed);
    let mut client = if emu_only {
        None
    } else {
        Some(UsbRpcClient::open().unwrap_or_else(|e| {
            eprintln!("USB Error: {e}");
            process::exit(1);
        }))
    };

    let mut total_cases = 0usize;
    let mut total_diffs = 0usize;
    const WORD_NAMES: [&str; 6] = [
        "READ_HASH",
        "PRE_P2_HASH",
        "POST_L0",
        "POST_L1",
        "POST_L2",
        "POST_L3",
    ];

    for b in 0..batches {
        let cases: Vec<SilCacheCase> = (0..CASES_PER_BATCH)
            .map(|_| gen_sil_cache_case(&mut rng))
            .collect();
        let code = build_sil_cache_batch(&cases);
        assert!(
            code.len() as u32 <= MAX_PAYLOAD - 16,
            "Cache batch code {} > MAX_PAYLOAD",
            code.len()
        );
        let out_len = (CASES_PER_BATCH * 6 * 4) as u32;
        let (emu_out, emu_fault) =
            exec_in_emu(EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED, out_len, &code);
        assert!(
            emu_fault.is_none(),
            "Cache fuzz batch {b} faulted in emulator: {emu_fault:X?}"
        );
        total_cases += cases.len();

        if let Some(c) = &mut client {
            let resp = c
                .exec(EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED, out_len, &code)
                .unwrap_or_else(|e| panic!("USB EXEC Cache batch {b} failed: {e}"));
            if resp.status == STATUS_EXEC_EXCEPTION {
                let expevt = u32::from_be_bytes(resp.payload[0..4].try_into().unwrap());
                let tea = u32::from_be_bytes(resp.payload[4..8].try_into().unwrap());
                let spc = u32::from_be_bytes(resp.payload[8..12].try_into().unwrap());
                panic!(
                    "Cache fuzz batch {b} SILICON EXCEPTION: EXPEVT=0x{expevt:X} TEA=0x{tea:08X} SPC=0x{spc:08X}"
                );
            }
            assert_eq!(resp.status, STATUS_OK);
            let real_out: Vec<u32> = resp
                .payload
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&ch| u32::from_be_bytes(ch))
                .collect();

            for (ci, case) in cases.iter().enumerate() {
                let base = ci * 6;
                if (0..6).any(|w| real_out[base + w] != emu_out[base + w]) {
                    total_diffs += 1;
                    if total_diffs <= 10 {
                        println!(
                            "CACHE DIFF batch={b} case={ci} p0_wt={} ops={:?}",
                            case.p0_wt, case.ops
                        );
                        for w in 0..6 {
                            if real_out[base + w] != emu_out[base + w] {
                                println!(
                                    "    {:<12} real=0x{:08X}  emu=0x{:08X}",
                                    WORD_NAMES[w],
                                    real_out[base + w],
                                    emu_out[base + w]
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    println!(
        "Cache stateful fuzz summary: {batches} batches, {total_cases} cases, {total_diffs} diffs"
    );
}

// ---- Silicon-Backed CPU Control-Flow / Repeat-Loop / MOVLI-MOVCO / Exception Fuzzer ----

#[derive(Clone, Debug)]
enum SilCtrlCase {
    /// Repeat loop with `count`, `pad_nops` (0..=3 after SETRC), `body_len` (1..=3).
    RepeatLoop {
        count: u8,
        pad_nops: u8,
        body_len: u8,
    },
    /// MOVLI.L followed by an intervening action (0=nop, 1=read same, 2=write other, 3=write same, 4=synco, 5=trapa, 6=bra), then MOVCO.L.
    MovliMovco { mid_kind: u8 },
    /// Delayed branch (0=BRA, 1=BSR, 2=BT/S, 3=BF/S, 4=JMP, 5=JSR) + slot op (normal or slot-illegal or unaligned fault).
    DelaySlotExc { branch_kind: u8, slot_kind: u8 },
    /// RTE delay slot (reading SR via STC SR, R2) + flipping RB.
    RteDelaySlot { flip_rb: bool, slot_fault: bool },
}

fn gen_sil_ctrl_case(rng: &mut Rng) -> SilCtrlCase {
    match rng.next_usize(4) {
        0 => SilCtrlCase::RepeatLoop {
            count: rng.next_usize(6) as u8,
            pad_nops: rng.next_usize(4) as u8,
            body_len: 1 + (rng.next_usize(3) as u8),
        },
        1 => SilCtrlCase::MovliMovco {
            mid_kind: rng.next_usize(7) as u8,
        },
        2 => SilCtrlCase::DelaySlotExc {
            branch_kind: rng.next_usize(6) as u8,
            slot_kind: rng.next_usize(7) as u8,
        },
        _ => SilCtrlCase::RteDelaySlot {
            flip_rb: rng.next_usize(2) == 1,
            slot_fault: rng.next_usize(2) == 1,
        },
    }
}

fn build_sil_ctrl_batch(cases: &[SilCtrlCase]) -> Vec<u8> {
    // Tiny P2 exception handler copied to scratch+0x100 (VBR_CTRL + 0x100):
    // Reads VBR -> r0, stores [EXPEVT, SPC, TRA, SSR] at VBR+0x04..0x14, loads RESUME_PC (VBR+0x00) & CLEAN_SR (VBR+0x14), RTE!
    let exc_handler = {
        let mut h = Asm::new();
        h.stc_vbr(0);
        h.mov_l_lit(1, 0xFF00_0024); // EXPEVT
        h.mov_l_load(1, 2);
        h.mov_l_store_disp(2, 0, 1); // [0x04] = EXPEVT
        h.stc_spc(2);
        h.mov_l_store_disp(2, 0, 2); // [0x08] = SPC
        h.mov_l_lit(1, 0xFF00_0020); // TRA
        h.mov_l_load(1, 2);
        h.mov_l_store_disp(2, 0, 3); // [0x0C] = TRA
        h.stc_ssr(2);
        h.mov_l_store_disp(2, 0, 4); // [0x10] = SSR
        h.mov_l_load_disp(0, 0, 2); // [0x00] = RESUME_PC
        h.ldc_spc(2);
        h.mov_l_load_disp(0, 5, 2); // [0x14] = CLEAN_SR
        h.ldc_ssr(2);
        h.rte();
        h.nop();
        let mut b = h.finish(0);
        while !b.len().is_multiple_of(4) {
            b.push(0);
        }
        b
    };

    let mut a = Asm::new();
    a.sts_l_pr_push(15);
    for r in 8..=14 {
        a.mov_l_push(r, 15);
    }

    // r14 = P2 out_buf, r10 = P2 scratch_buf (also VBR_CTRL!), r12 = saved VBR, r13 = saved SR
    a.mov_l_lit(0, 0x2000_0000);
    a.mov_reg(4, 14);
    a.or_reg(0, 14);
    a.mov_reg(6, 10);
    a.or_reg(0, 10);
    a.stc_vbr(12);
    a.stc_sr(13);

    // r8 = CLEAN_SR (MD=1, RB=0, BL=0, IMASK=15, DSP=0)
    a.mov_l_lit(8, 0x4000_00F0);
    a.mov_l_store_disp(8, 10, 5); // [0x14] = CLEAN_SR
    a.ldc_sr(8);

    // Copy exc_handler to VBR_CTRL + 0x100
    a.mov_l_lit(1, 0x100);
    a.add_reg(10, 1);
    for &ch in exc_handler.as_chunks::<4>().0 {
        a.mov_l_lit(0, u32::from_be_bytes(ch));
        a.mov_l_store(0, 1);
        a.add_imm(1, 4);
        a.maybe_flush_lits();
    }
    // Put RTE; NOP at VBR_CTRL + 0x600 just in case
    a.mov_l_lit(1, 0x600);
    a.add_reg(10, 1);
    a.mov_l_lit(0, 0x002B_0009);
    a.mov_l_store(0, 1);
    a.ldc_vbr(10);
    a.maybe_flush_lits();

    for case in cases {
        // Clear exception record [0x04..0x14]
        a.mov_imm(0, 0);
        for slot in 1..=4u16 {
            a.mov_l_store_disp(0, 10, slot);
        }

        match *case {
            SilCtrlCase::RepeatLoop {
                count,
                pad_nops,
                body_len,
            } => {
                // Enable SR.DSP=1 for SH4AL-DSP repeat loop instructions (LDRS/LDRE/SETRC)
                // and always set a safe RESUME_PC right after the loop in case anything traps!
                a.mov_l_lit(0, 0x4000_10F0); // MD=1, DSP=1, IMASK=15
                a.ldc_sr(0);
                a.mov_imm(1, count as i8);
                a.mov_imm(2, 0);
                let total_bytes = (3 + pad_nops + body_len) * 2;
                a.mov_imm(0, total_bytes as i8);
                a.bsr("ctrl_set_resume_r0");
                a.nop();
                let ldrs_disp = (1 + pad_nops) as u16;
                let ldre_disp = (pad_nops + body_len - 1) as u16;
                a.emit(0x8C00 | ldrs_disp); // LDRS
                a.emit(0x8E00 | ldre_disp); // LDRE
                a.emit(0x4114); // SETRC R1
                for _ in 0..pad_nops {
                    a.nop();
                }
                for _ in 0..body_len {
                    a.add_imm(2, 1);
                }
                // Record [r2 (total adds), SR.RC|RF (sr & 0x0FFF_000C), EXPEVT, 0]
                a.mov_l_store_disp(2, 14, 0);
                a.stc_sr(0);
                a.mov_l_lit(1, 0x0FFF_000C);
                a.and_reg(1, 0);
                a.mov_l_store_disp(0, 14, 1);
                a.mov_l_load_disp(10, 1, 0);
                a.mov_l_store_disp(0, 14, 2);
                a.mov_imm(0, 0);
                a.mov_l_store_disp(0, 14, 3);
                // Clean SR (clear DSP and any leftover RF/RC if pad_nops < 2 left it armed)
                a.ldc_sr(8);
            }
            SilCtrlCase::MovliMovco { mid_kind } => {
                // Target word at scratch+0x200 (P2), other word at scratch+0x204 (P2)
                a.mov_l_lit(2, 0x200);
                a.add_reg(10, 2);
                a.mov_l_lit(0, 0x1111_2222);
                a.mov_l_store(0, 2);
                a.mov_l_lit(3, 0x204);
                a.add_reg(10, 3);
                a.mov_l_lit(0, 0x3333_4444);
                a.mov_l_store(0, 3);

                // MOVLI.L @r2, r0 -> r0 = 0x1111_2222, ll_active = true
                a.emit(0x0263);
                a.add_imm(0, 1); // r0 = 0x1111_2223

                match mid_kind {
                    0 => {
                        a.nop();
                    }
                    1 => {
                        a.mov_l_load(2, 1);
                    } // read same word
                    2 => {
                        a.mov_l_store(0, 3);
                    } // write other word
                    3 => {
                        a.mov_l_lit(1, 0x5555_6666);
                        a.mov_l_store(1, 2);
                    } // write same word
                    4 => {
                        a.synco();
                    }
                    5 => {
                        // TRAPA #7 with resume right after TRAPA
                        let r_lbl = a.uid("ml_tr");
                        a.bsr("ctrl_set_resume_4");
                        a.nop();
                        a.emit(0xC307); // trapa #7
                        a.nop();
                        a.label(&r_lbl);
                    }
                    _ => {
                        let j_lbl = a.uid("ml_br");
                        a.bra(&j_lbl);
                        a.nop();
                        a.label(&j_lbl);
                    }
                }
                // MOVCO.L r0, @r2 -> T=1 if reservation survived
                a.emit(0x0273);
                a.emit(0x0129); // movt r1
                a.mov_l_load(2, 0); // final memory value at @r2
                a.mov_l_store_disp(1, 14, 0); // T bit
                a.mov_l_store_disp(0, 14, 1); // final @r2
                a.mov_l_load_disp(10, 1, 0);
                a.mov_l_store_disp(0, 14, 2); // EXPEVT
                a.mov_l_load_disp(10, 3, 0);
                a.mov_l_store_disp(0, 14, 3); // TRA
            }
            SilCtrlCase::DelaySlotExc {
                branch_kind,
                slot_kind,
            } => {
                // Set up a 4-instruction test block with resume_pc = PR + 8 via ctrl_set_resume_8:
                // r1 = resume_pc, r3 = 0x55, r5 = odd addr (VBR_CTRL + 1)
                a.mov_imm(3, 0x55);
                a.mov_l_lit(5, 0x0001);
                a.add_reg(10, 5);
                if branch_kind == 2 {
                    a.emit(0x0018); // sett
                } else if branch_kind == 3 {
                    a.emit(0x0008); // clrt
                }
                let after = a.uid("ds_after");
                a.bsr("ctrl_set_resume_8");
                a.nop();
                // Now VBR[0x00] = slot_start + 8, r1 = slot_start + 8!
                let branch_op: u16 = match branch_kind {
                    0 => 0xA002, // BRA +4 -> slot_start + 4 + 4 = slot_start + 8
                    1 => 0xB002, // BSR +4
                    2 => 0x8D02, // BT/S +4
                    3 => 0x8F02, // BF/S +4
                    4 => 0x412B, // JMP @r1
                    _ => 0x410B, // JSR @r1
                };
                let slot_op: u16 = match slot_kind {
                    0 => 0x7301, // ADD #1, r3 (valid!)
                    1 => 0x000B, // RTS (slot illegal -> 0x1A0)
                    2 => 0xC301, // TRAPA #1 (slot illegal -> 0x1A0)
                    3 => 0xC701, // MOVA (slot illegal -> 0x1A0)
                    4 => 0xA000, // BRA (slot illegal -> 0x1A0)
                    5 => 0x6252, // MOV.L @r5, r2 (odd address -> Address Error 0x0E0, SPC=branch_pc!)
                    _ => 0x0000, // illegal opcode 0x0000 in delay slot -> 0x1A0!
                };
                a.emit(branch_op);
                a.emit(slot_op);
                a.nop();
                a.nop();
                a.label(&after);

                // Record [EXPEVT, SPC_off (0 if no exc), r3, SSR_low16]
                a.mov_l_load_disp(10, 1, 0); // EXPEVT
                a.mov_l_store_disp(0, 14, 0);
                // If EXPEVT != 0, record SPC - (resume_pc - 8) else 0xFFFF_FFFF
                a.tst_reg(0, 0);
                let no_exc = a.uid("ds_ne");
                let done_exc = a.uid("ds_de");
                a.bt(&no_exc);
                a.mov_l_load_disp(10, 2, 0); // SPC
                a.mov_l_load_disp(10, 0, 1); // resume_pc
                a.add_imm(1, -8);
                a.sub_reg(1, 0);
                a.bra(&done_exc);
                a.nop();
                a.label(&no_exc);
                a.mov_imm(0, -1);
                a.label(&done_exc);
                a.mov_l_store_disp(0, 14, 1);
                a.mov_l_store_disp(3, 14, 2);
                a.mov_l_load_disp(10, 4, 0); // SSR
                a.mov_l_lit(1, 0x0000_00F3);
                a.and_reg(1, 0);
                a.mov_l_store_disp(0, 14, 3);
            }
            SilCtrlCase::RteDelaySlot {
                flip_rb,
                slot_fault,
            } => {
                // Test RTE executing in kernel mode:
                // - Start with RB=0, BL=0 (if slot_fault) or BL=1 (if !slot_fault), SSR = CLEAN_SR | (RB if flip_rb)
                // - In delay slot: either `STC SR, R2` (valid) or `MOV.L @r5, R2` (odd addr -> fault!)
                a.mov_l_lit(5, 0x0001);
                a.add_reg(10, 5); // r5 = odd addr
                a.mov_imm(2, 0);
                let target_ssr = 0x4000_00F0u32 | if flip_rb { 0x2000_0000 } else { 0 };
                a.mov_l_lit(0, target_ssr);
                a.ldc_ssr(0);
                if !slot_fault {
                    // Set BL=1 before RTE (normal kernel exception return)
                    a.mov_l_lit(0, 0x5000_00F0);
                    a.ldc_sr(0);
                }
                a.bsr("ctrl_set_resume_8");
                a.nop();
                a.ldc_spc(1); // exact slot_start + 8!
                a.rte();
                if slot_fault {
                    a.mov_l_load(5, 2); // unaligned MOV.L @r5, r2 -> faults in RTE delay slot!
                } else {
                    a.stc_sr(2); // reads pre-RTE SR (0x5000_00F0) into Bank 0 R2 BEFORE RB flips!
                }
                a.nop();
                a.nop();
                // Read current SR into unbanked r9, then restore CLEAN_SR (RB=0) so we can read Bank 0 R2 cleanly!
                a.stc_sr(9);
                a.ldc_sr(8);
                a.mov_l_store_disp(2, 14, 0); // Bank 0 R2
                a.mov_l_store_disp(9, 14, 1); // SR observed right after RTE
                a.mov_l_load_disp(10, 1, 0);
                a.mov_l_store_disp(0, 14, 2); // EXPEVT
                a.mov_l_load_disp(10, 4, 0);
                a.mov_l_store_disp(0, 14, 3); // SSR
            }
        }
        a.add_imm(14, 16);
        a.maybe_flush_lits();
    }

    // Restore VBR & SR cleanly
    a.ldc_vbr(12);
    a.ldc_sr(13);
    for r in (8..=14).rev() {
        a.mov_l_load_postinc(15, r);
    }
    a.lds_l_pr_pop(15);
    a.mov_imm(0, 0);
    a.rts();
    a.nop();

    // Helper: ctrl_set_resume_r0 -> stores PR+r0 into VBR[0x00], r1 = PR+r0
    a.label("ctrl_set_resume_r0");
    a.sts_pr(1);
    a.add_reg(0, 1);
    a.mov_l_store_disp(1, 10, 0);
    a.rts();
    a.nop();

    // Helper: ctrl_set_resume_4 -> stores PR+4 into VBR[0x00], r1 = PR+4
    a.label("ctrl_set_resume_4");
    a.sts_pr(1);
    a.add_imm(1, 4);
    a.mov_l_store_disp(1, 10, 0);
    a.rts();
    a.nop();

    // Helper: ctrl_set_resume_8 -> stores PR+8 into VBR[0x00], r1 = PR+8
    a.label("ctrl_set_resume_8");
    a.sts_pr(1);
    a.add_imm(1, 8);
    a.mov_l_store_disp(1, 10, 0);
    a.rts();
    a.nop();

    a.finish(0)
}

fn run_fuzz_ctrl(batches: usize, seed: u64, emu_only: bool) {
    const CASES_PER_BATCH: usize = 12;
    let mut rng = Rng::new(seed);
    let mut client = if emu_only {
        None
    } else {
        Some(UsbRpcClient::open().unwrap_or_else(|e| {
            eprintln!("USB Error: {e}");
            process::exit(1);
        }))
    };

    let mut total_cases = 0usize;
    let mut total_diffs = 0usize;

    for b in 0..batches {
        let cases: Vec<SilCtrlCase> = (0..CASES_PER_BATCH)
            .map(|_| gen_sil_ctrl_case(&mut rng))
            .collect();
        let code = build_sil_ctrl_batch(&cases);
        assert!(
            code.len() as u32 <= MAX_PAYLOAD - 16,
            "Ctrl batch code {} > MAX_PAYLOAD",
            code.len()
        );
        let out_len = (CASES_PER_BATCH * 4 * 4) as u32;
        let (emu_out, emu_fault) =
            exec_in_emu(EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED, out_len, &code);
        assert!(
            emu_fault.is_none(),
            "Ctrl fuzz batch {b} faulted in emulator: {emu_fault:X?}"
        );
        total_cases += cases.len();

        if let Some(c) = &mut client {
            let resp = c
                .exec(EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED, out_len, &code)
                .unwrap_or_else(|e| panic!("USB EXEC Ctrl batch {b} failed: {e}"));
            if resp.status == STATUS_EXEC_EXCEPTION {
                let expevt = u32::from_be_bytes(resp.payload[0..4].try_into().unwrap());
                let tea = u32::from_be_bytes(resp.payload[4..8].try_into().unwrap());
                let spc = u32::from_be_bytes(resp.payload[8..12].try_into().unwrap());
                panic!(
                    "Ctrl fuzz batch {b} SILICON EXCEPTION: EXPEVT=0x{expevt:X} TEA=0x{tea:08X} SPC=0x{spc:08X}"
                );
            }
            assert_eq!(resp.status, STATUS_OK);
            let real_out: Vec<u32> = resp
                .payload
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&ch| u32::from_be_bytes(ch))
                .collect();

            for (ci, case) in cases.iter().enumerate() {
                let base = ci * 4;
                if (0..4).any(|w| real_out[base + w] != emu_out[base + w]) {
                    total_diffs += 1;
                    if total_diffs <= 15 {
                        println!("CTRL DIFF batch={b} case={ci} case={case:?}");
                        for w in 0..4 {
                            if real_out[base + w] != emu_out[base + w] {
                                println!(
                                    "    W{w}  real=0x{:08X}  emu=0x{:08X}",
                                    real_out[base + w],
                                    emu_out[base + w]
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    println!(
        "Ctrl stateful fuzz summary: {batches} batches, {total_cases} cases, {total_diffs} diffs"
    );
}

// ---------------------------------------------------------------------------
// CLI entry point
// ---------------------------------------------------------------------------

fn parse_hex(s: &str) -> u32 {
    let s = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    u32::from_str_radix(s, 16).unwrap_or_else(|e| {
        eprintln!("Invalid hex '{s}': {e}");
        process::exit(1);
    })
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        eprintln!(
            "Usage:\n  calc_rpc build <out.g1a>\n  calc_rpc emu-test <rom.bin>\n  calc_rpc ping\n  calc_rpc info\n  calc_rpc peek <hex_addr> [width=4] [count=1]\n  calc_rpc poke <hex_addr> <hex_val> [width=4]\n  calc_rpc selftest\n  calc_rpc quit"
        );
        process::exit(1);
    }

    match args[1].as_str() {
        "build" => {
            let out = args.get(2).map(String::as_str).unwrap_or("roms/RPC.g1a");
            let g1a = build_rpc_g1a();
            fs::write(out, &g1a).unwrap_or_else(|e| panic!("write {out}: {e}"));
            println!("Wrote {} bytes -> {out}", g1a.len());
        }
        "emu-test" => {
            let rom = args
                .get(2)
                .map(String::as_str)
                .unwrap_or("roms/fx9860gii.rom");
            run_emu_test(rom);
        }
        "ping" => {
            let mut c = UsbRpcClient::open().unwrap_or_else(|e| {
                eprintln!("Error: {e}");
                process::exit(1);
            });
            let v = c.ping().unwrap_or_else(|e| {
                eprintln!("Error: {e}");
                process::exit(1);
            });
            println!("PONG (0x{v:08X})");
        }
        "info" => {
            let mut c = UsbRpcClient::open().unwrap_or_else(|e| {
                eprintln!("Error: {e}");
                process::exit(1);
            });
            let info = c.info().unwrap_or_else(|e| {
                eprintln!("Error: {e}");
                process::exit(1);
            });
            println!(
                "RPC v{}  code_buf=0x{:08X}  out_buf=0x{:08X}  scratch=0x{:08X}  sp=0x{:08X}  vbr=0x{:08X}",
                info[0], info[1], info[2], info[3], info[4], info[5]
            );
        }
        "peek" => {
            if args.len() < 3 {
                eprintln!("Usage: calc_rpc peek <hex_addr> [width=4] [count=1]");
                process::exit(1);
            }
            let addr = parse_hex(&args[2]);
            let width: u16 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(4);
            let count: u16 = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(1);
            let mut c = UsbRpcClient::open().unwrap_or_else(|e| {
                eprintln!("Error: {e}");
                process::exit(1);
            });
            let bytes = c.read_mem(addr, width, count).unwrap_or_else(|e| {
                eprintln!("Error: {e}");
                process::exit(1);
            });
            for i in 0..count as usize {
                let a = addr.wrapping_add((i * width as usize) as u32);
                match width {
                    1 => println!("0x{a:08X}: 0x{:02X}", bytes[i]),
                    2 => println!(
                        "0x{a:08X}: 0x{:04X}",
                        u16::from_be_bytes([bytes[i * 2], bytes[i * 2 + 1]])
                    ),
                    4 => println!(
                        "0x{a:08X}: 0x{:08X}",
                        u32::from_be_bytes([
                            bytes[i * 4],
                            bytes[i * 4 + 1],
                            bytes[i * 4 + 2],
                            bytes[i * 4 + 3]
                        ])
                    ),
                    _ => {}
                }
            }
        }
        "poke" => {
            if args.len() < 4 {
                eprintln!("Usage: calc_rpc poke <hex_addr> <hex_val> [width=4]");
                process::exit(1);
            }
            let addr = parse_hex(&args[2]);
            let val = parse_hex(&args[3]);
            let width: u16 = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(4);
            let data: Vec<u8> = match width {
                1 => vec![val as u8],
                2 => (val as u16).to_be_bytes().to_vec(),
                4 => val.to_be_bytes().to_vec(),
                _ => {
                    eprintln!("width must be 1, 2, or 4");
                    process::exit(1);
                }
            };
            let mut c = UsbRpcClient::open().unwrap_or_else(|e| {
                eprintln!("Error: {e}");
                process::exit(1);
            });
            c.write_mem(addr, width, &data).unwrap_or_else(|e| {
                eprintln!("Error: {e}");
                process::exit(1);
            });
            println!("Wrote 0x{val:X} ({width}B) -> 0x{addr:08X}");
        }
        "selftest" => {
            let mut c = UsbRpcClient::open().unwrap_or_else(|e| {
                eprintln!("Error: {e}");
                process::exit(1);
            });
            let pong = c.ping().expect("PING");
            println!("1. PING -> 0x{pong:08X} OK");
            let info = c.info().expect("INFO");
            println!(
                "2. INFO -> v{} code_buf=0x{:08X} out_buf=0x{:08X} scratch=0x{:08X} sp=0x{:08X} vbr=0x{:08X}",
                info[0], info[1], info[2], info[3], info[4], info[5]
            );
            let pvr_bytes = c.read_mem(0xFF00_0030, 4, 1).expect("READ PVR");
            let pvr = u32::from_be_bytes(pvr_bytes.try_into().unwrap());
            println!("3. PEEK PVR (0xFF000030) -> 0x{pvr:08X}");

            let r_exec = c
                .exec(EXEC_FLAG_CATCH_EXC, 8, &build_demo_add_snippet())
                .expect("EXEC add");
            assert_eq!(r_exec.status, STATUS_OK);
            assert_eq!(r_exec.ret_val, 0xCAFE_BABE);
            let w0 = u32::from_be_bytes(r_exec.payload[0..4].try_into().unwrap());
            let w1 = u32::from_be_bytes(r_exec.payload[4..8].try_into().unwrap());
            println!(
                "4. EXEC add -> ret=0x{:08X} out=[0x{w0:08X}, 0x{w1:08X}] OK",
                r_exec.ret_val
            );

            let r_fault = c
                .exec(EXEC_FLAG_CATCH_EXC, 8, &build_demo_fault_snippet())
                .expect("EXEC fault");
            assert_eq!(r_fault.status, STATUS_EXEC_EXCEPTION);
            let expevt = u32::from_be_bytes(r_fault.payload[0..4].try_into().unwrap());
            let spc = u32::from_be_bytes(r_fault.payload[8..12].try_into().unwrap());
            println!(
                "5. EXEC illegal-opcode catch -> EXPEVT=0x{expevt:X} SPC=0x{spc:08X} RECOVERED!"
            );

            let pong2 = c.ping().expect("PING post-fault");
            println!("6. Post-fault PING -> 0x{pong2:08X} OK! Live USB RPC is 100% operational.");
        }
        "quit" => {
            let mut c = UsbRpcClient::open().unwrap_or_else(|e| {
                eprintln!("Error: {e}");
                process::exit(1);
            });
            c.quit().expect("QUIT");
            println!("Sent QUIT to @RPC.");
        }
        "probe" => {
            let suite = args.get(2).map(String::as_str).unwrap_or("cmt-gpio");
            let emu_only = args.iter().any(|a| a == "--emu-only");
            match suite {
                "cmt-gpio" => {
                    let (code, names) = build_probe_cmt_gpio_wdt_scif();
                    run_live_probe(suite, EXEC_FLAG_CATCH_EXC, &code, &names, emu_only);
                }
                "dsp" => {
                    let (code, names) = build_probe_dsp_basic();
                    run_live_probe(suite, EXEC_FLAG_CATCH_EXC, &code, &names, emu_only);
                }
                "dsp-explore" => {
                    let (code, names) = build_probe_dsp_explore();
                    run_live_probe(suite, EXEC_FLAG_CATCH_EXC, &code, &names, emu_only);
                }
                "dsp-enc" => {
                    let (code, names) = build_probe_dsp_enc();
                    run_live_probe(suite, EXEC_FLAG_CATCH_EXC, &code, &names, emu_only);
                }
                "dsp-disabled" => {
                    // Test what EXPEVT is raised when executing 0xF800_B005 with SR.DSP = 0!
                    let mut a = Asm::new();
                    a.emit(0xF800);
                    a.emit(0xB005);
                    a.rts();
                    a.nop();
                    let code = a.finish(0);
                    let names = vec!["DUMMY".to_string()];
                    run_live_probe(suite, EXEC_FLAG_CATCH_EXC, &code, &names, emu_only);
                }
                "cache" => {
                    let (code, names) = build_probe_cache();
                    run_live_probe(
                        suite,
                        EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED,
                        &code,
                        &names,
                        emu_only,
                    );
                }
                "wdt-scif-lcd" => {
                    let (code, names) = build_probe_wdt_scif_lcd();
                    run_live_probe(suite, EXEC_FLAG_CATCH_EXC, &code, &names, emu_only);
                }
                "dsp-ops" => {
                    let (code, names) = build_probe_dsp_ops();
                    run_live_probe(suite, EXEC_FLAG_CATCH_EXC, &code, &names, emu_only);
                }
                "dsp-ops2" => {
                    let (code, names) = build_probe_dsp_ops2();
                    run_live_probe(suite, EXEC_FLAG_CATCH_EXC, &code, &names, emu_only);
                }
                "dsp-dual-mod" => {
                    let (code, names) = build_probe_dsp_dual_mod();
                    run_live_probe(suite, EXEC_FLAG_CATCH_EXC, &code, &names, emu_only);
                }
                "dsp-regs" => {
                    let (code, names) = build_probe_dsp_regs();
                    run_live_probe(suite, EXEC_FLAG_CATCH_EXC, &code, &names, emu_only);
                }
                "dsp-dsr" => {
                    let (code, names) = build_probe_dsp_dsr();
                    run_live_probe(suite, EXEC_FLAG_CATCH_EXC, &code, &names, emu_only);
                }
                "dsp-edge" => {
                    let (code, names) = build_probe_dsp_edge();
                    run_live_probe(suite, EXEC_FLAG_CATCH_EXC, &code, &names, emu_only);
                }
                "mmu-exc" => {
                    let (code, names) = build_probe_mmu_exc();
                    run_live_probe(
                        suite,
                        EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED,
                        &code,
                        &names,
                        emu_only,
                    );
                }
                "dmac-periph" => {
                    let (code, names) = build_probe_dmac_periph();
                    run_live_probe(
                        suite,
                        EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED,
                        &code,
                        &names,
                        emu_only,
                    );
                }
                "silicon-mbt" => {
                    let (code, names) = build_probe_silicon_mbt();
                    run_live_probe(
                        suite,
                        EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED,
                        &code,
                        &names,
                        emu_only,
                    );
                }
                _ => {
                    eprintln!(
                        "Unknown probe suite '{suite}'. Available: cmt-gpio, dsp, dsp-explore, dsp-enc, dsp-disabled, dsp-ops, cache, wdt-scif-lcd"
                    );
                    process::exit(1);
                }
            }
        }
        "fuzz" => {
            let mode = args.get(2).map(String::as_str).unwrap_or("cpu");
            let batches: usize = args
                .get(3)
                .filter(|s| !s.starts_with("--"))
                .and_then(|s| s.parse().ok())
                .unwrap_or(10);
            let seed: u64 = args
                .get(4)
                .filter(|s| !s.starts_with("--"))
                .and_then(|s| s.parse().ok())
                .unwrap_or(1);
            let emu_only = args.iter().any(|a| a == "--emu-only");
            match mode {
                "cpu" => run_fuzz_cpu(batches, seed, emu_only),
                "dsp" => run_fuzz_dsp(batches, seed, emu_only),
                "dmac" => run_fuzz_dmac(batches, seed, emu_only),
                "cache" => run_fuzz_cache(batches, seed, emu_only),
                "ctrl" => run_fuzz_ctrl(batches, seed, emu_only),
                "stateful" => {
                    run_fuzz_dmac(batches, seed, emu_only);
                    run_fuzz_cache(batches, seed, emu_only);
                    run_fuzz_ctrl(batches, seed, emu_only);
                }
                _ => {
                    eprintln!(
                        "Unknown fuzz mode '{mode}'. Available: cpu, dsp, dmac, cache, ctrl, stateful"
                    );
                    process::exit(1);
                }
            }
        }
        other => {
            eprintln!("Unknown command: {other}");
            process::exit(1);
        }
    }
}
