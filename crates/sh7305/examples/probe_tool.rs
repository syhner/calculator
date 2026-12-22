//! SH7305 Hardware Probe `.g1a` builder, in-emulator runner, and real-vs-emulator diff tool.
//!
//! Usage:
//!   cargo run --release -p sh7305 --example probe_tool -- build <out.g1a>
//!   cargo run --release -p sh7305 --example probe_tool -- run <rom.bin> <probe.g1a> <out.bin>
//!   cargo run --release -p sh7305 --example probe_tool -- diff <real_probe.bin> <emu_probe.bin>
//!   cargo run --release -p sh7305 --example probe_tool -- dump <probe.bin>

use std::collections::HashMap;
use std::env;
use std::fs;
use std::process;

use sh7305::Machine;

const PROBE_MAGIC_HI: u32 = 0x5348_3733; // "SH73"
const PROBE_MAGIC_LO: u32 = 0x3035_5052; // "05PR"
const PROBE_VERSION: u32 = 3;
const PROBE_BUF_SIZE: usize = 0x800; // 2048 bytes (512 u32 words)

// Virtual base where Casio OS maps a G1A add-in (header at 0x0030_0000, code at 0x0030_0200).
const G1A_CODE_VADDR: u32 = 0x0030_0200;

// ---- Minimal SH-4A big-endian assembler with automatic literal-pool flushing ----

struct Asm {
    code: Vec<u16>,
    labels: HashMap<String, usize>,
    branch_fixups: Vec<(usize, BranchKind, String)>,
    lit_fixups: Vec<(usize, u32)>,
    pending_lits: Vec<(usize, LitVal)>,
    label_word_fixups: Vec<(usize, String)>,
    next_uid: usize,
}

#[derive(Clone)]
enum LitVal {
    Const(u32),
    Label(String),
}

#[derive(Clone, Copy)]
enum BranchKind {
    Disp8,
    Disp12,
}

impl Asm {
    fn new() -> Self {
        Self {
            code: Vec::new(),
            labels: HashMap::new(),
            branch_fixups: Vec::new(),
            lit_fixups: Vec::new(),
            pending_lits: Vec::new(),
            label_word_fixups: Vec::new(),
            next_uid: 0,
        }
    }

    fn uid(&mut self, prefix: &str) -> String {
        let id = self.next_uid;
        self.next_uid += 1;
        format!("{prefix}_{id}")
    }

    fn pc_off(&self) -> usize {
        self.code.len() * 2
    }

    fn label(&mut self, name: &str) {
        self.labels.insert(name.to_string(), self.pc_off());
    }

    fn emit(&mut self, op: u16) {
        self.code.push(op);
    }

    /// Flushes pending 32-bit literals if the oldest one is nearing the 1020-byte `MOV.L @(disp, PC)` limit.
    fn maybe_flush_lits(&mut self) {
        if let Some(&(first_pos, _)) = self.pending_lits.first()
            && self.pc_off().saturating_sub(first_pos * 2) > 720
        {
            let skip = self.uid("skip_pool");
            self.bra(&skip);
            self.nop();
            self.flush_lits_raw();
            self.label(&skip);
        }
    }

    fn flush_lits_raw(&mut self) {
        if self.pending_lits.is_empty() {
            return;
        }
        if !(self.code.len() * 2).is_multiple_of(4) {
            self.nop();
        }
        let mut unique: Vec<(u32, usize)> = Vec::new();
        let pending = std::mem::take(&mut self.pending_lits);
        for (pos, lit) in pending {
            let lit_off = match lit {
                LitVal::Const(val) => match unique.iter().find(|&&(v, _)| v == val) {
                    Some(&(_, off)) => off,
                    None => {
                        let off = self.pc_off();
                        self.emit((val >> 16) as u16);
                        self.emit(val as u16);
                        unique.push((val, off));
                        off
                    }
                },
                LitVal::Label(name) => {
                    let word_idx = self.code.len();
                    let off = self.pc_off();
                    self.emit(0);
                    self.emit(0);
                    self.label_word_fixups.push((word_idx, name));
                    off
                }
            };
            self.lit_fixups.push((pos, lit_off as u32));
        }
    }

    fn mov_l_lit(&mut self, rn: u16, val: u32) {
        self.maybe_flush_lits();
        let pos = self.code.len();
        self.emit(0xD000 | (rn << 8));
        self.pending_lits.push((pos, LitVal::Const(val)));
    }

    fn mov_l_label(&mut self, rn: u16, label: &str) {
        self.maybe_flush_lits();
        let pos = self.code.len();
        self.emit(0xD000 | (rn << 8));
        self.pending_lits
            .push((pos, LitVal::Label(label.to_string())));
    }

    fn nop(&mut self) {
        self.emit(0x0009);
    }
    fn clrt(&mut self) {
        self.emit(0x0008);
    }
    fn sett(&mut self) {
        self.emit(0x0018);
    }
    fn clrs(&mut self) {
        self.emit(0x0048);
    }
    fn sets(&mut self) {
        self.emit(0x0058);
    }
    fn clrmac(&mut self) {
        self.emit(0x0028);
    }
    fn div0u(&mut self) {
        self.emit(0x0019);
    }
    fn div0s(&mut self, rm: u16, rn: u16) {
        self.emit(0x2007 | (rn << 8) | (rm << 4));
    }
    fn div1(&mut self, rm: u16, rn: u16) {
        self.emit(0x3004 | (rn << 8) | (rm << 4));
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
    fn addc(&mut self, rm: u16, rn: u16) {
        self.emit(0x300E | (rn << 8) | (rm << 4));
    }
    fn addv(&mut self, rm: u16, rn: u16) {
        self.emit(0x300F | (rn << 8) | (rm << 4));
    }
    fn subc(&mut self, rm: u16, rn: u16) {
        self.emit(0x300A | (rn << 8) | (rm << 4));
    }
    fn subv(&mut self, rm: u16, rn: u16) {
        self.emit(0x300B | (rn << 8) | (rm << 4));
    }
    fn negc(&mut self, rm: u16, rn: u16) {
        self.emit(0x600A | (rn << 8) | (rm << 4));
    }
    fn cmp_str(&mut self, rm: u16, rn: u16) {
        self.emit(0x200C | (rn << 8) | (rm << 4));
    }
    fn xtrct(&mut self, rm: u16, rn: u16) {
        self.emit(0x200D | (rn << 8) | (rm << 4));
    }
    fn dmuls_l(&mut self, rm: u16, rn: u16) {
        self.emit(0x300D | (rn << 8) | (rm << 4));
    }
    fn dmulu_l(&mut self, rm: u16, rn: u16) {
        self.emit(0x3005 | (rn << 8) | (rm << 4));
    }
    fn mac_w(&mut self, rm: u16, rn: u16) {
        self.emit(0x400F | (rn << 8) | (rm << 4));
    }
    fn mac_l(&mut self, rm: u16, rn: u16) {
        self.emit(0x000F | (rn << 8) | (rm << 4));
    }
    fn shad(&mut self, rm: u16, rn: u16) {
        self.emit(0x400C | (rn << 8) | (rm << 4));
    }
    fn shld(&mut self, rm: u16, rn: u16) {
        self.emit(0x400D | (rn << 8) | (rm << 4));
    }
    fn rotcl(&mut self, rn: u16) {
        self.emit(0x4024 | (rn << 8));
    }
    fn shll8(&mut self, rn: u16) {
        self.emit(0x4018 | (rn << 8));
    }
    fn dt(&mut self, rn: u16) {
        self.emit(0x4010 | (rn << 8));
    }
    fn movt(&mut self, rn: u16) {
        self.emit(0x0029 | (rn << 8));
    }
    fn stc_sr(&mut self, rn: u16) {
        self.emit(0x0002 | (rn << 8));
    }
    fn sts_mach(&mut self, rn: u16) {
        self.emit(0x000A | (rn << 8));
    }
    fn sts_macl(&mut self, rn: u16) {
        self.emit(0x001A | (rn << 8));
    }
    fn lds_mach(&mut self, rn: u16) {
        self.emit(0x400A | (rn << 8));
    }
    fn lds_macl(&mut self, rn: u16) {
        self.emit(0x401A | (rn << 8));
    }
    fn sts_l_pr_push(&mut self, rn: u16) {
        self.emit(0x4022 | (rn << 8));
    }
    fn mov_l_push(&mut self, rm: u16, rn: u16) {
        self.emit(0x2006 | (rn << 8) | (rm << 4));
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
    fn mov_b_store(&mut self, rm: u16, rn: u16) {
        self.emit(0x2000 | (rn << 8) | (rm << 4));
    }
    fn mov_w_store(&mut self, rm: u16, rn: u16) {
        self.emit(0x2001 | (rn << 8) | (rm << 4));
    }
    fn mov_l_store(&mut self, rm: u16, rn: u16) {
        self.emit(0x2002 | (rn << 8) | (rm << 4));
    }
    fn movua_l(&mut self, rn: u16) {
        self.emit(0x40A9 | (rn << 8));
    }
    fn movua_l_inc(&mut self, rn: u16) {
        self.emit(0x40E9 | (rn << 8));
    }
    fn movli_l(&mut self, rn: u16) {
        self.emit(0x0063 | (rn << 8));
    }
    fn movco_l(&mut self, rn: u16) {
        self.emit(0x0073 | (rn << 8));
    }
    fn extu_b(&mut self, rm: u16, rn: u16) {
        self.emit(0x600C | (rn << 8) | (rm << 4));
    }
    fn extu_w(&mut self, rm: u16, rn: u16) {
        self.emit(0x600D | (rn << 8) | (rm << 4));
    }
    fn and_reg(&mut self, rm: u16, rn: u16) {
        self.emit(0x2009 | (rn << 8) | (rm << 4));
    }
    fn or_reg(&mut self, rm: u16, rn: u16) {
        self.emit(0x200B | (rn << 8) | (rm << 4));
    }
    fn and_imm_r0(&mut self, imm: u8) {
        self.emit(0xC900 | (imm as u16));
    }
    fn or_imm_r0(&mut self, imm: u8) {
        self.emit(0xCB00 | (imm as u16));
    }
    fn sleep(&mut self) {
        self.emit(0x001B);
    }
    fn ldtlb(&mut self) {
        self.emit(0x0038);
    }
    fn ldc_ssr(&mut self, rn: u16) {
        self.emit(0x403E | (rn << 8));
    }
    fn mov_b_store_r0_disp(&mut self, rn: u16, disp4: u16) {
        self.emit(0x8000 | (rn << 4) | (disp4 & 0xF));
    }
    fn mov_w_store_r0_disp(&mut self, rn: u16, disp4: u16) {
        self.emit(0x8100 | (rn << 4) | (disp4 & 0xF));
    }
    fn cmp_eq(&mut self, rm: u16, rn: u16) {
        self.emit(0x3000 | (rn << 8) | (rm << 4));
    }
    fn cmp_hs(&mut self, rm: u16, rn: u16) {
        self.emit(0x3002 | (rn << 8) | (rm << 4));
    }
    fn cmp_pz(&mut self, rn: u16) {
        self.emit(0x4011 | (rn << 8));
    }
    fn tst_reg(&mut self, rm: u16, rn: u16) {
        self.emit(0x2008 | (rn << 8) | (rm << 4));
    }
    fn mul_l(&mut self, rm: u16, rn: u16) {
        self.emit(0x0007 | (rn << 8) | (rm << 4));
    }
    fn muls_w(&mut self, rm: u16, rn: u16) {
        self.emit(0x200F | (rn << 8) | (rm << 4));
    }
    fn mulu_w(&mut self, rm: u16, rn: u16) {
        self.emit(0x200E | (rn << 8) | (rm << 4));
    }
    fn swap_b(&mut self, rm: u16, rn: u16) {
        self.emit(0x6008 | (rn << 8) | (rm << 4));
    }
    fn swap_w(&mut self, rm: u16, rn: u16) {
        self.emit(0x6009 | (rn << 8) | (rm << 4));
    }
    fn rotl(&mut self, rn: u16) {
        self.emit(0x4004 | (rn << 8));
    }
    fn rotr(&mut self, rn: u16) {
        self.emit(0x4005 | (rn << 8));
    }
    fn rotcr(&mut self, rn: u16) {
        self.emit(0x4025 | (rn << 8));
    }
    fn shar(&mut self, rn: u16) {
        self.emit(0x4021 | (rn << 8));
    }
    fn shll2(&mut self, rn: u16) {
        self.emit(0x4008 | (rn << 8));
    }
    fn shll16(&mut self, rn: u16) {
        self.emit(0x4028 | (rn << 8));
    }
    fn shlr16(&mut self, rn: u16) {
        self.emit(0x4029 | (rn << 8));
    }
    fn shlr8(&mut self, rn: u16) {
        self.emit(0x4019 | (rn << 8));
    }
    fn shlr2(&mut self, rn: u16) {
        self.emit(0x4009 | (rn << 8));
    }
    fn tas_b(&mut self, rn: u16) {
        self.emit(0x401B | (rn << 8));
    }
    fn pref(&mut self, rn: u16) {
        self.emit(0x0083 | (rn << 8));
    }
    fn ocbp(&mut self, rn: u16) {
        self.emit(0x00A3 | (rn << 8));
    }
    fn trapa(&mut self, imm: u8) {
        self.emit(0xC300 | (imm as u16));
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
    fn ldc_spc(&mut self, rn: u16) {
        self.emit(0x404E | (rn << 8));
    }
    fn rte(&mut self) {
        self.emit(0x002B);
    }
    fn rts(&mut self) {
        self.emit(0x000B);
    }
    fn jsr(&mut self, rn: u16) {
        self.emit(0x400B | (rn << 8));
    }
    fn mov_l_load_postinc(&mut self, rm: u16, rn: u16) {
        self.emit(0x6006 | (rn << 8) | (rm << 4));
    }
    fn mov_l_load_disp(&mut self, rm: u16, disp4: u16, rn: u16) {
        self.emit(0x5000 | (rn << 8) | (rm << 4) | (disp4 & 0xF));
    }
    fn mov_l_store_disp(&mut self, rm: u16, rn: u16, disp4: u16) {
        self.emit(0x1000 | (rn << 8) | (rm << 4) | (disp4 & 0xF));
    }
    fn mov_l_store_gbr(&mut self, disp8: u8) {
        self.emit(0xC200 | (disp8 as u16));
    }
    fn mov_l_load_gbr(&mut self, disp8: u8) {
        self.emit(0xC600 | (disp8 as u16));
    }
    fn or_b_gbr(&mut self, imm: u8) {
        self.emit(0xCF00 | (imm as u16));
    }
    fn and_b_gbr(&mut self, imm: u8) {
        self.emit(0xCD00 | (imm as u16));
    }
    fn xor_b_gbr(&mut self, imm: u8) {
        self.emit(0xCE00 | (imm as u16));
    }
    fn tst_b_gbr(&mut self, imm: u8) {
        self.emit(0xCC00 | (imm as u16));
    }
    fn jmp(&mut self, rn: u16) {
        self.emit(0x402B | (rn << 8));
    }
    fn bra(&mut self, target: &str) {
        let pos = self.code.len();
        self.emit(0xA000);
        self.branch_fixups
            .push((pos, BranchKind::Disp12, target.to_string()));
    }
    fn bsr(&mut self, target: &str) {
        let pos = self.code.len();
        self.emit(0xB000);
        self.branch_fixups
            .push((pos, BranchKind::Disp12, target.to_string()));
    }
    fn bt(&mut self, target: &str) {
        let pos = self.code.len();
        self.emit(0x8900);
        self.branch_fixups
            .push((pos, BranchKind::Disp8, target.to_string()));
    }
    fn bf(&mut self, target: &str) {
        let pos = self.code.len();
        self.emit(0x8B00);
        self.branch_fixups
            .push((pos, BranchKind::Disp8, target.to_string()));
    }

    fn finish(mut self) -> Vec<u8> {
        self.flush_lits_raw();
        for (pos, kind, name) in self.branch_fixups {
            let pc = pos * 2;
            let target = *self
                .labels
                .get(&name)
                .unwrap_or_else(|| panic!("undefined label: {name}"));
            let disp = ((target as isize) - (pc as isize) - 4) / 2;
            match kind {
                BranchKind::Disp8 => {
                    assert!(
                        (-128..=127).contains(&disp),
                        "Disp8 out of range ({disp}) for {name}"
                    );
                    self.code[pos] |= (disp as i8 as u8) as u16;
                }
                BranchKind::Disp12 => {
                    assert!(
                        (-2048..=2047).contains(&disp),
                        "Disp12 out of range ({disp}) for {name}"
                    );
                    self.code[pos] |= (disp as u16) & 0x0FFF;
                }
            }
        }
        for (pos, lit_off) in self.lit_fixups {
            let pc = pos * 2;
            let disp = (lit_off as usize - ((pc + 4) & !3)) / 4;
            assert!(disp <= 255, "Literal pool out of range: disp={disp}");
            self.code[pos] |= disp as u16;
        }
        for (word_idx, name) in self.label_word_fixups {
            let target = *self
                .labels
                .get(&name)
                .unwrap_or_else(|| panic!("undefined label in literal: {name}"));
            let vaddr = G1A_CODE_VADDR + target as u32;
            self.code[word_idx] = (vaddr >> 16) as u16;
            self.code[word_idx + 1] = vaddr as u16;
        }
        let mut out = Vec::with_capacity(self.code.len() * 2);
        for op in self.code {
            out.extend_from_slice(&op.to_be_bytes());
        }
        out
    }
}

// ---- Single source of truth for probe field names & register list ----

#[derive(Clone, Copy)]
enum RegWidth {
    U8,
    U16,
    U32,
}

const REG_SNAPSHOT: &[(&str, u32, RegWidth)] = &[
    // CCN
    ("CCN_PVR", 0xFF00_0030, RegWidth::U32),
    ("CCN_PRR", 0xFF00_0044, RegWidth::U32),
    ("CCN_CCR", 0xFF00_001C, RegWidth::U32),
    ("CCN_MMUCR", 0xFF00_0010, RegWidth::U32),
    ("CCN_QACR0", 0xFF00_0038, RegWidth::U32),
    ("CCN_QACR1", 0xFF00_003C, RegWidth::U32),
    ("CCN_PASCR", 0xFF00_0070, RegWidth::U32),
    ("CCN_IRMCR", 0xFF00_0078, RegWidth::U32),
    // CPG
    ("CPG_FRQCR", 0xA415_0000, RegWidth::U32),
    ("CPG_FSICLKCR", 0xA415_0008, RegWidth::U32),
    ("CPG_DDCLKCR", 0xA415_0010, RegWidth::U32),
    ("CPG_USBCLKCR", 0xA415_0014, RegWidth::U32),
    ("CPG_STBCR", 0xA415_0020, RegWidth::U32),
    ("CPG_PLLCR", 0xA415_0024, RegWidth::U32),
    ("CPG_PLL2CR", 0xA415_0028, RegWidth::U32),
    ("CPG_MSTPCR0", 0xA415_0030, RegWidth::U32),
    ("CPG_MSTPCR2", 0xA415_0038, RegWidth::U32),
    ("CPG_FLLFRQ", 0xA415_0050, RegWidth::U32),
    ("CPG_LSTATS", 0xA415_0060, RegWidth::U32),
    // BSC
    ("BSC_CMNCR", 0xFEC1_0000, RegWidth::U32),
    ("BSC_CS0BCR", 0xFEC1_0004, RegWidth::U32),
    ("BSC_CS2BCR", 0xFEC1_0008, RegWidth::U32),
    ("BSC_CS4BCR", 0xFEC1_0010, RegWidth::U32),
    ("BSC_CS5ABCR", 0xFEC1_0014, RegWidth::U32),
    ("BSC_CS5BBCR", 0xFEC1_0018, RegWidth::U32),
    ("BSC_CS6ABCR", 0xFEC1_001C, RegWidth::U32),
    ("BSC_CS6BBCR", 0xFEC1_0020, RegWidth::U32),
    ("BSC_CS0WCR", 0xFEC1_0024, RegWidth::U32),
    ("BSC_CS2WCR", 0xFEC1_0028, RegWidth::U32),
    ("BSC_CS4WCR", 0xFEC1_0030, RegWidth::U32),
    ("BSC_CS5AWCR", 0xFEC1_0034, RegWidth::U32),
    ("BSC_CS5BWCR", 0xFEC1_0038, RegWidth::U32),
    ("BSC_CS6AWCR", 0xFEC1_003C, RegWidth::U32),
    ("BSC_CS6BWCR", 0xFEC1_0040, RegWidth::U32),
    ("BSC_SDCR", 0xFEC1_0044, RegWidth::U32),
    // INTC
    ("INTC_IPRA", 0xA408_0000, RegWidth::U16),
    ("INTC_IPRE", 0xA408_0010, RegWidth::U16),
    ("INTC_IPRF", 0xA408_0014, RegWidth::U16),
    ("INTC_IPRG", 0xA408_0018, RegWidth::U16),
    ("INTC_IPRJ", 0xA408_0024, RegWidth::U16),
    ("INTC_IPRK", 0xA408_0028, RegWidth::U16),
    ("INTC_IMR4", 0xA408_0090, RegWidth::U8),
    ("INTC_IMR5", 0xA408_0094, RegWidth::U8),
    ("INTC_IMR10", 0xA408_00A8, RegWidth::U8),
    ("INTC_INTPRI00", 0xA414_0010, RegWidth::U32),
    ("INTC_INTREQ00", 0xA414_0024, RegWidth::U8),
    ("INTC_INTMSK00", 0xA414_0044, RegWidth::U8),
    // KEYSC
    ("KEYSC_KIUCNTREG", 0xA44B_000C, RegWidth::U16),
    ("KEYSC_KIAUTOFIX", 0xA44B_000E, RegWidth::U16),
    ("KEYSC_KIUMODE", 0xA44B_0010, RegWidth::U16),
    ("KEYSC_KIUSTATE", 0xA44B_0012, RegWidth::U16),
    ("KEYSC_KIUINT", 0xA44B_0014, RegWidth::U16),
    ("KEYSC_KIUWSET", 0xA44B_0016, RegWidth::U16),
    ("KEYSC_KIUINTERVAL", 0xA44B_0018, RegWidth::U16),
    ("KEYSC_KOUTPIN", 0xA44B_001A, RegWidth::U16),
    ("KEYSC_KINPIN", 0xA44B_001C, RegWidth::U16),
    // GPIO / PFC
    ("GPIO_PORT_A", 0xA405_0120, RegWidth::U8),
    ("GPIO_PORT_M", 0xA405_0136, RegWidth::U8),
    ("GPIO_PORT_N", 0xA405_0138, RegWidth::U8),
    ("GPIO_PORT_P", 0xA405_013A, RegWidth::U8),
    ("GPIO_0162", 0xA405_0162, RegWidth::U8),
    ("GPIO_01C3", 0xA405_01C3, RegWidth::U8),
    ("GPIO_01C6", 0xA405_01C6, RegWidth::U8),
    ("GPIO_01FA", 0xA405_01FA, RegWidth::U8),
    // ADC / Battery
    ("ADC_0000", 0xA44A_0000, RegWidth::U16),
    ("ADC_0004", 0xA44A_0004, RegWidth::U16),
    ("ADC_0060", 0xA44A_0060, RegWidth::U16),
    ("ADC_0064", 0xA44A_0064, RegWidth::U32),
    ("ADC_0068", 0xA44A_0068, RegWidth::U32),
    ("ADC2_0080", 0xA461_0080, RegWidth::U16),
    ("ADC2_0088", 0xA461_0088, RegWidth::U16),
    // Timers, RTC, LCD status
    ("TMU_TSTR", 0xA449_0004, RegWidth::U8),
    ("TMU0_TCR", 0xA449_0010, RegWidth::U16),
    ("TMU1_TCR", 0xA449_001C, RegWidth::U16),
    ("TMU2_TCR", 0xA449_0028, RegWidth::U16),
    ("ETMU0_TSTR", 0xA44D_0030, RegWidth::U8),
    ("ETMU1_TSTR", 0xA44D_0050, RegWidth::U8),
    ("ETMU2_TSTR", 0xA44D_0070, RegWidth::U8),
    ("ETMU3_TSTR", 0xA44D_0090, RegWidth::U8),
    ("RTC_RCR1", 0xA413_FEDC, RegWidth::U8),
    ("RTC_RCR2", 0xA413_FEDE, RegWidth::U8),
    ("LCD_STATUS", 0xB400_0000, RegWidth::U8),
];

/// Records a field name and emits `mov.l reg, @r12; add #4, r12`.
fn emit_record(a: &mut Asm, names: &mut Vec<String>, name: &str, src_reg: u16) {
    names.push(name.to_string());
    a.mov_l_store(src_reg, 12);
    a.add_imm(12, 4);
}

/// Builds `(g1a_bytes, field_names)` for `PROBE.g1a`.
fn build_probe_g1a() -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new();
    let mut names: Vec<String> = Vec::new();

    // Stack frame layout (size = 0x1200, relative to r14 = sp):
    //   0x000..0x7FF : 2048-byte PROBE.BIN output buffer (512 u32 words)
    //   0x800..0x803 : GetKey out word
    //   0x804..0x807 : Bfile size word (0x0000_0800)
    //   0x808..0x827 : Scratchpad (32 bytes) for MAC/MOVUA/MOVLI/TAS/GBR tests
    //   0x830..0x85F : UTF-16BE path "\\fls0\PROBE.BIN\0" (copied to RAM)
    //   0x860..0x87F : Exception / IRQ output struct (32 bytes)
    //   0x880..0x97F : DMA & Store Queue buffers (256 bytes; 64B-aligned dst + src)
    //   0x980..0xA7F : P2 uncached Store Queue trampoline (256 bytes)
    //   0xB00..0x11FF: Temporary P2 uncached VBR table (+0x100 exc, +0x400 TLB, +0x600 IRQ)
    const FRAME_SIZE: u32 = 0x1200;
    const OFF_KEY: u32 = 0x800;
    const OFF_SIZE: u32 = 0x804;
    const OFF_SCRATCH: u32 = 0x808;
    const OFF_PATH: u32 = 0x830;
    const OFF_EXC_OUT: u32 = 0x860;
    const OFF_DMA_BUF: u32 = 0x880;
    const OFF_SQ_TRAMP: u32 = 0x980;
    const OFF_VBR_BASE: u32 = 0xB00;

    // ---- Entry at 0x0030_0200 ----
    a.sts_l_pr_push(15);
    for r in 8..=14 {
        a.mov_l_push(r, 15);
    }
    a.mov_l_lit(0, FRAME_SIZE);
    a.sub_reg(0, 15);
    a.mov_reg(15, 14); // r14 = frame base
    a.mov_reg(14, 12); // r12 = output cursor inside PROBE.BIN buffer

    // Zero-fill the 2048-byte output buffer (512 u32 words)
    a.mov_reg(14, 1);
    a.mov_l_lit(2, (PROBE_BUF_SIZE / 4) as u32);
    a.mov_imm(0, 0);
    a.label("zero_buf");
    a.mov_l_store(0, 1);
    a.add_imm(1, 4);
    a.dt(2);
    a.bf("zero_buf");

    // Write-back and invalidate D-cache lines covering our P2 scratch/DMA/trampoline/VBR
    // stack region (0x800..FRAME_SIZE) so stale copy-back lines can never alias P2 writes.
    a.mov_l_lit(1, 0x800);
    a.add_reg(14, 1);
    a.mov_l_lit(2, (FRAME_SIZE - 0x800) / 32);
    a.label("ocbp_scratch");
    a.ocbp(1);
    a.add_imm(1, 32);
    a.dt(2);
    a.bf("ocbp_scratch");

    // Header: MAGIC_HI, MAGIC_LO, VERSION, COUNT (placeholder filled at end)
    a.mov_l_lit(0, PROBE_MAGIC_HI);
    emit_record(&mut a, &mut names, "MAGIC_HI", 0);
    a.mov_l_lit(0, PROBE_MAGIC_LO);
    emit_record(&mut a, &mut names, "MAGIC_LO", 0);
    a.mov_l_lit(0, PROBE_VERSION);
    emit_record(&mut a, &mut names, "VERSION", 0);
    a.mov_imm(0, 0);
    emit_record(&mut a, &mut names, "FIELD_COUNT", 0);

    // ---- Section 1: Hardware Register Snapshot ----
    for &(name, addr, width) in REG_SNAPSHOT {
        a.mov_l_lit(1, addr);
        match width {
            RegWidth::U8 => {
                a.mov_b_load(1, 0);
                a.extu_b(0, 0);
            }
            RegWidth::U16 => {
                a.mov_w_load(1, 0);
                a.extu_w(0, 0);
            }
            RegWidth::U32 => {
                a.mov_l_load(1, 0);
            }
        }
        emit_record(&mut a, &mut names, name, 0);
    }

    // ---- Section 2: SH-4A CPU Instruction Edge-Case Vectors ----
    // SHAD edge shifts
    for &(label, val, shift) in &[
        ("CPU_SHAD_NEG_M32", 0x8000_0001u32, (-32i32) as u32),
        ("CPU_SHAD_POS_M32", 0x7FFF_FFFEu32, (-32i32) as u32),
        ("CPU_SHAD_NEG_M1", 0x8000_0001u32, (-1i32) as u32),
        ("CPU_SHAD_NEG_M31", 0x8000_0001u32, (-31i32) as u32),
        ("CPU_SHAD_POS_P31", 0x1234_5678u32, 31u32),
        ("CPU_SHAD_ZERO", 0xA5A5_5A5Au32, 0u32),
    ] {
        a.mov_l_lit(1, val);
        a.mov_l_lit(2, shift);
        a.shad(2, 1);
        emit_record(&mut a, &mut names, label, 1);
    }

    // SHLD edge shifts
    for &(label, val, shift) in &[
        ("CPU_SHLD_M32", 0x8000_0001u32, (-32i32) as u32),
        ("CPU_SHLD_M31", 0x8000_0001u32, (-31i32) as u32),
        ("CPU_SHLD_P1", 0x8000_0001u32, 1u32),
        ("CPU_SHLD_P31", 0x0000_0003u32, 31u32),
    ] {
        a.mov_l_lit(1, val);
        a.mov_l_lit(2, shift);
        a.shld(2, 1);
        emit_record(&mut a, &mut names, label, 1);
    }

    // ADDV / SUBV / ADDC / SUBC / NEGC (result + T bit)
    // ADDV: 0x7FFF_FFFF + 1 -> 0x8000_0000, T=1
    a.mov_l_lit(1, 0x7FFF_FFFF);
    a.mov_imm(2, 1);
    a.addv(2, 1);
    a.movt(3);
    emit_record(&mut a, &mut names, "CPU_ADDV_OVF_RES", 1);
    emit_record(&mut a, &mut names, "CPU_ADDV_OVF_T", 3);

    // SUBV: 0x8000_0000 - 1 -> 0x7FFF_FFFF, T=1
    a.mov_l_lit(1, 0x8000_0000);
    a.mov_imm(2, 1);
    a.subv(2, 1);
    a.movt(3);
    emit_record(&mut a, &mut names, "CPU_SUBV_OVF_RES", 1);
    emit_record(&mut a, &mut names, "CPU_SUBV_OVF_T", 3);

    // ADDC: 0xFFFF_FFFF + 0 + T(1) -> 0, T=1
    a.sett();
    a.mov_imm(1, -1);
    a.mov_imm(2, 0);
    a.addc(2, 1);
    a.movt(3);
    emit_record(&mut a, &mut names, "CPU_ADDC_CARRY_RES", 1);
    emit_record(&mut a, &mut names, "CPU_ADDC_CARRY_T", 3);

    // SUBC: 0 - 0 - T(1) -> 0xFFFF_FFFF, T=1
    a.sett();
    a.mov_imm(1, 0);
    a.mov_imm(2, 0);
    a.subc(2, 1);
    a.movt(3);
    emit_record(&mut a, &mut names, "CPU_SUBC_BORROW_RES", 1);
    emit_record(&mut a, &mut names, "CPU_SUBC_BORROW_T", 3);

    // NEGC(0, T=0) -> 0, T=0; NEGC(0, T=1) -> 0xFFFF_FFFF, T=1
    a.clrt();
    a.mov_imm(2, 0);
    a.negc(2, 1);
    a.movt(3);
    emit_record(&mut a, &mut names, "CPU_NEGC_0_T0_RES", 1);
    emit_record(&mut a, &mut names, "CPU_NEGC_0_T0_T", 3);
    a.sett();
    a.mov_imm(2, 0);
    a.negc(2, 1);
    a.movt(3);
    emit_record(&mut a, &mut names, "CPU_NEGC_0_T1_RES", 1);
    emit_record(&mut a, &mut names, "CPU_NEGC_0_T1_T", 3);

    // CMP/STR & XTRCT
    a.mov_l_lit(1, 0x1234_5678);
    a.mov_l_lit(2, 0x9934_AABB);
    a.cmp_str(2, 1);
    a.movt(3);
    emit_record(&mut a, &mut names, "CPU_CMPSTR_HIT", 3);
    a.mov_l_lit(2, 0x1122_3344);
    a.cmp_str(2, 1);
    a.movt(3);
    emit_record(&mut a, &mut names, "CPU_CMPSTR_MISS", 3);
    a.mov_l_lit(1, 0xAABB_CCDD);
    a.mov_l_lit(2, 0x1122_3344);
    a.xtrct(2, 1);
    emit_record(&mut a, &mut names, "CPU_XTRCT", 1);

    // DIV0U + 32-step unsigned division (unrolled so loop DT cannot clobber T):
    // 0xFFFF_FFFF / 7 = 0x2492_4924 rem 3
    a.mov_imm(1, -1); // dividend = 0xFFFF_FFFF
    a.mov_imm(2, 0); // remainder
    a.mov_imm(3, 7); // divisor
    a.div0u();
    for _ in 0..32 {
        a.rotcl(1);
        a.div1(3, 2);
    }
    a.rotcl(1);
    a.movt(5);
    emit_record(&mut a, &mut names, "CPU_DIV1_QUOT", 1);
    emit_record(&mut a, &mut names, "CPU_DIV1_RAW_REM", 2);
    emit_record(&mut a, &mut names, "CPU_DIV1_T", 5);

    // DIV0S + single DIV1 step: (-100, 7)
    a.mov_l_lit(1, (-100i32) as u32);
    a.mov_imm(2, 7);
    a.div0s(2, 1);
    a.div1(2, 1);
    a.stc_sr(3);
    a.mov_l_lit(4, 0x0000_0303);
    a.and_reg(4, 3);
    emit_record(&mut a, &mut names, "CPU_DIV0S_DIV1_RN", 1);
    emit_record(&mut a, &mut names, "CPU_DIV0S_DIV1_MQST", 3);

    // DMULS.L / DMULU.L
    a.mov_l_lit(1, (-100_000i32) as u32);
    a.mov_l_lit(2, 100_000);
    a.dmuls_l(2, 1);
    a.sts_mach(3);
    a.sts_macl(4);
    emit_record(&mut a, &mut names, "CPU_DMULS_MACH", 3);
    emit_record(&mut a, &mut names, "CPU_DMULS_MACL", 4);

    a.mov_imm(1, -1);
    a.mov_imm(2, -1);
    a.dmulu_l(2, 1);
    a.sts_mach(3);
    a.sts_macl(4);
    emit_record(&mut a, &mut names, "CPU_DMULU_MACH", 3);
    emit_record(&mut a, &mut names, "CPU_DMULU_MACL", 4);

    // Prepare scratchpad at r14 + OFF_SCRATCH for MAC.W, MAC.L, MOVUA.L, MOVLI/MOVCO
    // MAC.W with SR.S = 1 (positive overflow saturation)
    a.mov_l_lit(5, OFF_SCRATCH);
    a.add_reg(14, 5);
    a.mov_l_lit(0, 0x7FFF_7FFF);
    a.mov_l_store(0, 5);
    a.mov_reg(5, 1);
    a.mov_reg(5, 2);
    a.add_imm(2, 2);
    a.mov_imm(0, 0);
    a.lds_mach(0);
    a.mov_l_lit(0, 0x7FFF_0000);
    a.lds_macl(0);
    a.sets();
    a.mac_w(2, 1);
    a.clrs();
    a.sts_mach(3);
    a.sts_macl(4);
    emit_record(&mut a, &mut names, "CPU_MACW_SATP_MACH", 3);
    emit_record(&mut a, &mut names, "CPU_MACW_SATP_MACL", 4);

    // MAC.W with SR.S = 1 (negative overflow saturation)
    a.mov_l_lit(0, 0x8000_7FFF); // -32768 * 32767
    a.mov_l_store(0, 5);
    a.mov_reg(5, 1);
    a.mov_reg(5, 2);
    a.add_imm(2, 2);
    a.mov_imm(0, 0);
    a.lds_mach(0);
    a.mov_l_lit(0, 0x8000_0000);
    a.lds_macl(0);
    a.sets();
    a.mac_w(2, 1);
    a.clrs();
    a.sts_mach(3);
    a.sts_macl(4);
    emit_record(&mut a, &mut names, "CPU_MACW_SATN_MACH", 3);
    emit_record(&mut a, &mut names, "CPU_MACW_SATN_MACL", 4);

    // MAC.L with SR.S = 1 (48-bit positive saturation)
    a.mov_l_lit(0, 0x7FFF_FFFF);
    a.mov_l_store(0, 5);
    a.mov_reg(5, 1);
    a.mov_reg(5, 2);
    a.clrmac();
    a.sets();
    a.mac_l(2, 1);
    a.clrs();
    a.sts_mach(3);
    a.sts_macl(4);
    emit_record(&mut a, &mut names, "CPU_MACL_SATP_MACH", 3);
    emit_record(&mut a, &mut names, "CPU_MACL_SATP_MACL", 4);

    // MOVUA.L unaligned reads at +1 and +3
    a.mov_l_lit(0, 0x1122_3344);
    a.mov_l_store(0, 5);
    a.mov_reg(5, 6);
    a.add_imm(6, 4);
    a.mov_l_lit(0, 0x5566_7788);
    a.mov_l_store(0, 6);
    a.mov_reg(5, 1);
    a.add_imm(1, 1);
    a.movua_l(1);
    emit_record(&mut a, &mut names, "CPU_MOVUA_OFF1", 0);
    a.add_imm(1, 2); // now +3
    a.movua_l_inc(1);
    emit_record(&mut a, &mut names, "CPU_MOVUA_OFF3", 0);
    a.sub_reg(5, 1); // delta should be 7
    emit_record(&mut a, &mut names, "CPU_MOVUA_INC_DELTA", 1);

    // MOVLI.L / MOVCO.L
    a.mov_l_lit(0, 0xDEAD_BEEF);
    a.mov_l_store(0, 5);
    a.movli_l(5);
    emit_record(&mut a, &mut names, "CPU_MOVLI_VAL", 0);
    a.mov_l_lit(0, 0xCAFE_BABE);
    a.movco_l(5);
    a.movt(3);
    a.mov_l_load(5, 4);
    emit_record(&mut a, &mut names, "CPU_MOVCO_OK_T", 3);
    emit_record(&mut a, &mut names, "CPU_MOVCO_OK_MEM", 4);
    // Second MOVCO.L without MOVLI.L should fail (T=0, memory unchanged)
    a.mov_l_lit(0, 0x1234_5678);
    a.movco_l(5);
    a.movt(3);
    a.mov_l_load(5, 4);
    emit_record(&mut a, &mut names, "CPU_MOVCO_FAIL_T", 3);
    emit_record(&mut a, &mut names, "CPU_MOVCO_FAIL_MEM", 4);

    // ---- Section 3: SH7305 Hardware BCD Unit (0xA4CB_0010) ----
    // r6=0xA4CB0010 (FASCR), r7=0xA4CB0014 (A), r8=0xA4CB0018 (B), r9=0xA4CB001C (RES)
    a.mov_l_lit(6, 0xA4CB_0010);
    a.mov_l_lit(7, 0xA4CB_0014);
    a.mov_l_lit(8, 0xA4CB_0018);
    a.mov_l_lit(9, 0xA4CB_001C);

    let bcd_cases: &[(&str, u32, u32, u16)] = &[
        ("BCD_ADD_CARRY", 0x9999_9999, 0x0000_0001, 1),
        ("BCD_ADD_CHAIN", 0x0000_0001, 0x0000_0002, 3),
        ("BCD_ADD_FORCE", 0x0000_0001, 0x0000_0002, 5),
        ("BCD_SUB_BORROW", 0x0000_0000, 0x0000_0001, 0),
        ("BCD_SUB_CHAIN", 0x0000_0010, 0x0000_0000, 2),
        ("BCD_SUB_FORCE", 0x0000_1000, 0x0000_0999, 4),
        ("BCD_SUB_BOTH6", 0x0000_0005, 0x0000_0001, 6),
        ("BCD_ADD_BOTH7", 0x0000_0005, 0x0000_0001, 7),
        ("BCD_ADD_99_99", 0x9999_9999, 0x9999_9999, 1),
        ("BCD_NONBCD_AA11", 0xAAAA_AAAA, 0x1111_1111, 1),
        ("BCD_NONBCD_FF01", 0xFFFF_FFFF, 0x0000_0001, 1),
        ("BCD_NONBCD_CHAIN", 0x0000_0000, 0x0000_0000, 3),
    ];
    for &(label, op_a, op_b, cmd) in bcd_cases {
        a.mov_l_lit(0, op_a);
        a.mov_l_store(0, 7);
        a.mov_l_lit(0, op_b);
        a.mov_l_store(0, 8);
        a.mov_imm(0, cmd as i8);
        a.mov_w_store(0, 6);
        a.mov_l_load(9, 1);
        emit_record(&mut a, &mut names, label, 1);
        a.mov_w_load(6, 2);
        a.extu_w(2, 2);
        emit_record(&mut a, &mut names, &format!("{label}_FASCR"), 2);
    }

    // ---- Section 4: LCD VRAM Readback Probe (0xB400_0000 / 0xB401_0000) ----
    // Tests direct readback (0 vs 1 dummy byte) on col 0..3 and off-screen RAM col 16..19.
    a.mov_l_lit(6, 0xB400_0000);
    a.mov_l_lit(7, 0xB401_0000);
    for &(label, col, bytes) in &[
        ("LCD_READ_VISIBLE", 0u8, [0xA5u8, 0x5A, 0x3C, 0xC3]),
        ("LCD_READ_OFFSCR", 16u8, [0x12u8, 0x34, 0x56, 0x78]),
    ] {
        // Set row 0 (0xC0), counter inc col (R1=1), set col
        a.mov_imm(0, 4);
        a.mov_b_store(0, 6);
        a.mov_imm(0, 0xC0u8 as i8);
        a.mov_b_store(0, 7);
        a.mov_imm(0, 1);
        a.mov_b_store(0, 6);
        a.mov_imm(0, 1);
        a.mov_b_store(0, 7);
        a.mov_imm(0, 4);
        a.mov_b_store(0, 6);
        a.mov_imm(0, col as i8);
        a.mov_b_store(0, 7);
        a.mov_imm(0, 7);
        a.mov_b_store(0, 6);
        for b in bytes {
            a.mov_imm(0, b as i8);
            a.mov_b_store(0, 7);
        }
        // Reset row 0, col, select R7, read 4 bytes packed big-endian into r3
        a.mov_imm(0, 4);
        a.mov_b_store(0, 6);
        a.mov_imm(0, 0xC0u8 as i8);
        a.mov_b_store(0, 7);
        a.mov_imm(0, 4);
        a.mov_b_store(0, 6);
        a.mov_imm(0, col as i8);
        a.mov_b_store(0, 7);
        a.mov_imm(0, 7);
        a.mov_b_store(0, 6);
        a.mov_imm(3, 0);
        for _ in 0..4 {
            a.shll8(3);
            a.mov_b_load(7, 0);
            a.extu_b(0, 0);
            a.or_reg(0, 3);
        }
        emit_record(&mut a, &mut names, label, 3);
    }

    // ---- Section 5: Real-Silicon Timing / Wait-State Benchmarks (16 R64CNT ticks = 125 ms each) ----
    // Helper macro: wait for R64CNT tick edge, then run 64 inner ops per outer loop until
    // ((R64CNT - start) & 0x7F) >= 16, recording outer iteration count!
    a.mov_l_lit(10, 0xA413_FEC0); // r10 = R64CNT

    // Capture starting R64CNT + check max value seen over 5 benchmarks (625 ms)
    a.mov_b_load(10, 0);
    a.extu_b(0, 0);
    emit_record(&mut a, &mut names, "RTC_R64_START", 0);

    let emit_bench = |a: &mut Asm,
                      names: &mut Vec<String>,
                      label: &str,
                      setup: &dyn Fn(&mut Asm),
                      inner_op: &dyn Fn(&mut Asm)| {
        setup(a);
        // Wait for next R64CNT edge so measurement starts cleanly on a tick boundary
        let l_edge = a.uid("edge");
        let l_loop = a.uid("bench");
        a.mov_b_load(10, 6);
        a.extu_b(6, 6);
        a.label(&l_edge);
        a.mov_b_load(10, 7);
        a.extu_b(7, 7);
        a.cmp_eq(6, 7);
        a.bt(&l_edge);
        // r7 = start tick; r8 = iteration counter; r9 = 16 ticks target
        a.mov_imm(8, 0);
        a.mov_imm(9, 16);
        a.label(&l_loop);
        for _ in 0..64 {
            inner_op(a);
        }
        a.add_imm(8, 1);
        a.mov_b_load(10, 0);
        a.extu_b(0, 0);
        a.sub_reg(7, 0);
        a.and_imm_r0(0x7F);
        a.cmp_hs(9, 0); // T = (elapsed >= 16)
        a.bf(&l_loop);
        emit_record(a, names, label, 8);
    };

    // Bench 1: Register ALU (64x add #1, r2 per iter)
    emit_bench(
        &mut a,
        &mut names,
        "BENCH_ALU_64X_125MS",
        &|a| a.mov_imm(2, 0),
        &|a| a.add_imm(2, 1),
    );
    // Bench 2: Cached RAM load (r4 = stack scratchpad in P1/cached RAM)
    emit_bench(
        &mut a,
        &mut names,
        "BENCH_RAM_CACHED_64X_125MS",
        &|a| {
            a.mov_l_lit(4, OFF_SCRATCH);
            a.add_reg(14, 4);
        },
        &|a| a.mov_l_load(4, 2),
    );
    // Bench 3: Uncached P2 RAM load (r4 = (r14 + OFF_SCRATCH) | 0x2000_0000)
    emit_bench(
        &mut a,
        &mut names,
        "BENCH_RAM_UNCACHED_64X_125MS",
        &|a| {
            a.mov_l_lit(4, OFF_SCRATCH);
            a.add_reg(14, 4);
            a.mov_l_lit(1, 0x2000_0000);
            a.or_reg(1, 4);
        },
        &|a| a.mov_l_load(4, 2),
    );
    // Bench 4: Uncached P2 NOR Flash load (r4 = 0xA000_0000)
    emit_bench(
        &mut a,
        &mut names,
        "BENCH_FLASH_UNCACHED_64X_125MS",
        &|a| a.mov_l_lit(4, 0xA000_0000),
        &|a| a.mov_l_load(4, 2),
    );
    // Bench 5: P4 XRAM load (r4 = 0xE500_7000, read-only)
    emit_bench(
        &mut a,
        &mut names,
        "BENCH_XRAM_64X_125MS",
        &|a| a.mov_l_lit(4, 0xE500_7000),
        &|a| a.mov_l_load(4, 2),
    );

    // Record end R64CNT (should have advanced by ~80 ticks = ~0x50 mod 128!)
    a.mov_b_load(10, 0);
    a.extu_b(0, 0);
    emit_record(&mut a, &mut names, "RTC_R64_END", 0);

    // =========================================================================
    // Probe v2 Sections (6..10): Timers, DMAC/SQ, Exceptions/MMU, Extra ISA, LCD
    // =========================================================================

    // Helper: wait for `ticks` edges on R64CNT (r10 = 0xA413_FEC0; clobbers r0, r3, r6, r7)
    let emit_wait_r64 = |a: &mut Asm, ticks: i8| {
        let l_edge = a.uid("r64_edge");
        let l_wait = a.uid("r64_wait");
        a.mov_b_load(10, 6);
        a.extu_b(6, 6);
        a.label(&l_edge);
        a.mov_b_load(10, 7);
        a.extu_b(7, 7);
        a.cmp_eq(6, 7);
        a.bt(&l_edge);
        a.mov_imm(3, ticks);
        a.label(&l_wait);
        a.mov_b_load(10, 0);
        a.extu_b(0, 0);
        a.sub_reg(7, 0);
        a.and_imm_r0(0x7F);
        a.cmp_hs(3, 0);
        a.bf(&l_wait);
    };

    // ---- Section 6: Live Hardware Timers (TMU0, ETMU0, CMT5) ----
    // Save MSTPCR0 (0xA415_0030) and ungate TMU (bit 21) + CMT (bit 14) for clean measurement.
    a.mov_l_lit(4, 0xA415_0030);
    a.mov_l_load(4, 13); // r13 = saved MSTPCR0
    a.mov_l_lit(0, !((1u32 << 21) | (1u32 << 14)));
    a.and_reg(13, 0);
    a.mov_l_store(0, 4);

    // Save TMU TSTR + TMU0 registers on stack scratch area (temporarily use r11 for TSTR,
    // and push TCOR0/TCNT0/TCR0 onto r15 stack so they are safely restored!)
    a.mov_l_lit(4, 0xA449_0004);
    a.mov_b_load(4, 11);
    a.extu_b(11, 11); // r11 = saved TSTR
    a.mov_imm(0, -2); // ~1 (stop TMU0)
    a.and_reg(11, 0);
    a.mov_b_store(0, 4);

    a.mov_l_lit(5, 0xA449_0008); // TMU0 base
    a.mov_l_load(5, 0); // TCOR0
    a.mov_l_push(0, 15);
    a.mov_l_load_disp(5, 1, 0); // TCNT0
    a.mov_l_push(0, 15);
    a.mov_l_lit(4, 0xA449_0010); // TCR0
    a.mov_w_load(4, 0);
    a.extu_w(0, 0);
    a.mov_l_push(0, 15);

    // Measure TMU0 countdown rates for TPSC = 0 (Pphi/4, 16 ticks = 125ms),
    // TPSC = 1 (Pphi/16, 4 ticks), TPSC = 2 (Pphi/64, 4 ticks), TPSC = 5 (RTC 32kHz, 16 ticks)
    for &(label, tpsc, r64_ticks) in &[
        ("TMU0_RATE_PPHI4_125MS", 0i8, 16i8),
        ("TMU0_RATE_PPHI16_31MS", 1i8, 4i8),
        ("TMU0_RATE_PPHI64_31MS", 2i8, 4i8),
        ("TMU0_RATE_RTC32K_125MS", 5i8, 16i8),
    ] {
        a.mov_l_lit(4, 0xA449_0004);
        a.mov_imm(0, -2);
        a.and_reg(11, 0);
        a.mov_b_store(0, 4); // stop TMU0
        a.mov_l_lit(5, 0xA449_0008);
        a.mov_imm(0, -1);
        a.mov_l_store(0, 5); // TCOR0 = 0xFFFF_FFFF
        a.mov_l_store_disp(0, 5, 1); // TCNT0 = 0xFFFF_FFFF
        a.mov_l_lit(4, 0xA449_0010);
        a.mov_imm(0, tpsc);
        a.mov_w_store(0, 4); // TCR0 = tpsc (UNIE=0, UNF=0)
        // Wait for R64CNT edge, start TMU0, wait `r64_ticks`, stop TMU0
        let l_e = a.uid("tmu_edge");
        let l_w = a.uid("tmu_wait");
        a.mov_b_load(10, 6);
        a.extu_b(6, 6);
        a.label(&l_e);
        a.mov_b_load(10, 7);
        a.extu_b(7, 7);
        a.cmp_eq(6, 7);
        a.bt(&l_e);
        a.mov_l_lit(4, 0xA449_0004);
        a.mov_imm(0, 1);
        a.or_reg(11, 0);
        a.mov_b_store(0, 4); // start TMU0
        a.mov_imm(9, r64_ticks);
        a.label(&l_w);
        a.mov_b_load(10, 0);
        a.extu_b(0, 0);
        a.sub_reg(7, 0);
        a.and_imm_r0(0x7F);
        a.cmp_hs(9, 0);
        a.bf(&l_w);
        a.mov_imm(0, -2);
        a.and_reg(11, 0);
        a.mov_b_store(0, 4); // stop TMU0
        a.mov_l_lit(5, 0xA449_0008);
        a.mov_l_load_disp(5, 1, 1); // TCNT0
        a.mov_imm(0, -1);
        a.sub_reg(1, 0); // elapsed = 0xFFFF_FFFF - TCNT0
        emit_record(&mut a, &mut names, label, 0);
    }

    // TMU0 underflow + TCOR auto-reload + UNF write-0-to-clear test
    a.mov_l_lit(5, 0xA449_0008);
    a.mov_l_lit(0, 0x1234_5678);
    a.mov_l_store(0, 5); // TCOR0 = 0x1234_5678
    a.mov_l_lit(0, 200);
    a.mov_l_store_disp(0, 5, 1); // TCNT0 = 200
    a.mov_l_lit(4, 0xA449_0010);
    a.mov_imm(0, 0);
    a.mov_w_store(0, 4); // TCR0 = 0 (Pphi/4, UNIE=0)
    a.mov_l_lit(4, 0xA449_0004);
    a.mov_imm(0, 1);
    a.or_reg(11, 0);
    a.mov_b_store(0, 4); // start TMU0
    emit_wait_r64(&mut a, 1); // 1/128s = ~28,800 ticks -> guaranteed underflow!
    a.mov_l_lit(4, 0xA449_0004);
    a.mov_imm(0, -2);
    a.and_reg(11, 0);
    a.mov_b_store(0, 4); // stop TMU0
    a.mov_l_lit(4, 0xA449_0010);
    a.mov_w_load(4, 1);
    a.extu_w(1, 1);
    emit_record(&mut a, &mut names, "TMU0_UNF_TCR", 1); // expect 0x0100
    a.mov_l_lit(5, 0xA449_0008);
    a.mov_l_load_disp(5, 1, 2); // reloaded TCNT0 (expect ~0x1233_E000..0x1234_5678 -> top 16 bits = 0x1233 or 0x1234!)
    a.shlr16(2);
    emit_record(&mut a, &mut names, "TMU0_UNF_TCNT_HI16", 2);
    // Writing 0x0100 to TCR0 should NOT clear UNF; writing 0x0000 MUST clear UNF
    a.mov_l_lit(0, 0x0100);
    a.mov_w_store(0, 4);
    a.mov_w_load(4, 1);
    a.extu_w(1, 1);
    emit_record(&mut a, &mut names, "TMU0_UNF_KEEP_ON_W1", 1);
    a.mov_imm(0, 0);
    a.mov_w_store(0, 4);
    a.mov_w_load(4, 1);
    a.extu_w(1, 1);
    emit_record(&mut a, &mut names, "TMU0_UNF_CLR_ON_W0", 1);

    // Restore TMU0 & TSTR
    a.mov_l_lit(4, 0xA449_0010);
    a.mov_l_load_postinc(15, 0);
    a.mov_w_store(0, 4); // TCR0
    a.mov_l_lit(5, 0xA449_0008);
    a.mov_l_load_postinc(15, 0);
    a.mov_l_store_disp(0, 5, 1); // TCNT0
    a.mov_l_load_postinc(15, 0);
    a.mov_l_store(0, 5); // TCOR0
    a.mov_l_lit(4, 0xA449_0004);
    a.mov_b_store(11, 4); // TSTR

    // ETMU0 (0xA44D_0030): snapshot initial state, measure 125ms rate, test underflow & reload/stop
    a.mov_l_lit(5, 0xA44D_0030);
    a.mov_b_load(5, 0);
    a.extu_b(0, 0);
    emit_record(&mut a, &mut names, "ETMU0_INIT_TSTR", 0);
    a.mov_l_push(0, 15); // save TSTR
    a.mov_l_load_disp(5, 1, 0);
    emit_record(&mut a, &mut names, "ETMU0_INIT_TCOR", 0);
    a.mov_l_push(0, 15); // save TCOR
    a.mov_l_load_disp(5, 2, 0);
    a.mov_l_push(0, 15); // save TCNT
    a.mov_l_lit(4, 0xA44D_003C);
    a.mov_b_load(4, 0);
    a.extu_b(0, 0);
    emit_record(&mut a, &mut names, "ETMU0_INIT_TCR", 0);
    a.mov_l_push(0, 15); // save TCR

    // Stop ETMU0, configure 0xFFFF_FFFF, measure 16 R64CNT ticks (125 ms -> expect ~4096 @ 32.768 kHz)
    a.mov_imm(0, 0);
    a.mov_b_store(0, 5); // TSTR = 0
    a.mov_b_store(0, 4); // TCR = 0
    a.mov_imm(0, -1);
    a.mov_l_store_disp(0, 5, 1); // TCOR = 0xFFFF_FFFF
    a.mov_l_store_disp(0, 5, 2); // TCNT = 0xFFFF_FFFF
    let l_ee = a.uid("etmu_edge");
    let l_ew = a.uid("etmu_wait");
    a.mov_b_load(10, 6);
    a.extu_b(6, 6);
    a.label(&l_ee);
    a.mov_b_load(10, 7);
    a.extu_b(7, 7);
    a.cmp_eq(6, 7);
    a.bt(&l_ee);
    a.mov_imm(0, 1);
    a.mov_b_store(0, 5); // TSTR = 1
    a.mov_imm(9, 16);
    a.label(&l_ew);
    a.mov_b_load(10, 0);
    a.extu_b(0, 0);
    a.sub_reg(7, 0);
    a.and_imm_r0(0x7F);
    a.cmp_hs(9, 0);
    a.bf(&l_ew);
    a.mov_imm(0, 0);
    a.mov_b_store(0, 5); // stop ETMU0
    a.mov_l_load_disp(5, 2, 1); // TCNT
    a.mov_imm(0, -1);
    a.sub_reg(1, 0); // elapsed ticks
    emit_record(&mut a, &mut names, "ETMU0_RATE_125MS", 0);

    // ETMU0 underflow test: TCOR = 0x0005_0000, TCNT = 32, wait 2 R64CNT ticks (~512 ticks @ 32kHz)
    a.mov_l_lit(0, 0x0005_0000);
    a.mov_l_store_disp(0, 5, 1); // TCOR
    a.mov_imm(0, 32);
    a.mov_l_store_disp(0, 5, 2); // TCNT
    a.mov_imm(0, 0);
    a.mov_b_store(0, 4); // TCR = 0
    a.mov_imm(0, 1);
    a.mov_b_store(0, 5); // TSTR = 1
    emit_wait_r64(&mut a, 2);
    a.mov_b_load(5, 1);
    a.extu_b(1, 1);
    emit_record(&mut a, &mut names, "ETMU0_UNF_TSTR", 1); // does TSTR stay 1 or auto-clear?
    a.mov_imm(0, 0);
    a.mov_b_store(0, 5); // stop ETMU0
    a.mov_b_load(4, 1);
    a.extu_b(1, 1);
    emit_record(&mut a, &mut names, "ETMU0_UNF_TCR", 1); // expect bit 1 (0x02) = UNF
    a.mov_l_load_disp(5, 2, 2); // TCNT after underflow -> high 16 bits (0x0004/0x0005 if reloaded, 0 if stopped!)
    a.shlr16(2);
    emit_record(&mut a, &mut names, "ETMU0_UNF_TCNT_HI16", 2);

    // Restore ETMU0
    a.mov_l_load_postinc(15, 0);
    a.mov_b_store(0, 4); // TCR
    a.mov_l_load_postinc(15, 0);
    a.mov_l_store_disp(0, 5, 2); // TCNT
    a.mov_l_load_postinc(15, 0);
    a.mov_l_store_disp(0, 5, 1); // TCOR
    a.mov_l_load_postinc(15, 0);
    a.mov_b_store(0, 5); // TSTR

    // CMT5 (0xA44A_0000 / 0xA44A_0060..0xA44A_0068): measure clock rate & compare-match behavior
    a.mov_l_lit(4, 0xA44A_0000); // CMSTR
    a.mov_l_lit(5, 0xA44A_0060); // CMCSR5 / CMCNT5 (+4) / CMCOR5 (+8)
    a.mov_w_load(4, 0);
    a.extu_w(0, 0);
    a.mov_l_push(0, 15);
    a.mov_w_load(5, 0);
    a.extu_w(0, 0);
    a.mov_l_push(0, 15);
    a.mov_l_load_disp(5, 1, 0);
    a.mov_l_push(0, 15);
    a.mov_l_load_disp(5, 2, 0);
    a.mov_l_push(0, 15);

    // Measure CMT5 rate with CMCSR5 = 5 (same clock select Casio OS uses!) over 8 R64CNT ticks (62.5 ms)
    a.mov_imm(0, 0);
    a.mov_w_store(0, 4); // CMSTR = 0
    a.mov_imm(0, 5);
    a.mov_w_store(0, 5); // CMCSR5 = 5
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 5, 1); // CMCNT5 = 0
    a.mov_imm(0, -1);
    a.mov_l_store_disp(0, 5, 2); // CMCOR5 = 0xFFFF_FFFF
    let l_ce = a.uid("cmt_edge");
    let l_cw = a.uid("cmt_wait");
    a.mov_b_load(10, 6);
    a.extu_b(6, 6);
    a.label(&l_ce);
    a.mov_b_load(10, 7);
    a.extu_b(7, 7);
    a.cmp_eq(6, 7);
    a.bt(&l_ce);
    a.mov_imm(0, 0x20);
    a.mov_w_store(0, 4); // CMSTR = 0x20 (start ch5)
    a.mov_imm(9, 8);
    a.label(&l_cw);
    a.mov_b_load(10, 0);
    a.extu_b(0, 0);
    a.sub_reg(7, 0);
    a.and_imm_r0(0x7F);
    a.cmp_hs(9, 0);
    a.bf(&l_cw);
    a.mov_imm(0, 0);
    a.mov_w_store(0, 4); // stop ch5
    a.mov_l_load_disp(5, 1, 1); // CMCNT5 elapsed
    emit_record(&mut a, &mut names, "CMT5_RATE_CLK5_62MS", 1);

    // CMT5 compare match: CMCOR5 = 50, CMCNT5 = 0, wait 2 R64CNT ticks
    a.mov_imm(0, 5);
    a.mov_w_store(0, 5); // CMCSR5 = 5 (clears CMF)
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 5, 1); // CMCNT5 = 0
    a.mov_imm(0, 50);
    a.mov_l_store_disp(0, 5, 2); // CMCOR5 = 50
    a.mov_imm(0, 0x20);
    a.mov_w_store(0, 4); // start ch5
    emit_wait_r64(&mut a, 2);
    a.mov_w_load(4, 1);
    a.extu_w(1, 1);
    emit_record(&mut a, &mut names, "CMT5_MATCH_CMSTR", 1);
    a.mov_imm(0, 0);
    a.mov_w_store(0, 4); // stop ch5
    a.mov_w_load(5, 1);
    a.extu_w(1, 1);
    emit_record(&mut a, &mut names, "CMT5_MATCH_CMCSR", 1);

    // Restore CMT5 and MSTPCR0
    a.mov_l_load_postinc(15, 0);
    a.mov_l_store_disp(0, 5, 2); // CMCOR5
    a.mov_l_load_postinc(15, 0);
    a.mov_l_store_disp(0, 5, 1); // CMCNT5
    a.mov_l_load_postinc(15, 0);
    a.mov_w_store(0, 5); // CMCSR5
    a.mov_l_load_postinc(15, 0);
    a.mov_w_store(0, 4); // CMSTR
    a.mov_l_lit(4, 0xA415_0030);
    a.mov_l_store(13, 4); // restore MSTPCR0

    // ---- Section 7: DMAC0 (0xFE00_8020) & Store Queue (PREF @0xE000_0000) ----
    // Snapshot initial DMAOR & DMAC0 CHCR0
    a.mov_l_lit(4, 0xFE00_8060); // DMAOR
    a.mov_w_load(4, 0);
    a.extu_w(0, 0);
    emit_record(&mut a, &mut names, "DMAC_INIT_DMAOR", 0);
    a.mov_l_push(0, 15); // save DMAOR

    a.mov_l_lit(5, 0xFE00_8020); // DMAC0 base (SAR0, DAR0, TCR0, CHCR0)
    a.mov_l_load(5, 0);
    a.mov_l_push(0, 15);
    a.mov_l_load_disp(5, 1, 0);
    a.mov_l_push(0, 15);
    a.mov_l_load_disp(5, 2, 0);
    a.mov_l_push(0, 15);
    a.mov_l_load_disp(5, 3, 0);
    emit_record(&mut a, &mut names, "DMAC0_INIT_CHCR", 0);
    a.mov_l_push(0, 15);

    // Compute 64-byte-aligned buffer in P2 RAM inside OFF_DMA_BUF (size 256B):
    //   r8 = dst_p2 (64B aligned, 64 bytes: SQ0+SQ1 / DMA dst)
    //   r9 = src_p2 (r8 + 64, 64 bytes: DMA/SQ src)
    a.mov_l_lit(8, OFF_DMA_BUF + 63);
    a.add_reg(14, 8);
    a.mov_l_lit(0, !63u32);
    a.and_reg(0, 8);
    a.mov_l_lit(0, 0x2000_0000);
    a.or_reg(0, 8); // r8 = 64B-aligned P2 dst
    a.mov_reg(8, 9);
    a.add_imm(9, 64); // r9 = 64B-aligned P2 src

    // Populate 4 source longs at r9 (P2 uncached) and zero 4 dest longs at r8 (P2 uncached)
    for (i, &w) in [0x1122_3344u32, 0x5566_7788, 0x99AA_BBCC, 0xDDEE_FF00]
        .iter()
        .enumerate()
    {
        a.mov_l_lit(0, w);
        a.mov_l_store_disp(0, 9, i as u16);
        a.mov_imm(0, 0);
        a.mov_l_store_disp(0, 8, i as u16);
    }

    // Configure DMAC0: clear CHCR0, set DMAOR = 0x0001 (DME=1), SAR0=src_phys, DAR0=dst_phys, TCR0=4
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 5, 3); // CHCR0 = 0
    a.mov_imm(0, 1);
    a.mov_w_store(0, 4); // DMAOR = 0x0001
    a.mov_l_lit(1, 0x1FFF_FFFF);
    a.mov_reg(9, 6);
    a.and_reg(1, 6); // r6 = src_phys
    a.mov_reg(8, 7);
    a.and_reg(1, 7); // r7 = dst_phys
    a.mov_l_store(6, 5); // SAR0 = src_phys
    a.mov_l_store_disp(7, 5, 1); // DAR0 = dst_phys
    a.mov_imm(0, 4);
    a.mov_l_store_disp(0, 5, 2); // TCR0 = 4
    // CHCR0 = DM=1 (1<<14), SM=1 (1<<12), RS=4 (4<<8 auto-request), TS=2 (2<<3 4-byte), DE=1 -> 0x0000_5411
    a.mov_l_lit(0, 0x0000_5411);
    a.mov_l_store_disp(0, 5, 3);
    // Bounded poll for TE (bit 1)
    a.mov_l_lit(2, 100_000);
    let l_dma_poll = a.uid("dma_poll");
    let l_dma_done = a.uid("dma_done");
    a.label(&l_dma_poll);
    a.mov_l_load_disp(5, 3, 0);
    a.mov_imm(3, 2);
    a.tst_reg(3, 0);
    a.bf(&l_dma_done);
    a.dt(2);
    a.bf(&l_dma_poll);
    a.label(&l_dma_done);
    a.mov_l_load_disp(5, 3, 0);
    emit_record(&mut a, &mut names, "DMAC0_RAM_CHCR", 0);
    a.mov_l_load_disp(5, 2, 0);
    emit_record(&mut a, &mut names, "DMAC0_RAM_TCR", 0);
    a.mov_l_load(5, 0);
    a.sub_reg(6, 0); // SAR0 - src_phys (expect 16)
    emit_record(&mut a, &mut names, "DMAC0_RAM_SAR_DELTA", 0);
    a.mov_l_load_disp(5, 1, 0);
    a.sub_reg(7, 0); // DAR0 - dst_phys (expect 16)
    emit_record(&mut a, &mut names, "DMAC0_RAM_DAR_DELTA", 0);
    a.mov_l_load(8, 0);
    emit_record(&mut a, &mut names, "DMAC0_RAM_DST0", 0);
    a.mov_l_load_disp(8, 3, 0);
    emit_record(&mut a, &mut names, "DMAC0_RAM_DST3", 0);

    // DMAC0 P4 XRAM (0xE500_7000) -> P2 RAM test (2 longs, read-only XRAM!)
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 5, 3); // CHCR0 = 0
    a.mov_l_store(0, 8);
    a.mov_l_store_disp(0, 8, 1);
    a.mov_l_lit(6, 0xE500_7000);
    a.mov_l_store(6, 5); // SAR0 = 0xE500_7000
    a.mov_l_store_disp(7, 5, 1); // DAR0 = dst_phys
    a.mov_imm(0, 2);
    a.mov_l_store_disp(0, 5, 2); // TCR0 = 2
    a.mov_l_lit(0, 0x0000_5411);
    a.mov_l_store_disp(0, 5, 3);
    a.mov_l_lit(2, 100_000);
    let l_dp2 = a.uid("dma_x_poll");
    let l_dd2 = a.uid("dma_x_done");
    a.label(&l_dp2);
    a.mov_l_load_disp(5, 3, 0);
    a.mov_imm(3, 2);
    a.tst_reg(3, 0);
    a.bf(&l_dd2);
    a.dt(2);
    a.bf(&l_dp2);
    a.label(&l_dd2);
    // Compare DMAC output against direct CPU reads of 0xE500_7000 (diff = 0 means exact match!)
    a.mov_l_load(8, 0);
    a.mov_l_load(6, 1);
    a.sub_reg(1, 0);
    emit_record(&mut a, &mut names, "DMAC0_XRAM_DIFF0", 0);
    a.mov_l_load_disp(8, 1, 0);
    a.mov_l_load_disp(6, 1, 1);
    a.sub_reg(1, 0);
    emit_record(&mut a, &mut names, "DMAC0_XRAM_DIFF1", 0);

    // Restore DMAC0 & DMAOR
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 5, 3); // stop first
    a.mov_l_load_postinc(15, 11); // saved CHCR0
    a.mov_l_load_postinc(15, 0);
    a.mov_l_store_disp(0, 5, 2); // TCR0
    a.mov_l_load_postinc(15, 0);
    a.mov_l_store_disp(0, 5, 1); // DAR0
    a.mov_l_load_postinc(15, 0);
    a.mov_l_store(0, 5); // SAR0
    a.mov_l_store_disp(11, 5, 3); // CHCR0
    a.mov_l_load_postinc(15, 0);
    a.mov_w_store(0, 4); // DMAOR

    // Store Queue (QACR0/QACR1 + PREF) via P2 uncached trampoline (SQ0 + SQ1, 64B total)
    // Assemble position-independent P2 Store Queue trampoline:
    //   r4 = sq0_vaddr (64B aligned), r5 = sq_src_p2 (16 words), r6 = saved_mmucr, r7 = qacr_val
    let sq_tramp_bytes = {
        let mut t = Asm::new();
        t.mov_imm(1, -1);
        t.shll16(1);
        t.shll8(1); // r1 = 0xFF00_0000
        t.mov_reg(6, 0);
        t.mov_imm(2, -2);
        t.and_reg(2, 0);
        t.mov_l_store_disp(0, 1, 4); // MMUCR (0xFF00_0010) = saved_mmucr & ~1 (AT=0)
        for _ in 0..8 {
            t.nop();
        }
        t.mov_l_store_disp(7, 1, 14); // QACR0 (0xFF00_0038)
        t.mov_l_store_disp(7, 1, 15); // QACR1 (0xFF00_003C)
        // SQ0 (8 longs)
        t.mov_reg(4, 3);
        t.mov_imm(2, 8);
        t.label("sq0");
        t.mov_l_load_postinc(5, 0);
        t.mov_l_store(0, 3);
        t.add_imm(3, 4);
        t.dt(2);
        t.bf("sq0");
        t.pref(4);
        // SQ1 (8 longs, r3 is now r4 + 32 -> bit 5 = 1!)
        t.mov_reg(3, 4);
        t.mov_imm(2, 8);
        t.label("sq1");
        t.mov_l_load_postinc(5, 0);
        t.mov_l_store(0, 3);
        t.add_imm(3, 4);
        t.dt(2);
        t.bf("sq1");
        t.pref(4);
        // Restore QACR0=0, QACR1=0, MMUCR=r6 (AT=1)
        t.mov_imm(0, 0);
        t.mov_l_store_disp(0, 1, 14);
        t.mov_l_store_disp(0, 1, 15);
        t.mov_l_store_disp(6, 1, 4);
        for _ in 0..8 {
            t.nop();
        }
        t.rts();
        t.nop();
        let mut bytes = t.finish();
        while !bytes.len().is_multiple_of(4) {
            bytes.push(0);
        }
        bytes
    };

    // Write trampoline into P2 uncached RAM at (r14 + OFF_SQ_TRAMP) | 0x2000_0000
    a.mov_l_lit(3, OFF_SQ_TRAMP);
    a.add_reg(14, 3);
    a.mov_l_lit(0, 0x2000_0000);
    a.or_reg(0, 3); // r3 = tramp_p2
    a.mov_reg(3, 1);
    for chunk in sq_tramp_bytes.as_chunks::<4>().0 {
        a.mov_l_lit(0, u32::from_be_bytes(*chunk));
        a.mov_l_store(0, 1);
        a.add_imm(1, 4);
    }

    // Populate 16 test words in r9 (sq_src_p2) and zero 16 words in r8 (sq_dst_p2)
    for i in 0..16u32 {
        let val = 0x5100_0000 | (i << 16) | (0xA500 + i);
        a.mov_l_lit(0, val);
        a.mov_l_store_disp(0, 9, i as u16);
        a.mov_imm(0, 0);
        a.mov_l_store_disp(0, 8, i as u16);
    }

    // Prepare args for tramp_p2: r4 = 0xE000_0000 | (dst_phys & 0x03FF_FFC0), r5 = r9, r6 = MMUCR, r7 = ((dst_phys>>26)&0x3F)<<2
    a.mov_l_lit(0, 0x1FFF_FFFF);
    a.mov_reg(8, 1);
    a.and_reg(0, 1); // r1 = dst_phys
    a.mov_reg(1, 4);
    a.mov_l_lit(0, 0x03FF_FFC0);
    a.and_reg(0, 4);
    a.mov_l_lit(0, 0xE000_0000);
    a.or_reg(0, 4); // r4 = sq0_vaddr
    a.mov_reg(9, 5); // r5 = sq_src_p2
    a.mov_l_lit(0, 0xFF00_0010);
    a.mov_l_load(0, 6); // r6 = saved_mmucr
    // Compute r7 = ((dst_phys >> 26) & 0x3F) << 2:
    // r1 >> 16 -> r1 >> 8 -> r1 >> 2 = r1 >> 26, then << 2!
    a.mov_reg(1, 7);
    a.shlr16(7);
    a.shlr8(7);
    a.shlr2(7);
    a.mov_imm(0, 0x3F);
    a.and_reg(0, 7);
    a.shll2(7);

    // Mask IRQs (IMASK=15) while MMUCR.AT is momentarily 0 inside P2 trampoline
    a.stc_sr(11); // r11 = saved_sr
    a.mov_reg(11, 0);
    a.mov_l_lit(1, 0x0000_00F0);
    a.or_reg(1, 0);
    a.ldc_sr(0);
    a.jsr(3);
    a.nop();
    a.ldc_sr(11); // restore SR

    // Read back SQ0 (words 0, 7) and SQ1 (words 8, 15) from P2 uncached dst (r8)
    a.mov_l_load_disp(8, 0, 0);
    emit_record(&mut a, &mut names, "SQ0_PREF_W0", 0);
    a.mov_l_load_disp(8, 7, 0);
    emit_record(&mut a, &mut names, "SQ0_PREF_W7", 0);
    a.mov_l_load_disp(8, 8, 0);
    emit_record(&mut a, &mut names, "SQ1_PREF_W0", 0);
    a.mov_l_load_disp(8, 15, 0);
    emit_record(&mut a, &mut names, "SQ1_PREF_W7", 0);

    // ---- Section 8: SH-4A Exceptions & MMU Faults (Temporary P2 Uncached VBR) ----
    let exc_handler_bytes = {
        let mut h = Asm::new();
        h.mov_imm(1, -1);
        h.shll16(1);
        h.shll8(1); // r1 = 0xFF00_0000
        h.mov_l_load_disp(1, 9, 0); // EXPEVT (0x24)
        h.mov_l_store_gbr(0);
        h.mov_l_load_disp(1, 8, 0); // TRA (0x20)
        h.mov_l_store_gbr(1);
        h.mov_l_load_disp(1, 3, 0); // TEA (0x0C)
        h.mov_l_store_gbr(2);
        h.stc_spc(0);
        h.mov_l_store_gbr(3);
        h.stc_ssr(0);
        h.mov_l_store_gbr(4);
        h.mov_l_load_disp(1, 0, 0); // PTEH (0x00)
        h.mov_l_store_gbr(6);
        h.mov_l_load_gbr(7); // HIT_COUNT
        h.add_imm(0, 1);
        h.mov_l_store_gbr(7);
        h.mov_l_load_gbr(5); // RESUME_PC
        h.ldc_spc(0);
        h.rte();
        h.nop();
        let mut bytes = h.finish();
        while !bytes.len().is_multiple_of(4) {
            bytes.push(0);
        }
        bytes
    };

    // r8 = vbr_p2 = (r14 + OFF_VBR_BASE) | 0x2000_0000
    // r9 = exc_p2 = (r14 + OFF_EXC_OUT) | 0x2000_0000
    a.mov_l_lit(8, OFF_VBR_BASE);
    a.add_reg(14, 8);
    a.mov_l_lit(0, 0x2000_0000);
    a.or_reg(0, 8);
    a.mov_l_lit(9, OFF_EXC_OUT);
    a.add_reg(14, 9);
    a.or_reg(0, 9);

    // Copy exception handler to BOTH vbr_p2 + 0x100 (general) and vbr_p2 + 0x400 (TLB miss)
    for &vec_off in &[0x100u32, 0x400u32] {
        a.mov_l_lit(1, vec_off);
        a.add_reg(8, 1);
        for chunk in exc_handler_bytes.as_chunks::<4>().0 {
            a.mov_l_lit(0, u32::from_be_bytes(*chunk));
            a.mov_l_store(0, 1);
            a.add_imm(1, 4);
        }
    }
    // Zero exc_p2[0..8]
    a.mov_imm(0, 0);
    for i in 0..8u16 {
        a.mov_l_store_disp(0, 9, i);
    }

    // Pre-touch all 4 KiB code pages of PROBE.g1a (0x0030_0000..0x0030_2000) while Casio's
    // VBR is active so every code page is resident in UTLB before any custom VBR is installed.
    let emit_pretouch_code_pages = |a: &mut Asm| {
        for &page in &[0x0030_0000u32, 0x0030_1000, 0x0030_2000] {
            a.mov_l_lit(0, page);
            a.mov_b_load(0, 1);
        }
    };
    emit_pretouch_code_pages(&mut a);

    // Save SR, VBR, GBR; install IMASK=15 + BL=0 + VBR=vbr_p2 + GBR=exc_p2
    a.stc_sr(0);
    a.mov_l_push(0, 15); // save SR
    a.stc_vbr(0);
    a.mov_l_push(0, 15); // save VBR
    a.stc_gbr(0);
    a.mov_l_push(0, 15); // save GBR

    a.stc_sr(0);
    a.mov_l_lit(1, !0x1000_0000u32); // ensure BL = 0!
    a.and_reg(1, 0);
    a.mov_l_lit(1, 0x0000_00F0); // IMASK = 15 (mask IRQs while custom VBR is installed)
    a.or_reg(1, 0);
    a.ldc_sr(0);
    a.ldc_vbr(8);
    a.ldc_gbr(9);

    // Helper closure to clear exc_p2[0..5] and set RESUME_PC = resume_label
    let emit_exc_prep = |a: &mut Asm, resume_lbl: &str| {
        a.mov_imm(0, 0);
        for i in 0..5u16 {
            a.mov_l_store_disp(0, 9, i);
        }
        a.mov_l_store_disp(0, 9, 6);
        a.mov_l_label(0, resume_lbl);
        a.mov_l_store_disp(0, 9, 5); // RESUME_PC
    };

    // 8.1: TRAPA #0x42 (verify EXPEVT=0x160, TRA=0x108, SPC-fault=2, R3_BANK0 preserved)
    a.mov_l_lit(3, 0xCAFE_BABE);
    emit_exc_prep(&mut a, "exc_trapa_resume");
    a.label("exc_trapa_fault");
    a.trapa(0x42);
    a.label("exc_trapa_resume");
    a.mov_l_load_disp(9, 0, 0);
    emit_record(&mut a, &mut names, "EXC_TRAPA_EXPEVT", 0);
    a.mov_l_load_disp(9, 1, 0);
    emit_record(&mut a, &mut names, "EXC_TRAPA_TRA", 0);
    a.mov_l_load_disp(9, 3, 0);
    a.mov_l_label(1, "exc_trapa_fault");
    a.sub_reg(1, 0);
    emit_record(&mut a, &mut names, "EXC_TRAPA_SPC_OFF", 0);
    emit_record(&mut a, &mut names, "EXC_TRAPA_BANK0_R3", 3);

    // 8.2: Unaligned 32-bit read (EXPEVT=0x0E0, TEA=p2_scratch+1, SPC-fault=0)
    a.mov_l_lit(6, OFF_SCRATCH);
    a.add_reg(14, 6);
    a.mov_l_lit(0, 0x2000_0000);
    a.or_reg(0, 6); // r6 = p2_scratch (4B aligned)
    a.mov_reg(6, 7);
    a.add_imm(7, 1); // r7 = p2_scratch + 1 (unaligned!)
    emit_exc_prep(&mut a, "exc_raddr_resume");
    a.label("exc_raddr_fault");
    a.mov_l_load(7, 0);
    a.label("exc_raddr_resume");
    a.mov_l_load_disp(9, 0, 0);
    emit_record(&mut a, &mut names, "EXC_RADDR_EXPEVT", 0);
    a.mov_l_load_disp(9, 2, 0);
    a.sub_reg(6, 0);
    emit_record(&mut a, &mut names, "EXC_RADDR_TEA_OFF", 0);
    a.mov_l_load_disp(9, 3, 0);
    a.mov_l_label(1, "exc_raddr_fault");
    a.sub_reg(1, 0);
    emit_record(&mut a, &mut names, "EXC_RADDR_SPC_OFF", 0);

    // 8.3: Unaligned 16-bit write (EXPEVT=0x100, TEA=p2_scratch+1, SPC-fault=0)
    emit_exc_prep(&mut a, "exc_waddr_resume");
    a.label("exc_waddr_fault");
    a.mov_w_store(0, 7);
    a.label("exc_waddr_resume");
    a.mov_l_load_disp(9, 0, 0);
    emit_record(&mut a, &mut names, "EXC_WADDR_EXPEVT", 0);
    a.mov_l_load_disp(9, 2, 0);
    a.sub_reg(6, 0);
    emit_record(&mut a, &mut names, "EXC_WADDR_TEA_OFF", 0);
    a.mov_l_load_disp(9, 3, 0);
    a.mov_l_label(1, "exc_waddr_fault");
    a.sub_reg(1, 0);
    emit_record(&mut a, &mut names, "EXC_WADDR_SPC_OFF", 0);

    // 8.4: General illegal instruction 0x0000 (EXPEVT=0x180, SPC-fault=0)
    emit_exc_prep(&mut a, "exc_ill_resume");
    a.label("exc_ill_fault");
    a.emit(0x0000);
    a.label("exc_ill_resume");
    a.mov_l_load_disp(9, 0, 0);
    emit_record(&mut a, &mut names, "EXC_ILL_EXPEVT", 0);
    a.mov_l_load_disp(9, 3, 0);
    a.mov_l_label(1, "exc_ill_fault");
    a.sub_reg(1, 0);
    emit_record(&mut a, &mut names, "EXC_ILL_SPC_OFF", 0);

    // 8.5: Slot-illegal instruction (BRA + RTS in delay slot -> EXPEVT=0x1A0, SPC-bra=0)
    emit_exc_prep(&mut a, "exc_slot_resume");
    a.label("exc_slot_bra");
    a.bra("exc_slot_resume");
    a.rts(); // illegal in delay slot!
    a.label("exc_slot_resume");
    a.mov_l_load_disp(9, 0, 0);
    emit_record(&mut a, &mut names, "EXC_SLOT_EXPEVT", 0);
    a.mov_l_load_disp(9, 3, 0);
    a.mov_l_label(1, "exc_slot_bra");
    a.sub_reg(1, 0);
    emit_record(&mut a, &mut names, "EXC_SLOT_SPC_OFF", 0);

    // 8.6: Delay-slot unaligned read (BRA + MOV.L @(unaligned), r0 -> EXPEVT=0x0E0, SPC-bra=0)
    emit_exc_prep(&mut a, "exc_daddr_resume");
    a.label("exc_daddr_bra");
    a.bra("exc_daddr_resume");
    a.mov_l_load(7, 0); // address error in delay slot!
    a.label("exc_daddr_resume");
    a.mov_l_load_disp(9, 0, 0);
    emit_record(&mut a, &mut names, "EXC_DADDR_EXPEVT", 0);
    a.mov_l_load_disp(9, 3, 0);
    a.mov_l_label(1, "exc_daddr_bra");
    a.sub_reg(1, 0);
    emit_record(&mut a, &mut names, "EXC_DADDR_SPC_OFF", 0);

    // 8.7: Unmapped P0 TLB read miss (0x0070_0000 -> VBR+0x400, EXPEVT=0x040, TEA=0x0070_0000, PTEH VPN)
    a.mov_l_lit(4, 0xFF00_0000);
    a.mov_l_load(4, 0);
    a.mov_l_push(0, 15); // save PTEH
    a.mov_l_lit(7, 0x0070_0000);
    emit_exc_prep(&mut a, "exc_tlb_resume");
    a.label("exc_tlb_fault");
    a.mov_l_load(7, 0);
    a.label("exc_tlb_resume");
    a.mov_l_load_postinc(15, 0);
    a.mov_l_lit(4, 0xFF00_0000);
    a.mov_l_store(0, 4); // restore PTEH
    a.mov_l_load_disp(9, 0, 0);
    emit_record(&mut a, &mut names, "EXC_TLB_EXPEVT", 0);
    a.mov_l_load_disp(9, 2, 0);
    emit_record(&mut a, &mut names, "EXC_TLB_TEA", 0);
    a.mov_l_load_disp(9, 6, 0);
    a.mov_l_lit(1, 0xFFFF_FC00);
    a.and_reg(1, 0);
    emit_record(&mut a, &mut names, "EXC_TLB_PTEH_VPN", 0);
    a.mov_l_load_disp(9, 7, 0);
    emit_record(&mut a, &mut names, "EXC_TOTAL_HITS", 0); // expect 7

    // Immediately restore GBR, VBR, SR!
    a.mov_l_load_postinc(15, 0);
    a.ldc_gbr(0);
    a.mov_l_load_postinc(15, 0);
    a.ldc_vbr(0);
    a.mov_l_load_postinc(15, 0);
    a.ldc_sr(0);

    // ---- Section 9: Additional SH-4A CPU Instruction Edge Cases ----
    // 9.1: TAS.B @Rn on P2 uncached RAM (0x00 -> T=1, mem=0x80; 0x01 -> T=0, mem=0x81)
    a.mov_l_lit(6, OFF_SCRATCH);
    a.add_reg(14, 6);
    a.mov_l_lit(0, 0x2000_0000);
    a.or_reg(0, 6);
    a.mov_imm(0, 0);
    a.mov_b_store(0, 6);
    a.tas_b(6);
    a.movt(1);
    a.mov_b_load(6, 0);
    a.extu_b(0, 0);
    a.shll8(0);
    a.or_reg(1, 0);
    emit_record(&mut a, &mut names, "CPU_TAS_ZERO", 0); // expect 0x0000_8001

    a.mov_imm(0, 1);
    a.mov_b_store(0, 6);
    a.tas_b(6);
    a.movt(1);
    a.mov_b_load(6, 0);
    a.extu_b(0, 0);
    a.shll8(0);
    a.or_reg(1, 0);
    emit_record(&mut a, &mut names, "CPU_TAS_NONZERO", 0); // expect 0x0000_8100

    // 9.2: MAC.W saturated pos/neg overflow with preloaded MACH = 0x1234_5678
    a.mov_l_lit(6, OFF_SCRATCH);
    a.add_reg(14, 6);
    a.mov_l_lit(0, 0x7FFF_7FFF);
    a.mov_l_store(0, 6);
    a.mov_l_lit(0, 0x7FFF_8001); // +32767, -32767
    a.mov_l_store_disp(0, 6, 1);
    a.sets();
    a.mov_l_lit(0, 0x1234_5678);
    a.lds_mach(0);
    a.mov_l_lit(0, 0x7FFF_0000);
    a.lds_macl(0);
    a.mov_reg(6, 1);
    a.mov_reg(6, 2);
    a.add_imm(2, 2);
    a.mac_w(2, 1);
    a.sts_mach(0);
    emit_record(&mut a, &mut names, "CPU_MACW_SATPOS_H", 0);
    a.sts_macl(0);
    emit_record(&mut a, &mut names, "CPU_MACW_SATPOS_L", 0);

    a.mov_l_lit(0, 0x1234_5678);
    a.lds_mach(0);
    a.mov_l_lit(0, 0x8001_0000);
    a.lds_macl(0);
    a.mov_reg(6, 1);
    a.add_imm(1, 4);
    a.mov_reg(1, 2);
    a.add_imm(2, 2);
    a.mac_w(2, 1);
    a.sts_mach(0);
    emit_record(&mut a, &mut names, "CPU_MACW_SATNEG_H", 0);
    a.sts_macl(0);
    emit_record(&mut a, &mut names, "CPU_MACW_SATNEG_L", 0);
    a.clrs();

    // 9.3: MAC.L non-saturated AND saturated (48-bit pos & neg overflow)
    a.mov_l_lit(0, 0x4000_0000);
    a.mov_l_store(0, 6);
    a.mov_l_lit(0, 0x4000_0000);
    a.mov_l_store_disp(0, 6, 1);
    a.mov_l_lit(0, 0xC000_0000); // -0x4000_0000
    a.mov_l_store_disp(0, 6, 2);
    // Non-saturated: 0x4000_0000 * 0x4000_0000 = 0x1000_0000_0000_0000
    a.clrs();
    a.clrmac();
    a.mov_reg(6, 1);
    a.mov_reg(6, 2);
    a.add_imm(2, 4);
    a.mac_l(2, 1);
    a.sts_mach(0);
    emit_record(&mut a, &mut names, "CPU_MACL_NOSAT_H", 0);
    a.sts_macl(0);
    emit_record(&mut a, &mut names, "CPU_MACL_NOSAT_L", 0);
    // Saturated positive 48-bit clamp (expect MACH=0x0000_7FFF, MACL=0xFFFF_FFFF)
    a.sets();
    a.clrmac();
    a.mov_reg(6, 1);
    a.mov_reg(6, 2);
    a.add_imm(2, 4);
    a.mac_l(2, 1);
    a.sts_mach(0);
    emit_record(&mut a, &mut names, "CPU_MACL_SATPOS_H", 0);
    a.sts_macl(0);
    emit_record(&mut a, &mut names, "CPU_MACL_SATPOS_L", 0);
    // Saturated negative 48-bit clamp (0x4000_0000 * -0x4000_0000 -> MACH=0xFFFF_8000, MACL=0x0000_0000)
    a.clrmac();
    a.mov_reg(6, 1);
    a.mov_reg(6, 2);
    a.add_imm(2, 8);
    a.mac_l(2, 1);
    a.sts_mach(0);
    emit_record(&mut a, &mut names, "CPU_MACL_SATNEG_H", 0);
    a.sts_macl(0);
    emit_record(&mut a, &mut names, "CPU_MACL_SATNEG_L", 0);
    a.clrs();

    // 9.4: MUL.L / MULS.W / MULU.W / SWAP / ROT / SHAR
    a.mov_l_lit(1, 0x1234_5678);
    a.mov_l_lit(2, 0x9ABC_DEF1);
    a.mul_l(2, 1);
    a.sts_macl(0);
    emit_record(&mut a, &mut names, "CPU_MULL", 0);
    a.muls_w(2, 1);
    a.sts_macl(0);
    emit_record(&mut a, &mut names, "CPU_MULSW", 0);
    a.mulu_w(2, 1);
    a.sts_macl(0);
    emit_record(&mut a, &mut names, "CPU_MULUW", 0);
    a.swap_b(1, 0);
    emit_record(&mut a, &mut names, "CPU_SWAPB", 0);
    a.swap_w(1, 0);
    emit_record(&mut a, &mut names, "CPU_SWAPW", 0);
    a.mov_l_lit(1, 0x8000_0003);
    a.rotl(1);
    a.movt(2);
    emit_record(&mut a, &mut names, "CPU_ROTL_VAL", 1);
    emit_record(&mut a, &mut names, "CPU_ROTL_T", 2);
    a.mov_l_lit(1, 0x8000_0003);
    a.rotr(1);
    a.movt(2);
    emit_record(&mut a, &mut names, "CPU_ROTR_VAL", 1);
    a.sett();
    a.mov_l_lit(1, 0x0000_0002);
    a.rotcr(1);
    a.movt(2);
    emit_record(&mut a, &mut names, "CPU_ROTCR_VAL", 1);
    emit_record(&mut a, &mut names, "CPU_ROTCR_T", 2);
    a.mov_l_lit(1, 0x8000_0003);
    a.shar(1);
    a.movt(2);
    emit_record(&mut a, &mut names, "CPU_SHAR_VAL", 1);
    emit_record(&mut a, &mut names, "CPU_SHAR_T", 2);

    // 9.5: GBR byte ops (OR.B / AND.B / XOR.B / TST.B #imm, @(r0, gbr))
    a.stc_gbr(11);
    a.ldc_gbr(6);
    a.mov_imm(0, 0x12);
    a.mov_b_store(0, 6);
    a.mov_imm(0, 0);
    a.or_b_gbr(0xA5);
    a.and_b_gbr(0xF3);
    a.xor_b_gbr(0x0F);
    a.tst_b_gbr(0x80);
    a.movt(1);
    a.mov_b_load(6, 0);
    a.extu_b(0, 0);
    a.shll8(0);
    a.or_reg(1, 0);
    a.ldc_gbr(11);
    emit_record(&mut a, &mut names, "CPU_GBR_BYTEOPS", 0);

    // 9.6: Signed DIV0S + 32x DIV1 (negative / positive: -1000 / 7, and negative / negative: -1000 / -7)
    for &(label, num, den) in &[
        ("CPU_DIV1_NEG_POS", (-1000i32) as u32, 7u32),
        ("CPU_DIV1_NEG_NEG", (-1000i32) as u32, (-7i32) as u32),
    ] {
        // 64-bit sign-extended dividend in r1:r2 (r1 = sign extension, r2 = num), divisor in r3
        a.mov_l_lit(2, num);
        a.mov_imm(1, -1); // negative dividend -> sign extension = 0xFFFF_FFFF
        a.mov_l_lit(3, den);
        a.div0s(3, 1);
        for _ in 0..32 {
            a.rotcl(2);
            a.div1(3, 1);
        }
        a.rotcl(2);
        emit_record(&mut a, &mut names, &format!("{label}_QRAW"), 2);
        emit_record(&mut a, &mut names, &format!("{label}_RRAW"), 1);
    }

    // ---- Section 10: LCD Register Readback & Counter Wrap Probe ----
    a.mov_l_lit(6, 0xB400_0000);
    a.mov_l_lit(7, 0xB401_0000);
    // Read LCD control registers R0..R3 and R4,R5,R6,R8 (packed big-endian into two u32s)
    a.mov_imm(3, 0);
    for reg in [0i8, 1, 2, 3] {
        a.shll8(3);
        a.mov_imm(0, reg);
        a.mov_b_store(0, 6);
        a.mov_b_load(7, 0);
        a.extu_b(0, 0);
        a.or_reg(0, 3);
    }
    emit_record(&mut a, &mut names, "LCD_REG_READ_0123", 3);
    a.mov_imm(3, 0);
    for reg in [4i8, 5, 6, 8] {
        a.shll8(3);
        a.mov_imm(0, reg);
        a.mov_b_store(0, 6);
        a.mov_b_load(7, 0);
        a.extu_b(0, 0);
        a.or_reg(0, 3);
    }
    emit_record(&mut a, &mut names, "LCD_REG_READ_4568", 3);

    // Test col-inc wrap from col 15: write 6 bytes [0xA1, 0xB2, 0xC3, 0xD4, 0xE5, 0xF6]
    // Wrap@16 -> col 0=0xB2, col 1=0xC3; Wrap@20 -> col 0=0xF6, col 1=unchanged!
    let emit_lcd_set = |a: &mut Asm, r1_mode: i8, row: u8, col: u8| {
        a.mov_imm(0, 1);
        a.mov_b_store(0, 6);
        a.mov_imm(0, r1_mode);
        a.mov_b_store(0, 7);
        a.mov_imm(0, 4);
        a.mov_b_store(0, 6);
        a.mov_imm(0, (0xC0 | (row & 0x3F)) as i8);
        a.mov_b_store(0, 7);
        a.mov_imm(0, 4);
        a.mov_b_store(0, 6);
        a.mov_imm(0, col as i8);
        a.mov_b_store(0, 7);
        a.mov_imm(0, 7);
        a.mov_b_store(0, 6);
    };
    // Pre-fill row 0 cols 0..2 with 0x77, 0x88
    emit_lcd_set(&mut a, 1, 0, 0);
    a.mov_imm(0, 0x77);
    a.mov_b_store(0, 7);
    a.mov_imm(0, 0x88u8 as i8);
    a.mov_b_store(0, 7);
    // Write 6 bytes starting at row 0, col 15
    emit_lcd_set(&mut a, 1, 0, 15);
    for b in [0xA1u8, 0xB2, 0xC3, 0xD4, 0xE5, 0xF6] {
        a.mov_imm(0, b as i8);
        a.mov_b_store(0, 7);
    }
    // Read back row 0 col 15, and row 0 col 0..2
    emit_lcd_set(&mut a, 1, 0, 15);
    a.mov_b_load(7, 3);
    a.extu_b(3, 3);
    emit_lcd_set(&mut a, 1, 0, 0);
    for _ in 0..2 {
        a.shll8(3);
        a.mov_b_load(7, 0);
        a.extu_b(0, 0);
        a.or_reg(0, 3);
    }
    emit_record(&mut a, &mut names, "LCD_COL_WRAP_15_0_1", 3);

    // Test row-increment wrap (R1=3): write 4 bytes at row 62, col 0 -> rows 62, 63, 0, 1
    emit_lcd_set(&mut a, 3, 62, 0);
    for b in [0x11u8, 0x22, 0x33, 0x44] {
        a.mov_imm(0, b as i8);
        a.mov_b_store(0, 7);
    }
    emit_lcd_set(&mut a, 3, 62, 0);
    a.mov_imm(3, 0);
    for _ in 0..4 {
        a.shll8(3);
        a.mov_b_load(7, 0);
        a.extu_b(0, 0);
        a.or_reg(0, 3);
    }
    emit_record(&mut a, &mut names, "LCD_ROW_INC_WRAP", 3);

    // Test row-decrement wrap (R1=2): write 4 bytes at row 1, col 1 -> rows 1, 0, 63, 62
    emit_lcd_set(&mut a, 2, 1, 1);
    for b in [0x55u8, 0x66, 0x77, 0x88] {
        a.mov_imm(0, b as i8);
        a.mov_b_store(0, 7);
    }
    emit_lcd_set(&mut a, 2, 1, 1);
    a.mov_imm(3, 0);
    for _ in 0..4 {
        a.shll8(3);
        a.mov_b_load(7, 0);
        a.extu_b(0, 0);
        a.or_reg(0, 3);
    }
    emit_record(&mut a, &mut names, "LCD_ROW_DEC_WRAP", 3);

    // Restore standard Casio OS LCD R1=1 (col inc)
    a.mov_imm(0, 1);
    a.mov_b_store(0, 6);
    a.mov_imm(0, 1);
    a.mov_b_store(0, 7);

    // =========================================================================
    // Probe v3 Sections (11..15): Live IRQs & SLEEP, CMT5/MSTPCR0, DMAC0 Adv,
    //                             Live UTLB/LDTLB, Subtle SH-4A CPU Edge Cases
    // =========================================================================

    // ---- Section 11: Live Hardware Interrupts (VBR+0x600) & SLEEP Wakeup ----
    // Position-independent P2 IRQ handler (runs in Bank 1):
    //   GBR = exc_p2:
    //     [0]  = last INTEVT
    //     [4]  = IRQ_HITS
    //     [8]  = SPC
    //     [12] = SSR
    //     [16] = 0xA449_0000 (TMU base)
    //     [20] = 0xA44D_0030 (ETMU0 base)
    //     [24] = 0xA413_FEDE (RTC RCR2)
    let irq_handler_bytes = {
        let mut h = Asm::new();
        h.mov_imm(1, -1);
        h.shll16(1);
        h.shll8(1); // r1 = 0xFF00_0000
        h.mov_l_load_disp(1, 10, 0); // INTEVT (0xFF00_0028)
        h.mov_reg(0, 4); // r4 = INTEVT
        h.mov_l_store_gbr(0);
        h.mov_l_load_gbr(1); // IRQ_HITS
        h.add_imm(0, 1);
        h.mov_l_store_gbr(1);
        h.stc_spc(0);
        h.mov_l_store_gbr(2);
        h.stc_ssr(0);
        h.mov_l_store_gbr(3);

        // Check TMU0 (0x400)
        h.mov_imm(3, 4);
        h.shll8(3); // r3 = 0x400
        h.cmp_eq(3, 4);
        h.bf("chk_etmu0");
        h.mov_l_load_gbr(4); // r0 = 0xA449_0000
        h.mov_reg(0, 2);
        h.mov_imm(0, 0);
        h.mov_w_store_r0_disp(2, 8); // TCR0 (base+0x10) = 0 -> clears UNF & UNIE
        h.bra("irq_ret");
        h.nop();

        // Check ETMU0 (0x9E0 = 0x9E << 4? Build via 0x09<<8 | 0xE0)
        h.label("chk_etmu0");
        h.mov_imm(3, 9);
        h.shll8(3);
        h.mov_imm(0, 0xE0u8 as i8);
        h.extu_b(0, 0);
        h.or_reg(0, 3); // r3 = 0x9E0
        h.cmp_eq(3, 4);
        h.bf("chk_rtc");
        h.mov_l_load_gbr(5); // r0 = 0xA44D_0030
        h.mov_reg(0, 2);
        h.mov_imm(0, 0);
        h.mov_b_store_r0_disp(2, 12); // ETMU0 TCR = 0
        h.mov_b_store(0, 2); // ETMU0 TSTR = 0
        h.bra("irq_ret");
        h.nop();

        // Check RTC PRI (0xAA0)
        h.label("chk_rtc");
        h.mov_imm(3, 10);
        h.shll8(3);
        h.mov_imm(0, 0xA0u8 as i8);
        h.extu_b(0, 0);
        h.or_reg(0, 3); // r3 = 0xAA0
        h.cmp_eq(3, 4);
        h.bf("irq_unknown");
        h.mov_l_load_gbr(6); // r0 = 0xA413_FEDE (RCR2)
        h.mov_reg(0, 2);
        h.mov_b_load(2, 0);
        h.and_imm_r0(0x0F); // clear PEF (bit 7) and PES (bits 6..4)
        h.mov_b_store(0, 2);
        h.bra("irq_ret");
        h.nop();

        // Safety fallback: raise IMASK=15 in SSR so any unexpected IRQ never loops
        h.label("irq_unknown");
        h.stc_ssr(0);
        h.or_imm_r0(0xF0);
        h.ldc_ssr(0);

        h.label("irq_ret");
        h.rte();
        h.nop();
        let mut bytes = h.finish();
        while !bytes.len().is_multiple_of(4) {
            bytes.push(0);
        }
        bytes
    };

    // r8 = vbr_p2, r9 = exc_p2 (already in P2 uncached RAM; re-derive cleanly)
    a.mov_l_lit(8, OFF_VBR_BASE);
    a.add_reg(14, 8);
    a.mov_l_lit(0, 0x2000_0000);
    a.or_reg(0, 8);
    a.mov_l_lit(9, OFF_EXC_OUT);
    a.add_reg(14, 9);
    a.or_reg(0, 9);

    // Copy IRQ handler to vbr_p2 + 0x600
    a.mov_l_lit(1, 0x600);
    a.add_reg(8, 1);
    for chunk in irq_handler_bytes.as_chunks::<4>().0 {
        a.mov_l_lit(0, u32::from_be_bytes(*chunk));
        a.mov_l_store(0, 1);
        a.add_imm(1, 4);
    }

    // Store peripheral bases at exc_p2[16, 20, 24]
    a.mov_l_lit(0, 0xA449_0000);
    a.mov_l_store_disp(0, 9, 4);
    a.mov_l_lit(0, 0xA44D_0030);
    a.mov_l_store_disp(0, 9, 5);
    a.mov_l_lit(0, 0xA413_FEDE);
    a.mov_l_store_disp(0, 9, 6);

    // Save SR, VBR, GBR, MSTPCR0, IPRA, IPRK, IPR_ETMU0(0xA408_0024), IMR4, IMR6, IMR10, RCR2, TSTR
    a.stc_sr(0);
    a.mov_l_push(0, 15);
    a.stc_vbr(0);
    a.mov_l_push(0, 15);
    a.stc_gbr(0);
    a.mov_l_push(0, 15);
    a.mov_l_lit(4, 0xA415_0030); // MSTPCR0
    a.mov_l_load(4, 0);
    a.mov_l_push(0, 15);
    // Ungate TMU (bit 21) & CMT (bit 14)
    a.mov_l_lit(1, !((1u32 << 21) | (1u32 << 14)));
    a.and_reg(1, 0);
    a.mov_l_store(0, 4);
    for &addr in &[
        0xA408_0000u32, // IPRA (16)
        0xA408_0028,    // IPRK (16)
        0xA408_0024,    // ETMU0 IPR (16)
    ] {
        a.mov_l_lit(4, addr);
        a.mov_w_load(4, 0);
        a.extu_w(0, 0);
        a.mov_l_push(0, 15);
    }
    for &addr in &[
        0xA408_0090u32, // IMR4 (8)
        0xA408_0098,    // IMR6 (8)
        0xA408_00A8,    // IMR10 (8)
        0xA413_FEDE,    // RCR2 (8)
        0xA449_0004,    // TMU TSTR (8)
    ] {
        a.mov_l_lit(4, addr);
        a.mov_b_load(4, 0);
        a.extu_b(0, 0);
        a.mov_l_push(0, 15);
    }

    emit_pretouch_code_pages(&mut a);
    // Install VBR = vbr_p2, GBR = exc_p2, SR = (MD=1, RB=0, BL=0, IMASK=14)
    a.stc_sr(0);
    a.mov_l_lit(1, !0x1000_00F0u32);
    a.and_reg(1, 0);
    a.or_imm_r0(0xE0); // IMASK = 14 (blocks all OS IRQs <= 13 AND test prio 14!)
    a.ldc_sr(0);
    a.ldc_vbr(8);
    a.ldc_gbr(9);

    let emit_irq_clear = |a: &mut Asm| {
        a.mov_imm(0, 0);
        a.mov_l_store_disp(0, 9, 0);
        a.mov_l_store_disp(0, 9, 1);
    };

    // 11.1: TMU0 IRQ priority vs IMASK gate (prio=14, IMASK=14 blocked -> IMASK=13 fires 0x400!)
    emit_irq_clear(&mut a);
    a.mov_l_lit(4, 0xA408_0000); // IPRA: set bits 15..12 = 14 (0xE000)
    a.mov_w_load(4, 0);
    a.mov_l_lit(1, 0x0FFF);
    a.and_reg(1, 0);
    a.mov_l_lit(1, 0xE000);
    a.or_reg(1, 0);
    a.mov_w_store(0, 4);
    a.mov_l_lit(4, 0xA408_00D0); // IMCR4: unmask TMU0 (bit 4 = 0x10)
    a.mov_imm(0, 0x10);
    a.mov_b_store(0, 4);
    // Stop TMU0, configure TCOR0=0xFFFF, TCNT0=50, TCR0=0x0020 (Pphi/4, UNIE=1), start TMU0
    a.mov_l_lit(4, 0xA449_0004);
    a.mov_b_load(4, 1);
    a.mov_imm(0, -2);
    a.and_reg(1, 0);
    a.mov_b_store(0, 4);
    a.mov_l_lit(5, 0xA449_0008);
    a.mov_l_lit(0, 0x000F_FFFF);
    a.mov_l_store(0, 5);
    a.mov_imm(0, 50);
    a.mov_l_store_disp(0, 5, 1);
    a.mov_l_lit(6, 0xA449_0010);
    a.mov_imm(0, 0x20);
    a.mov_w_store(0, 6);
    a.mov_b_load(4, 0);
    a.or_imm_r0(1);
    a.mov_b_store(0, 4); // start TMU0
    emit_wait_r64(&mut a, 1); // underflows while IMASK=14 -> must stay blocked!
    a.mov_l_load_disp(9, 1, 0);
    emit_record(&mut a, &mut names, "IRQ_TMU0_BLOCKED_HITS", 0); // expect 0
    // Drop IMASK from 14 -> 13 (0xD0): pending TMU0 prio 14 MUST fire immediately!
    a.stc_sr(0);
    a.mov_l_lit(1, !0x0000_00F0u32);
    a.and_reg(1, 0);
    a.or_imm_r0(0xD0);
    a.ldc_sr(0);
    a.nop();
    a.nop();
    a.mov_l_load_disp(9, 0, 0);
    emit_record(&mut a, &mut names, "IRQ_TMU0_INTEVT", 0); // expect 0x400
    a.mov_l_load_disp(9, 1, 0);
    emit_record(&mut a, &mut names, "IRQ_TMU0_HITS", 0); // expect 1

    // 11.2: SLEEP wakeup with SR.BL=1 (IRQ wakes SLEEP, defers vectoring until BL=0!)
    emit_irq_clear(&mut a);
    a.mov_l_lit(4, 0xA449_0004);
    a.mov_b_load(4, 0);
    a.and_imm_r0(0xFE);
    a.mov_b_store(0, 4);
    a.mov_l_lit(5, 0xA449_0008);
    a.mov_l_lit(0, 0x000F_FFFF);
    a.mov_l_store(0, 5);
    a.mov_l_lit(0, 3000); // ~0.8 ms at Pphi/4
    a.mov_l_store_disp(0, 5, 1);
    a.mov_l_lit(6, 0xA449_0010);
    a.mov_imm(0, 0x20);
    a.mov_w_store(0, 6);
    // Set SR.BL = 1 (with IMASK = 13), start TMU0, execute SLEEP!
    a.stc_sr(0);
    a.mov_l_lit(1, 0x1000_0000);
    a.or_reg(1, 0);
    a.ldc_sr(0);
    a.mov_b_load(4, 0);
    a.or_imm_r0(1);
    a.mov_b_store(0, 4); // start TMU0
    a.sleep();
    // Immediately after waking from SLEEP while BL is STILL 1: HITS must be 0!
    a.mov_l_load_disp(9, 1, 0);
    emit_record(&mut a, &mut names, "IRQ_SLEEP_BL1_BEFORE", 0); // expect 0
    // Clear SR.BL = 0 -> deferred IRQ MUST vector immediately!
    a.stc_sr(0);
    a.mov_l_lit(1, !0x1000_0000u32);
    a.and_reg(1, 0);
    a.ldc_sr(0);
    a.nop();
    a.nop();
    a.mov_l_load_disp(9, 1, 0);
    emit_record(&mut a, &mut names, "IRQ_SLEEP_BL1_AFTER", 0); // expect 1
    a.mov_l_load_disp(9, 0, 0);
    emit_record(&mut a, &mut names, "IRQ_SLEEP_BL1_INTEVT", 0); // expect 0x400
    // Stop TMU0 cleanly
    a.mov_l_lit(4, 0xA449_0004);
    a.mov_b_load(4, 0);
    a.and_imm_r0(0xFE);
    a.mov_b_store(0, 4);

    // 11.3: RTC Periodic IRQ (PES=1 -> 1/256s, INTEVT=0xAA0)
    emit_irq_clear(&mut a);
    a.mov_l_lit(4, 0xA408_0028); // IPRK: bits 15..12 = 14
    a.mov_w_load(4, 0);
    a.mov_l_lit(1, 0x0FFF);
    a.and_reg(1, 0);
    a.mov_l_lit(1, 0xE000);
    a.or_reg(1, 0);
    a.mov_w_store(0, 4);
    a.mov_l_lit(4, 0xA408_00E8); // IMCR10: unmask PRI (bit 1 = 0x02)
    a.mov_imm(0, 0x02);
    a.mov_b_store(0, 4);
    a.mov_l_lit(4, 0xA413_FEDE); // RCR2: PES=1 (0x10), clear PEF
    a.mov_b_load(4, 0);
    a.and_imm_r0(0x0F);
    a.or_imm_r0(0x10);
    a.mov_b_store(0, 4);
    emit_wait_r64(&mut a, 2); // 1/64s = 4 periodic ticks -> guaranteed fire!
    a.mov_l_load_disp(9, 0, 0);
    emit_record(&mut a, &mut names, "IRQ_RTC_PRI_INTEVT", 0); // expect 0xAA0
    a.mov_l_load_disp(9, 1, 0);
    emit_record(&mut a, &mut names, "IRQ_RTC_PRI_HITS", 0); // expect 1

    // 11.4: ETMU0 Underflow IRQ (INTEVT=0x9E0)
    emit_irq_clear(&mut a);
    a.mov_l_lit(4, 0xA408_0024); // ETMU0 IPR: bits 15..12 = 14
    a.mov_w_load(4, 0);
    a.mov_l_lit(1, 0x0FFF);
    a.and_reg(1, 0);
    a.mov_l_lit(1, 0xE000);
    a.or_reg(1, 0);
    a.mov_w_store(0, 4);
    a.mov_l_lit(4, 0xA408_00D8); // IMCR6: unmask ETMU0 (bit 3 = 0x08)
    a.mov_imm(0, 0x08);
    a.mov_b_store(0, 4);
    a.mov_l_lit(5, 0xA44D_0030);
    a.mov_imm(0, 0);
    a.mov_b_store(0, 5); // TSTR = 0
    a.mov_l_lit(0, 0x000F_FFFF);
    a.mov_l_store_disp(0, 5, 1); // TCOR
    a.mov_imm(0, 16);
    a.mov_l_store_disp(0, 5, 2); // TCNT = 16 (~0.5ms @ 32kHz)
    a.mov_l_lit(4, 0xA44D_003C);
    a.mov_imm(0, 1);
    a.mov_b_store(0, 4); // TCR: UNIE=1, UNF=0
    a.mov_b_store(0, 5); // TSTR = 1
    emit_wait_r64(&mut a, 2);
    a.mov_imm(0, 0);
    a.mov_b_store(0, 5); // ensure stopped
    a.mov_b_store(0, 4);
    a.mov_l_load_disp(9, 0, 0);
    emit_record(&mut a, &mut names, "IRQ_ETMU0_INTEVT", 0); // expect 0x9E0
    a.mov_l_load_disp(9, 1, 0);
    emit_record(&mut a, &mut names, "IRQ_ETMU0_HITS", 0); // expect 1

    // Restore TMU TSTR, RCR2, IMR10, IMR6, IMR4, IPRs, MSTPCR0, GBR, VBR, SR
    // First raise IMASK=15 while restoring registers
    a.stc_sr(0);
    a.or_imm_r0(0xF0);
    a.ldc_sr(0);
    a.mov_l_load_postinc(15, 0);
    a.mov_l_lit(4, 0xA449_0004);
    a.mov_b_store(0, 4); // TSTR
    a.mov_l_load_postinc(15, 0);
    a.mov_l_lit(4, 0xA413_FEDE);
    a.mov_b_store(0, 4); // RCR2
    // Restore IMR10, IMR6, IMR4 (set mask bits via IMR, clear bits via IMCR!)
    for &(imr_addr, imcr_addr) in &[
        (0xA408_00A8u32, 0xA408_00E8u32), // IMR10
        (0xA408_0098, 0xA408_00D8),       // IMR6
        (0xA408_0090, 0xA408_00D0),       // IMR4
    ] {
        a.mov_l_load_postinc(15, 1); // saved IMR byte
        a.mov_l_lit(4, imcr_addr);
        a.mov_imm(0, -1);
        a.mov_b_store(0, 4); // clear all
        a.mov_l_lit(4, imr_addr);
        a.mov_b_store(1, 4); // set saved bits
    }
    for &addr in &[0xA408_0024u32, 0xA408_0028, 0xA408_0000] {
        a.mov_l_load_postinc(15, 0);
        a.mov_l_lit(4, addr);
        a.mov_w_store(0, 4);
    }
    a.mov_l_load_postinc(15, 0);
    a.mov_l_lit(4, 0xA415_0030);
    a.mov_l_store(0, 4); // restore MSTPCR0
    a.mov_l_load_postinc(15, 0);
    a.ldc_gbr(0);
    a.mov_l_load_postinc(15, 0);
    a.ldc_vbr(0);
    a.mov_l_load_postinc(15, 0);
    a.ldc_sr(0);

    // ---- Section 12: CMT5 All Dividers (CKS=4,6,7) & MSTPCR0 Module-Stop Gating ----
    a.mov_l_lit(4, 0xA415_0030);
    a.mov_l_load(4, 13); // r13 = saved MSTPCR0
    a.mov_l_lit(0, !((1u32 << 21) | (1u32 << 14)));
    a.and_reg(13, 0);
    a.mov_l_store(0, 4);

    a.mov_l_lit(4, 0xA44A_0000);
    a.mov_l_lit(5, 0xA44A_0060);
    a.mov_w_load(4, 0);
    a.extu_w(0, 0);
    a.mov_l_push(0, 15);
    a.mov_w_load(5, 0);
    a.extu_w(0, 0);
    a.mov_l_push(0, 15);
    a.mov_l_load_disp(5, 1, 0);
    a.mov_l_push(0, 15);
    a.mov_l_load_disp(5, 2, 0);
    a.mov_l_push(0, 15);

    for &(label, cks) in &[
        ("CMT5_RATE_CLK4_31MS", 4i8),
        ("CMT5_RATE_CLK6_31MS", 6i8),
        ("CMT5_RATE_CLK7_31MS", 7i8),
    ] {
        a.mov_imm(0, 0);
        a.mov_w_store(0, 4);
        a.mov_imm(0, cks);
        a.mov_w_store(0, 5);
        a.mov_imm(0, 0);
        a.mov_l_store_disp(0, 5, 1);
        a.mov_imm(0, -1);
        a.mov_l_store_disp(0, 5, 2);
        let le = a.uid("c_edge");
        let lw = a.uid("c_wait");
        a.mov_b_load(10, 6);
        a.extu_b(6, 6);
        a.label(&le);
        a.mov_b_load(10, 7);
        a.extu_b(7, 7);
        a.cmp_eq(6, 7);
        a.bt(&le);
        a.mov_imm(0, 0x20);
        a.mov_w_store(0, 4);
        a.mov_imm(9, 4); // 4 R64CNT ticks = 31.25 ms
        a.label(&lw);
        a.mov_b_load(10, 0);
        a.extu_b(0, 0);
        a.sub_reg(7, 0);
        a.and_imm_r0(0x7F);
        a.cmp_hs(9, 0);
        a.bf(&lw);
        a.mov_imm(0, 0);
        a.mov_w_store(0, 4);
        a.mov_l_load_disp(5, 1, 1);
        emit_record(&mut a, &mut names, label, 1);
    }

    // MSTPCR0 bit 14 = 1 (CMT module-stopped): does CMT5 count 0 ticks?
    a.mov_imm(0, 0);
    a.mov_w_store(0, 4);
    a.mov_imm(0, 5);
    a.mov_w_store(0, 5);
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 5, 1);
    a.mov_imm(0, -1);
    a.mov_l_store_disp(0, 5, 2);
    a.mov_imm(0, 0x20);
    a.mov_w_store(0, 4); // start CMT5 BEFORE stopping clock
    a.mov_l_lit(6, 0xA415_0030);
    a.mov_l_load(6, 0);
    a.mov_l_lit(1, 1u32 << 14);
    a.or_reg(1, 0);
    a.mov_l_store(0, 6); // MSTPCR0 bit 14 = 1 (stop CMT!)
    emit_wait_r64(&mut a, 2);
    a.mov_l_lit(6, 0xA415_0030);
    a.mov_l_load(6, 0);
    a.mov_l_lit(1, !(1u32 << 14));
    a.and_reg(1, 0);
    a.mov_l_store(0, 6); // ungate CMT so we can read CMCNT5 cleanly
    a.mov_imm(0, 0);
    a.mov_w_store(0, 4);
    a.mov_l_load_disp(5, 1, 1);
    emit_record(&mut a, &mut names, "MSTPCR0_STOP_CMT5_DELTA", 1);

    // Restore CMT5
    a.mov_l_load_postinc(15, 0);
    a.mov_l_store_disp(0, 5, 2);
    a.mov_l_load_postinc(15, 0);
    a.mov_l_store_disp(0, 5, 1);
    a.mov_l_load_postinc(15, 0);
    a.mov_w_store(0, 5);
    a.mov_l_load_postinc(15, 0);
    a.mov_w_store(0, 4);

    // MSTPCR0 bit 21 = 1 (TMU module-stopped): does TMU0 count 0 ticks?
    a.mov_l_lit(4, 0xA449_0004);
    a.mov_b_load(4, 11);
    a.extu_b(11, 11);
    a.mov_imm(0, -2);
    a.and_reg(11, 0);
    a.mov_b_store(0, 4);
    a.mov_l_lit(5, 0xA449_0008);
    a.mov_l_load(5, 0);
    a.mov_l_push(0, 15);
    a.mov_l_load_disp(5, 1, 0);
    a.mov_l_push(0, 15);
    a.mov_l_lit(6, 0xA449_0010);
    a.mov_w_load(6, 0);
    a.extu_w(0, 0);
    a.mov_l_push(0, 15);

    a.mov_imm(0, -1);
    a.mov_l_store(0, 5);
    a.mov_l_store_disp(0, 5, 1);
    a.mov_imm(0, 0);
    a.mov_w_store(0, 6); // TPSC=0 (Pphi/4)
    a.mov_imm(0, 1);
    a.or_reg(11, 0);
    a.mov_b_store(0, 4); // start TMU0
    a.mov_l_lit(7, 0xA415_0030);
    a.mov_l_load(7, 0);
    a.mov_l_lit(1, 1u32 << 21);
    a.or_reg(1, 0);
    a.mov_l_store(0, 7); // MSTPCR0 bit 21 = 1 (stop TMU!)
    emit_wait_r64(&mut a, 2);
    a.mov_l_lit(7, 0xA415_0030);
    a.mov_l_load(7, 0);
    a.mov_l_lit(1, !(1u32 << 21));
    a.and_reg(1, 0);
    a.mov_l_store(0, 7); // ungate TMU
    a.mov_imm(0, -2);
    a.and_reg(11, 0);
    a.mov_b_store(0, 4); // stop TMU0
    a.mov_l_load_disp(5, 1, 1);
    a.mov_imm(0, -1);
    a.sub_reg(1, 0);
    emit_record(&mut a, &mut names, "MSTPCR0_STOP_TMU0_DELTA", 0);

    // Restore TMU0 & MSTPCR0
    a.mov_l_lit(6, 0xA449_0010);
    a.mov_l_load_postinc(15, 0);
    a.mov_w_store(0, 6);
    a.mov_l_load_postinc(15, 0);
    a.mov_l_store_disp(0, 5, 1);
    a.mov_l_load_postinc(15, 0);
    a.mov_l_store(0, 5);
    a.mov_b_store(11, 4);
    a.mov_l_store(13, 7); // restore MSTPCR0

    // ---- Section 13: QACR0 Readback & DMAC0 Advanced Modes ----
    // Test whether QACR0 (0xFF00_0038) is even writable/implemented on SH7305 silicon!
    a.mov_l_lit(4, 0xFF00_0038);
    a.mov_l_load(4, 11); // saved QACR0
    a.mov_imm(0, 0x08);
    a.mov_l_store(0, 4);
    a.mov_l_load(4, 0);
    emit_record(&mut a, &mut names, "CCN_QACR0_READBACK", 0);
    a.mov_l_store(11, 4);

    // Save DMAOR & DMAC0
    a.mov_l_lit(4, 0xFE00_8060);
    a.mov_w_load(4, 0);
    a.extu_w(0, 0);
    a.mov_l_push(0, 15);
    a.mov_l_lit(5, 0xFE00_8020);
    for i in 0..4u16 {
        a.mov_l_load_disp(5, i, 0);
        a.mov_l_push(0, 15);
    }

    // r8 = 64B-aligned P2 dst, r9 = r8 + 64 (P2 src)
    a.mov_l_lit(8, OFF_DMA_BUF + 63);
    a.add_reg(14, 8);
    a.mov_l_lit(0, !63u32);
    a.and_reg(0, 8);
    a.mov_l_lit(0, 0x2000_0000);
    a.or_reg(0, 8);
    a.mov_reg(8, 9);
    a.add_imm(9, 64);

    for i in 0..8u32 {
        a.mov_l_lit(0, 0xDA00_0000 | (i << 16) | (0x1111 * (i + 1)));
        a.mov_l_store_disp(0, 9, i as u16);
        a.mov_imm(0, 0);
        a.mov_l_store_disp(0, 8, i as u16);
    }

    a.mov_l_lit(1, 0x1FFF_FFFF);
    a.mov_reg(9, 6);
    a.and_reg(1, 6); // src_phys
    a.mov_reg(8, 7);
    a.and_reg(1, 7); // dst_phys

    let emit_dmac_wait = |a: &mut Asm| {
        a.mov_l_lit(2, 50_000);
        let lp = a.uid("dm_p");
        let ld = a.uid("dm_d");
        a.label(&lp);
        a.mov_l_load_disp(5, 3, 0);
        a.mov_imm(3, 2);
        a.tst_reg(3, 0);
        a.bf(&ld);
        a.dt(2);
        a.bf(&lp);
        a.label(&ld);
    };

    // 13.1: DMAOR.DME = 0 -> DMAC0 must stay idle (no transfer!)
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 5, 3); // CHCR0 = 0
    a.mov_w_store(0, 4); // DMAOR = 0 (DME=0!)
    a.mov_l_store(6, 5);
    a.mov_l_store_disp(7, 5, 1);
    a.mov_imm(0, 4);
    a.mov_l_store_disp(0, 5, 2);
    a.mov_l_lit(0, 0x0000_5411);
    a.mov_l_store_disp(0, 5, 3);
    for _ in 0..16 {
        a.nop();
    }
    a.mov_l_load_disp(5, 3, 0);
    emit_record(&mut a, &mut names, "DMAC0_DME0_CHCR", 0);
    a.mov_l_load(8, 0);
    emit_record(&mut a, &mut names, "DMAC0_DME0_DST0", 0);

    // Enable DMAOR.DME = 1 for remaining DMAC0 tests
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 5, 3);
    a.mov_imm(0, 1);
    a.mov_w_store(0, 4); // DMAOR = 1

    // 13.2: Fixed-source fill (SM=0, DM=1, RS=4, TS=2, DE=1 -> 0x0000_4411, 4 longs)
    a.mov_imm(0, 0);
    for i in 0..4u16 {
        a.mov_l_store_disp(0, 8, i);
    }
    a.mov_l_store(6, 5);
    a.mov_l_store_disp(7, 5, 1);
    a.mov_imm(0, 4);
    a.mov_l_store_disp(0, 5, 2);
    a.mov_l_lit(0, 0x0000_4411);
    a.mov_l_store_disp(0, 5, 3);
    emit_dmac_wait(&mut a);
    a.mov_l_load(5, 0);
    a.sub_reg(6, 0);
    emit_record(&mut a, &mut names, "DMAC0_FILL_SAR_DELTA", 0); // expect 0
    a.mov_l_load(8, 0);
    emit_record(&mut a, &mut names, "DMAC0_FILL_DST0", 0);
    a.mov_l_load_disp(8, 3, 0);
    emit_record(&mut a, &mut names, "DMAC0_FILL_DST3", 0);

    // 13.3: Decrementing copy (SM=2, DM=2 -> 0x0000_A411, 4 longs starting at +12 down to +0)
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 5, 3);
    for i in 0..4u16 {
        a.mov_l_store_disp(0, 8, i);
    }
    a.mov_reg(6, 0);
    a.add_imm(0, 12);
    a.mov_l_store(0, 5); // SAR0 = src_phys + 12
    a.mov_reg(7, 0);
    a.add_imm(0, 12);
    a.mov_l_store_disp(0, 5, 1); // DAR0 = dst_phys + 12
    a.mov_imm(0, 4);
    a.mov_l_store_disp(0, 5, 2);
    a.mov_l_lit(0, 0x0000_A411);
    a.mov_l_store_disp(0, 5, 3);
    emit_dmac_wait(&mut a);
    a.mov_l_load(5, 0);
    a.sub_reg(6, 0); // expect -4 (0xFFFF_FFFC)
    emit_record(&mut a, &mut names, "DMAC0_DEC_SAR_DELTA", 0);
    a.mov_l_load(8, 0);
    emit_record(&mut a, &mut names, "DMAC0_DEC_DST0", 0);
    a.mov_l_load_disp(8, 3, 0);
    emit_record(&mut a, &mut names, "DMAC0_DEC_DST3", 0);

    // 13.4: 16-byte burst (TS=3 -> 0x0000_5419, TCR=1)
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 5, 3);
    for i in 0..4u16 {
        a.mov_l_store_disp(0, 8, i);
    }
    a.mov_l_store(6, 5);
    a.mov_l_store_disp(7, 5, 1);
    a.mov_imm(0, 1);
    a.mov_l_store_disp(0, 5, 2);
    a.mov_l_lit(0, 0x0000_5419);
    a.mov_l_store_disp(0, 5, 3);
    emit_dmac_wait(&mut a);
    a.mov_l_load_disp(5, 3, 0);
    emit_record(&mut a, &mut names, "DMAC0_BURST16_CHCR", 0);
    a.mov_l_load(8, 0);
    emit_record(&mut a, &mut names, "DMAC0_BURST16_DST0", 0);
    a.mov_l_load_disp(8, 3, 0);
    emit_record(&mut a, &mut names, "DMAC0_BURST16_DST3", 0);

    // 13.5: 32-byte burst (TS=4 -> bit 20=1 -> 0x0010_5401, TCR=1)
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 5, 3);
    for i in 0..8u16 {
        a.mov_l_store_disp(0, 8, i);
    }
    a.mov_l_store(6, 5);
    a.mov_l_store_disp(7, 5, 1);
    a.mov_imm(0, 1);
    a.mov_l_store_disp(0, 5, 2);
    a.mov_l_lit(0, 0x0010_5401);
    a.mov_l_store_disp(0, 5, 3);
    emit_dmac_wait(&mut a);
    a.mov_l_load_disp(5, 3, 0);
    emit_record(&mut a, &mut names, "DMAC0_BURST32_CHCR", 0);
    a.mov_l_load(8, 0);
    emit_record(&mut a, &mut names, "DMAC0_BURST32_DST0", 0);
    a.mov_l_load_disp(8, 7, 0);
    emit_record(&mut a, &mut names, "DMAC0_BURST32_DST7", 0);

    // Restore DMAC0 & DMAOR
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 5, 3);
    a.mov_l_load_postinc(15, 11); // saved CHCR0
    a.mov_l_load_postinc(15, 0);
    a.mov_l_store_disp(0, 5, 2);
    a.mov_l_load_postinc(15, 0);
    a.mov_l_store_disp(0, 5, 1);
    a.mov_l_load_postinc(15, 0);
    a.mov_l_store(0, 5);
    a.mov_l_store_disp(11, 5, 3);
    a.mov_l_load_postinc(15, 0);
    a.mov_w_store(0, 4);

    // ---- Section 14 & 15: Live UTLB (LDTLB + Dirty Fault + Purge) & Subtle CPU Edge Cases ----
    // Re-install our temporary P2 VBR (+0x100 & +0x400 handlers are still in OFF_VBR_BASE!)
    // with IMASK=15, BL=0, GBR=exc_p2!
    a.mov_l_lit(11, OFF_VBR_BASE);
    a.add_reg(14, 11);
    a.mov_l_lit(0, 0x2000_0000);
    a.or_reg(0, 11); // r11 = vbr_p2
    a.mov_l_lit(9, OFF_EXC_OUT);
    a.add_reg(14, 9);
    a.or_reg(0, 9); // r9 = exc_p2

    a.stc_sr(0);
    a.mov_l_push(0, 15);
    a.stc_vbr(0);
    a.mov_l_push(0, 15);
    a.stc_gbr(0);
    a.mov_l_push(0, 15);
    a.mov_l_lit(4, 0xFF00_0000); // save PTEH, PTEL, MMUCR
    a.mov_l_load(4, 0);
    a.mov_l_push(0, 15);
    a.mov_l_load_disp(4, 1, 0);
    a.mov_l_push(0, 15);
    a.mov_l_load_disp(4, 4, 0);
    a.mov_l_push(0, 15);

    emit_pretouch_code_pages(&mut a);
    a.stc_sr(0);
    a.mov_l_lit(1, !0x1000_0000u32);
    a.and_reg(1, 0);
    a.or_imm_r0(0xF0); // IMASK=15, BL=0
    a.ldc_sr(0);
    a.ldc_vbr(11);
    a.ldc_gbr(9);

    // 14.1: Find first unused (V==0) UTLB slot via 0xF600_0000 + idx*0x100
    a.mov_l_lit(4, 0xF600_0000);
    a.mov_imm(5, 0); // idx
    a.mov_imm(2, 64);
    a.label("find_utlb");
    a.mov_l_load(4, 0);
    a.mov_l_lit(1, 0x100); // V bit (bit 8)
    a.tst_reg(1, 0);
    a.bt("found_utlb");
    a.add_reg(1, 4); // +0x100
    a.add_imm(5, 1);
    a.dt(2);
    a.bf("find_utlb");
    a.label("found_utlb");
    emit_record(&mut a, &mut names, "UTLB_FOUND_FREE_LT64", 2); // non-zero means found!

    // Write magic 0xA1B2_C3D4 to r8 (dst_p2), map 1KB page 0x0071_0000 -> dst_phys & !0x3FF via LDTLB
    a.mov_l_lit(0, 0xA1B2_C3D4);
    a.mov_l_store(0, 8);
    // Point MMUCR.URC (bits 15..10) to our free slot r5!
    a.mov_l_lit(4, 0xFF00_0010);
    a.mov_l_load(4, 0);
    a.mov_l_lit(1, !(0x3Fu32 << 10));
    a.and_reg(1, 0);
    a.mov_reg(5, 1);
    a.shll8(1);
    a.shll2(1); // r5 << 10
    a.or_reg(1, 0);
    a.mov_l_store(0, 4); // MMUCR.URC = free_slot
    // PTEH = 0x0071_0000 | current_ASID
    a.mov_l_lit(4, 0xFF00_0000);
    a.mov_l_load(4, 6);
    a.mov_imm(0, 0xFFu8 as i8);
    a.extu_b(0, 0);
    a.and_reg(0, 6); // r6 = current ASID
    a.mov_l_lit(0, 0x0071_0000);
    a.or_reg(6, 0);
    a.mov_l_store(0, 4); // PTEH
    // PTEL = (dst_phys & 0x1FFF_FC00) | V(1<<8) | PR=3(3<<5) | SZ=0(1KB) | C=0 | D=0
    a.mov_reg(8, 0);
    a.mov_l_lit(1, 0x1FFF_FC00);
    a.and_reg(1, 0);
    a.mov_l_lit(1, (1 << 8) | (3 << 5));
    a.or_reg(1, 0);
    a.mov_l_store_disp(0, 4, 1); // PTEL
    a.ldtlb();
    for _ in 0..4 {
        a.nop();
    }

    // Virtual address matching dst_p2 inside the 1KB page: r7 = 0x0071_0000 | (dst_p2 & 0x3FF)
    a.mov_reg(8, 7);
    a.mov_l_lit(0, 0x3FF);
    a.and_reg(0, 7);
    a.mov_l_lit(0, 0x0071_0000);
    a.or_reg(0, 7);

    // 14.2: Read via newly mapped 1KB UTLB page -> expect 0xA1B2_C3D4
    a.mov_l_load(7, 0);
    emit_record(&mut a, &mut names, "UTLB_LDTLB_READ", 0);

    // 14.3: Write to clean (D=0) page -> must raise Initial Page Write (EXPEVT = 0x080)
    emit_exc_prep(&mut a, "utlb_ipw_resume");
    a.mov_l_lit(0, 0x5566_7788);
    a.mov_l_store(0, 7);
    a.label("utlb_ipw_resume");
    a.mov_l_load_disp(9, 0, 0);
    emit_record(&mut a, &mut names, "UTLB_INIT_WRITE_EXPEVT", 0); // expect 0x080
    a.mov_l_load_disp(9, 2, 0);
    a.cmp_eq(7, 0);
    a.movt(0);
    emit_record(&mut a, &mut names, "UTLB_INIT_WRITE_TEA_OK", 0); // expect 1

    // 14.4: Set D=1 via associative write to 0xF600_0080, write 0x5566_7788, read back via P2 r8
    a.mov_l_lit(4, 0xF600_0080);
    a.mov_l_lit(0, 0x0071_0000 | (1 << 9) | (1 << 8)); // VPN | D=1 | V=1
    a.or_reg(6, 0); // | ASID
    a.mov_l_store(0, 4);
    for _ in 0..4 {
        a.nop();
    }
    a.mov_l_lit(0, 0x5566_7788);
    a.mov_l_store(0, 7);
    a.mov_l_load(8, 0);
    emit_record(&mut a, &mut names, "UTLB_DIRTY_WRITE_VAL", 0); // expect 0x5566_7788

    // 14.5: Purge entry via associative write (V=0), read again -> must raise TLB Miss (EXPEVT=0x040)
    a.mov_l_lit(4, 0xF600_0080);
    a.mov_l_lit(0, 0x0071_0000); // V=0, D=0
    a.or_reg(6, 0);
    a.mov_l_store(0, 4);
    for _ in 0..4 {
        a.nop();
    }
    emit_exc_prep(&mut a, "utlb_miss_resume");
    a.mov_l_load(7, 0);
    a.label("utlb_miss_resume");
    a.mov_l_load_disp(9, 0, 0);
    emit_record(&mut a, &mut names, "UTLB_PURGE_MISS_EXPEVT", 0); // expect 0x040

    // ---- Section 15: Subtle SH-4A / SH4AL-DSP CPU Edge Cases ----
    // 15.1: Implemented SR bitmask (MD=1, RB=0, BL=0, all other bits written 1 -> read back!)
    a.stc_sr(6);
    a.mov_l_lit(0, 0x4FFF_FFF3);
    a.ldc_sr(0);
    a.stc_sr(1);
    a.ldc_sr(6); // restore SR immediately
    emit_record(&mut a, &mut names, "CPU_SR_VALID_MASK", 1);

    // 15.2: MOV.L r6, @-r6 (same register n==m: does hardware write old_r6 or old_r6-4?)
    a.mov_l_lit(6, OFF_SCRATCH + 16);
    a.add_reg(14, 6);
    a.mov_l_lit(0, 0x2000_0000);
    a.or_reg(0, 6); // r6 = p2_scratch + 16
    a.mov_reg(6, 7); // r7 = old_r6
    a.mov_l_push(6, 6); // MOV.L r6, @-r6
    a.mov_l_load(6, 0); // value written to [old_r6 - 4]
    a.sub_reg(7, 0); // 0 if original r6 written, 0xFFFF_FFFC if r6-4 written!
    emit_record(&mut a, &mut names, "CPU_MOVL_PUSH_SELF_DIFF", 0);

    // 15.3: MOV.L @r6+, r6 (same register n==m: loaded value must win!)
    a.mov_l_lit(0, 0x1357_9BDF);
    a.mov_l_store(0, 6);
    a.mov_l_load_postinc(6, 6); // MOV.L @r6+, r6
    emit_record(&mut a, &mut names, "CPU_MOVL_POP_SELF_VAL", 6);

    // 15.4: Unaligned MOV.L r0, @-r7 -> r7 must NOT be modified on address error!
    a.mov_l_lit(6, OFF_SCRATCH);
    a.add_reg(14, 6);
    a.mov_l_lit(0, 0x2000_0000);
    a.or_reg(0, 6); // r6 = p2_scratch (4B aligned)
    a.mov_reg(6, 7);
    a.add_imm(7, 5); // r7 = p2_scratch + 5 (unaligned!)
    emit_exc_prep(&mut a, "unalign_push_resume");
    a.mov_l_push(0, 7); // faults with EXPEVT=0x100
    a.label("unalign_push_resume");
    a.mov_reg(7, 0);
    a.sub_reg(6, 0); // expect 5 (not 1!)
    emit_record(&mut a, &mut names, "CPU_UNALIGN_PUSH_R7_OFF", 0);

    // 15.5: Unaligned MOV.L @r7+, r0 -> r7 must NOT be modified on address error!
    a.mov_reg(6, 7);
    a.add_imm(7, 1); // r7 = p2_scratch + 1
    emit_exc_prep(&mut a, "unalign_pop_resume");
    a.mov_l_load_postinc(7, 0); // faults with EXPEVT=0x0E0
    a.label("unalign_pop_resume");
    a.mov_reg(7, 0);
    a.sub_reg(6, 0); // expect 1 (not 5!)
    emit_record(&mut a, &mut names, "CPU_UNALIGN_POP_R7_OFF", 0);

    // 15.6: MOVLI.L -> TRAPA #0x42 -> MOVCO.L (exception/RTE must clear LL reservation!)
    a.mov_l_lit(0, 0x2244_6688);
    a.mov_l_store(0, 6);
    a.movli_l(6);
    emit_exc_prep(&mut a, "llsc_trapa_resume");
    a.trapa(0x42);
    a.label("llsc_trapa_resume");
    a.mov_l_lit(0, 0x9999_9999);
    a.movco_l(6);
    a.movt(1);
    emit_record(&mut a, &mut names, "CPU_LLSC_TRAPA_T", 1); // expect 0
    a.mov_l_load(6, 0);
    emit_record(&mut a, &mut names, "CPU_LLSC_TRAPA_MEM", 0); // expect 0x2244_6688

    // 15.7: Probe whether STS TBR, r0 (0x004A) and 0xF000 execute or trap as illegal (0x180)
    emit_exc_prep(&mut a, "sts_tbr_resume");
    a.emit(0x004A); // STS TBR, r0
    a.label("sts_tbr_resume");
    a.mov_l_load_disp(9, 0, 0);
    emit_record(&mut a, &mut names, "CPU_STS_TBR_EXPEVT", 0);

    emit_exc_prep(&mut a, "op_f000_resume");
    a.emit(0xF000); // FPU / DSP opcode
    a.label("op_f000_resume");
    a.mov_l_load_disp(9, 0, 0);
    emit_record(&mut a, &mut names, "CPU_OP_F000_EXPEVT", 0);

    // Restore MMUCR, PTEL, PTEH, GBR, VBR, SR
    a.mov_l_lit(4, 0xFF00_0000);
    a.mov_l_load_postinc(15, 0);
    a.mov_l_store_disp(0, 4, 4); // MMUCR
    a.mov_l_load_postinc(15, 0);
    a.mov_l_store_disp(0, 4, 1); // PTEL
    a.mov_l_load_postinc(15, 0);
    a.mov_l_store(0, 4); // PTEH
    a.mov_l_load_postinc(15, 0);
    a.ldc_gbr(0);
    a.mov_l_load_postinc(15, 0);
    a.ldc_vbr(0);
    a.mov_l_load_postinc(15, 0);
    a.ldc_sr(0);

    // Patch FIELD_COUNT at buffer[12..16]
    let total_fields = names.len() as u32;
    assert!(
        (total_fields as usize) * 4 <= PROBE_BUF_SIZE,
        "probe buffer overflow: {total_fields} words"
    );
    a.mov_reg(14, 1);
    a.add_imm(1, 12);
    a.mov_l_lit(0, total_fields);
    a.mov_l_store(0, 1);

    // ---- Section 6: Write \\fls0\PROBE.BIN (2048 bytes) via Bfile syscalls ----
    // Copy UTF-16BE path string from code/data pool into stack RAM at r14 + OFF_PATH
    let path_vaddr_placeholder = a.uid("path_data");
    a.mov_l_lit(1, OFF_PATH);
    a.add_reg(14, 1); // r1 = dst path in RAM
    // Load address of path_data via literal (computed after we know code size; simpler: use a small helper!)
    // Actually we can write the 17 UTF-16BE code units directly as 9 u32 words to RAM! Zero relocation!
    let path_str = "\\\\fls0\\PROBE.BIN";
    let mut path_u16: Vec<u16> = path_str.encode_utf16().collect();
    path_u16.push(0); // null terminator
    if !path_u16.len().is_multiple_of(2) {
        path_u16.push(0);
    }
    for &pair in path_u16.as_chunks::<2>().0 {
        let word = ((pair[0] as u32) << 16) | (pair[1] as u32);
        a.mov_l_lit(0, word);
        a.mov_l_store(0, 1);
        a.add_imm(1, 4);
    }
    let _ = path_vaddr_placeholder;

    // Store file size (PROBE_BUF_SIZE = 0x800) at r14 + OFF_SIZE
    a.mov_l_lit(6, OFF_SIZE);
    a.add_reg(14, 6);
    a.mov_l_lit(0, PROBE_BUF_SIZE as u32);
    a.mov_l_store(0, 6);

    // r11 = path ptr in RAM (r14 + OFF_PATH)
    a.mov_l_lit(11, OFF_PATH);
    a.add_reg(14, 11);

    // 1) Bfile_DeleteEntry(path) (ignore error if file doesn't exist)
    a.mov_reg(11, 4);
    a.bsr("sys_bfile_delete");
    a.nop();

    // 2) Bfile_CreateEntry(path, 1, &size)
    a.mov_reg(11, 4);
    a.mov_imm(5, 1);
    a.mov_l_lit(6, OFF_SIZE);
    a.add_reg(14, 6);
    a.bsr("sys_bfile_create");
    a.nop();
    a.mov_reg(0, 10);
    a.cmp_pz(10);
    a.bf("show_status");

    // 3) handle = Bfile_OpenFile(path, 2, 0)
    a.mov_reg(11, 4);
    a.mov_imm(5, 2);
    a.mov_imm(6, 0);
    a.bsr("sys_bfile_open");
    a.nop();
    a.mov_reg(0, 10);
    a.cmp_pz(10);
    a.bf("show_status");

    // 4) Bfile_WriteFile(handle, r14, PROBE_BUF_SIZE)
    a.mov_reg(10, 4);
    a.mov_reg(14, 5);
    a.mov_l_lit(6, PROBE_BUF_SIZE as u32);
    a.bsr("sys_bfile_write");
    a.nop();
    a.mov_reg(0, 9); // save write result

    // 5) Bfile_CloseFile(handle)
    a.mov_reg(10, 4);
    a.bsr("sys_bfile_close");
    a.nop();
    a.mov_reg(9, 10); // r10 = final status (>= 0 means OK)

    // ---- Section 7: Display simple visual status on VRAM and wait for key ----
    a.label("show_status");
    // GetVRAMAddress() -> r13
    a.bsr("sys_get_vram");
    a.nop();
    a.mov_reg(0, 13);

    // Clear 1024-byte VRAM using byte stores (GetVRAMAddress() can be unaligned!)
    a.mov_reg(13, 1);
    a.mov_l_lit(2, 1024);
    a.mov_imm(0, 0);
    a.label("clr_vram");
    a.mov_b_store(0, 1);
    a.add_imm(1, 1);
    a.dt(2);
    a.bf("clr_vram");

    // Draw horizontal banner: solid bar (0xFF) if r10 >= 0 (OK), striped (0xAA) if Bfile error!
    a.cmp_pz(10);
    a.bf("draw_err");
    a.mov_imm(0, -1); // 0xFF
    a.bra("draw_pattern");
    a.nop();
    a.label("draw_err");
    a.mov_imm(0, 0xAAu8 as i8);
    a.label("draw_pattern");
    a.mov_reg(13, 1);
    a.mov_l_lit(3, 20 * 16);
    a.add_reg(3, 1);
    a.mov_l_lit(2, 24 * 16); // 24 rows * 16 bytes/row
    a.label("draw_box");
    a.mov_b_store(0, 1);
    a.add_imm(1, 1);
    a.dt(2);
    a.bf("draw_box");

    // Wait for GetKey(&key) loop (GetKey automatically flushes VRAM to LCD and handles [MENU] exit!)
    a.label("wait_key");
    a.mov_l_lit(4, OFF_KEY);
    a.add_reg(14, 4);
    a.bsr("sys_get_key");
    a.nop();
    a.bra("wait_key");
    a.nop();

    // ---- Casio OS Syscall Trampolines (exact IDs verified from ROMDUMP.g1a) ----
    a.flush_lits_raw();
    for &(label, syscall_id) in &[
        ("sys_get_vram", 0x0135u32),
        ("sys_get_key", 0x090F),
        ("sys_bfile_open", 0x042C),
        ("sys_bfile_close", 0x042D),
        ("sys_bfile_create", 0x0434),
        ("sys_bfile_write", 0x0435),
        ("sys_bfile_delete", 0x0439),
    ] {
        a.label(label);
        a.mov_l_lit(2, 0x8001_0070);
        a.mov_l_lit(0, syscall_id);
        a.jmp(2);
        a.nop();
        a.flush_lits_raw();
    }

    let code = a.finish();

    // ---- Build 512-byte G1A header + code ----
    let total_size = (0x200 + code.len()) as u32;
    let mut g1a = vec![0u8; 0x200 + code.len()];

    // First 0x20 bytes are inverted (XOR 0xFF) on disk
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

    // Standard raw metadata fields
    g1a[0x20..0x26].copy_from_slice(b"@PROBE");
    g1a[0x2B] = 0x01;
    g1a[0x30..0x3A].copy_from_slice(b"01.00.0000");
    g1a[0x3C..0x4A].copy_from_slice(b"2026.1221.0000");
    // Simple crisp 30x18 icon (bordered "P" box at 0x4C..0x94)
    for row in 0..18usize {
        let off = 0x4C + row * 4;
        let bits: u32 = match row {
            0 | 17 => 0xFFFF_FFFC,
            1 | 16 => 0x8000_0004,
            4 | 5 => 0x83FF_0004,
            6..=8 => 0x8303_0004,
            9 | 10 => 0x83FF_0004,
            11..=14 => 0x8300_0004,
            _ => 0x8000_0004,
        };
        g1a[off..off + 4].copy_from_slice(&bits.to_be_bytes());
    }
    g1a[0x1F0..0x1F4].copy_from_slice(&total_size.to_be_bytes());
    g1a[0x200..].copy_from_slice(&code);

    // G1A header checksum at 0x16..0x18 (inverted): 16-bit big-endian sum of 8 words at 0x300..0x310
    if g1a.len() >= 0x310 {
        let sum: u16 = (0x300..0x310).step_by(2).fold(0u16, |acc, off| {
            acc.wrapping_add(u16::from_be_bytes([g1a[off], g1a[off + 1]]))
        });
        let raw_cksum = (!sum).to_be_bytes();
        g1a[0x16] = raw_cksum[0];
        g1a[0x17] = raw_cksum[1];
    }

    let _ = G1A_CODE_VADDR;
    (g1a, names)
}

fn parse_probe_bin(data: &[u8]) -> Result<Vec<u32>, String> {
    if data.len() < 16 {
        return Err(format!("PROBE.BIN too short ({} bytes)", data.len()));
    }
    let words: Vec<u32> = data
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&c| u32::from_be_bytes(c))
        .collect();
    if words[0] != PROBE_MAGIC_HI || words[1] != PROBE_MAGIC_LO {
        return Err(format!("bad magic: 0x{:08X} 0x{:08X}", words[0], words[1]));
    }
    if words[2] != PROBE_VERSION {
        return Err(format!("unsupported version {}", words[2]));
    }
    let count = words[3] as usize;
    if count > words.len() {
        return Err(format!("count {count} exceeds {} words", words.len()));
    }
    Ok(words[..count].to_vec())
}

fn run_in_emulator(rom_path: &str, g1a_path: &str, out_path: &str) {
    let mut rom = fs::read(rom_path).unwrap_or_else(|e| panic!("read {rom_path}: {e}"));
    let probe_g1a = fs::read(g1a_path).unwrap_or_else(|e| panic!("read {g1a_path}: {e}"));

    // Locate @PHYSIUM in Storage Memory (0x270000.., launched by KEY_I) and swap its image in-memory.
    let needle = b"@PHYSIUM";
    let rel_pos = rom[0x27_0000..]
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("could not find @PHYSIUM add-in inside Storage Memory to inject PROBE.g1a");
    let g1a_off = 0x27_0000 + rel_pos - 0x20;
    let orig_size = u32::from_be_bytes([
        rom[g1a_off + 0x1F0],
        rom[g1a_off + 0x1F1],
        rom[g1a_off + 0x1F2],
        rom[g1a_off + 0x1F3],
    ]) as usize;
    assert!(
        probe_g1a.len() <= orig_size,
        "PROBE.g1a ({}) exceeds @PHYSIUM slot ({orig_size})",
        probe_g1a.len()
    );
    // Keep the Storage Memory file size consistent with @PHYSIUM's existing fls0 directory entry
    // by padding the in-memory copy to orig_size and updating header size bytes accordingly.
    let mut padded = probe_g1a.clone();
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
    let tap = |m: &mut Machine, key: (u8, u8), settle: usize| {
        m.set_key(key.0, key.1, true);
        step_frames(m, 3);
        m.set_key(key.0, key.1, false);
        step_frames(m, settle);
    };

    // Cold boot to Main Menu (full 2.35 MB uncached P2 ROM checksum takes ~150 frames on real silicon)
    let mut fb = [0u8; 1024];
    for _ in 0..240 {
        step_frames(&mut m, 1);
        m.copy_framebuffer(&mut fb);
        let lit: u32 = fb.iter().map(|b| b.count_ones()).sum();
        if m.cpu.sleeping && m.bus.lcd.is_on() && lit > 200 {
            break;
        }
    }
    m.copy_framebuffer(&mut fb);
    let lit: u32 = fb.iter().map(|b| b.count_ones()).sum();
    if !m.bus.lcd.is_on() || lit <= 200 {
        tap(&mut m, (0, 0), 45); // AC/ON
    } else {
        step_frames(&mut m, 15);
    }

    // Launch slot I (@PHYSIUM -> replaced with PROBE.g1a), allow up to 360 frames (~6s)
    const KEY_I: (u8, u8) = (5, 4);
    m.set_key(KEY_I.0, KEY_I.1, true);
    step_frames(&mut m, 3);
    m.set_key(KEY_I.0, KEY_I.1, false);
    for _frame in 0..360 {
        let cyc = m.cpu_hz() / 60;
        m.step_cycles(cyc);
        m.copy_framebuffer(&mut fb);
        if m.cpu.sleeping && (fb[24 * 16 + 4] == 0xFF || fb[24 * 16 + 4] == 0xAA) {
            break;
        }
    }

    // Verify status banner on row 24 (0xFF = OK, 0xAA = Bfile error)
    m.copy_framebuffer(&mut fb);
    let banner_byte = fb[24 * 16 + 4];
    println!(
        "Emulator PROBE.g1a finished: PC=0x{:08X} SLEEP={} banner=0x{banner_byte:02X} ({})",
        m.cpu.pc,
        m.cpu.sleeping,
        if banner_byte == 0xFF {
            "OK"
        } else if banner_byte == 0xAA {
            "BFILE_ERR"
        } else {
            "UNKNOWN"
        }
    );
    if banner_byte != 0xFF {
        eprintln!(
            "DIAG: EXPEVT=0x{:X} INTEVT=0x{:X} TEA=0x{:08X} SPC=0x{:08X} PC=0x{:08X} PR=0x{:08X} R12=0x{:08X} R14=0x{:08X} R15=0x{:08X}",
            m.bus.expevt,
            m.bus.intevt,
            m.bus.tea,
            m.cpu.spc,
            m.cpu.pc,
            m.cpu.pr,
            m.cpu.r[12],
            m.cpu.r[14],
            m.cpu.r[15]
        );
        for y in 0..64 {
            let mut row = String::with_capacity(128);
            for x in 0..128 {
                let on = (fb[y * 16 + (x >> 3)] & (0x80 >> (x & 7))) != 0;
                row.push(if on { '#' } else { ' ' });
            }
            eprintln!("{y:02}: |{row}|");
        }
    }
    assert_eq!(
        banner_byte, 0xFF,
        "PROBE.g1a did not report OK banner (got 0x{banner_byte:02X})"
    );

    // Extract PROBE.BIN payload directly from emulated NOR Flash (Storage Memory 0x270000..0x3F0000)
    let flash = m.export_flash();
    let magic = b"SH7305PR";
    let pos = flash[0x27_0000..]
        .windows(magic.len())
        .position(|w| w == magic)
        .map(|p| 0x27_0000 + p)
        .expect("PROBE.BIN (SH7305PR) not found in emulated flash Storage Memory!");
    let payload = &flash[pos..pos + PROBE_BUF_SIZE];
    fs::write(out_path, payload).unwrap_or_else(|e| panic!("write {out_path}: {e}"));
    println!("Extracted {PROBE_BUF_SIZE}-byte PROBE.BIN from flash @ 0x{pos:06X} -> {out_path}");
}

fn dump_probe(path: &str, names: &[String]) {
    let data = fs::read(path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    let words = parse_probe_bin(&data).unwrap_or_else(|e| panic!("{path}: {e}"));
    for (i, &w) in words.iter().enumerate() {
        let name = names.get(i).map(String::as_str).unwrap_or("UNKNOWN");
        println!("  [{i:03}] {name:<32} = 0x{w:08X} ({w})");
    }
}

fn diff_probes(real_path: &str, emu_path: &str, names: &[String]) {
    let real_words = parse_probe_bin(&fs::read(real_path).expect("read real")).expect("parse real");
    let emu_words = parse_probe_bin(&fs::read(emu_path).expect("read emu")).expect("parse emu");
    let n = real_words.len().min(emu_words.len());
    let mut diffs = 0usize;
    println!("Comparing {n} probe fields: REAL ({real_path}) vs EMU ({emu_path})");
    println!("{:-<90}", "");
    for i in 0..n {
        let name = names.get(i).map(String::as_str).unwrap_or("UNKNOWN");
        let r = real_words[i];
        let e = emu_words[i];
        if r != e {
            diffs += 1;
            let extra = if (name.starts_with("BENCH_") || name.contains("_RATE_")) && r > 0 {
                format!("  (emu/real = {:.2}x)", (e as f64) / (r as f64))
            } else {
                String::new()
            };
            println!(
                "DIFF [{i:03}] {name:<32} REAL=0x{r:08X} ({r:>10})  EMU=0x{e:08X} ({e:>10}){extra}"
            );
        }
    }
    println!("{:-<90}", "");
    println!(
        "Summary: {} matched, {diffs} differed (out of {n})",
        n - diffs
    );
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let (g1a, names) = build_probe_g1a();
    match args.get(1).map(String::as_str) {
        Some("build") => {
            let out = args.get(2).map(String::as_str).unwrap_or("PROBE.g1a");
            fs::write(out, &g1a).unwrap_or_else(|e| panic!("write {out}: {e}"));
            println!(
                "Built {out} ({} bytes, {} probe fields)",
                g1a.len(),
                names.len()
            );
        }
        Some("run") => {
            let rom = args
                .get(2)
                .expect("usage: run <rom.bin> <probe.g1a> <out.bin>");
            let g1a_path = args
                .get(3)
                .expect("usage: run <rom.bin> <probe.g1a> <out.bin>");
            let out = args
                .get(4)
                .expect("usage: run <rom.bin> <probe.g1a> <out.bin>");
            run_in_emulator(rom, g1a_path, out);
        }
        Some("dump") => {
            let path = args.get(2).expect("usage: dump <probe.bin>");
            dump_probe(path, &names);
        }
        Some("diff") => {
            let real = args.get(2).expect("usage: diff <real.bin> <emu.bin>");
            let emu = args.get(3).expect("usage: diff <real.bin> <emu.bin>");
            diff_probes(real, emu, &names);
        }
        _ => {
            eprintln!("Usage:");
            eprintln!("  probe_tool build <out.g1a>");
            eprintln!("  probe_tool run <rom.bin> <probe.g1a> <out.bin>");
            eprintln!("  probe_tool dump <probe.bin>");
            eprintln!("  probe_tool diff <real_probe.bin> <emu_probe.bin>");
            process::exit(1);
        }
    }
}
