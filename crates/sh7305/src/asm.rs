//! Shared minimal SH-4A big-endian assembler for hardware probe and RPC tools.

use std::collections::HashMap;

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

#[allow(dead_code)]
pub struct Asm {
    code: Vec<u16>,
    labels: HashMap<String, usize>,
    branch_fixups: Vec<(usize, BranchKind, String)>,
    lit_fixups: Vec<(usize, u32)>,
    pending_lits: Vec<(usize, LitVal)>,
    label_word_fixups: Vec<(usize, String)>,
    next_uid: usize,
    auto_flush: bool,
}

#[allow(dead_code)]
impl Default for Asm {
    fn default() -> Self {
        Self::new()
    }
}

#[allow(dead_code)]
impl Asm {
    /// Creates an assembler with explicit literal-pool flushing (`flush_lits` / `flush_lits_raw`).
    pub fn new() -> Self {
        Self::with_auto_flush(false)
    }

    /// Creates an assembler that automatically flushes pending literals before they exceed
    /// the 1020-byte `MOV.L @(disp, PC)` displacement limit and deduplicates constants per pool.
    pub fn new_auto_flush() -> Self {
        Self::with_auto_flush(true)
    }

    fn with_auto_flush(auto_flush: bool) -> Self {
        Self {
            code: Vec::new(),
            labels: HashMap::new(),
            branch_fixups: Vec::new(),
            lit_fixups: Vec::new(),
            pending_lits: Vec::new(),
            label_word_fixups: Vec::new(),
            next_uid: 0,
            auto_flush,
        }
    }

    pub fn uid(&mut self, prefix: &str) -> String {
        let id = self.next_uid;
        self.next_uid += 1;
        format!("{prefix}_{id}")
    }

    pub fn pc_off(&self) -> usize {
        self.code.len() * 2
    }

    pub fn label(&mut self, name: &str) {
        self.labels.insert(name.to_string(), self.pc_off());
    }

    pub fn emit(&mut self, op: u16) {
        self.code.push(op);
    }

    pub fn emit_bytes_aligned(&mut self, data: &[u8]) {
        if !self.code.len().is_multiple_of(2) {
            self.nop();
        }
        let mut i = 0;
        while i < data.len() {
            let hi = data[i];
            let lo = if i + 1 < data.len() { data[i + 1] } else { 0 };
            self.emit(u16::from_be_bytes([hi, lo]));
            i += 2;
        }
    }

    /// Unconditionally flushes any pending literals inline behind a `BRA` skip.
    pub fn flush_lits(&mut self) {
        if self.pending_lits.is_empty() {
            return;
        }
        let skip = self.uid("skip_lit");
        self.bra(&skip);
        self.nop();
        self.flush_lits_raw();
        self.label(&skip);
    }

    /// Flushes pending 32-bit literals if the oldest one is nearing the 1020-byte `MOV.L @(disp, PC)` limit.
    fn auto_flush_if_needed(&mut self) {
        if !self.auto_flush {
            return;
        }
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

    pub fn flush_lits_raw(&mut self) {
        if self.pending_lits.is_empty() {
            return;
        }
        if !self.pc_off().is_multiple_of(4) {
            self.nop();
        }
        let dedup = self.auto_flush;
        let mut unique: Vec<(u32, usize)> = Vec::new();
        let pending = std::mem::take(&mut self.pending_lits);
        for (pos, lit) in pending {
            let lit_off = match lit {
                LitVal::Const(val) => {
                    if dedup && let Some(&(_, off)) = unique.iter().find(|&&(v, _)| v == val) {
                        off
                    } else {
                        let off = self.pc_off();
                        self.emit((val >> 16) as u16);
                        self.emit(val as u16);
                        if dedup {
                            unique.push((val, off));
                        }
                        off
                    }
                }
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

    pub fn mov_l_lit(&mut self, rn: u16, val: u32) {
        self.auto_flush_if_needed();
        let pos = self.code.len();
        self.emit(0xD000 | (rn << 8));
        self.pending_lits.push((pos, LitVal::Const(val)));
    }

    pub fn mov_l_label(&mut self, rn: u16, label: &str) {
        self.auto_flush_if_needed();
        let pos = self.code.len();
        self.emit(0xD000 | (rn << 8));
        self.pending_lits
            .push((pos, LitVal::Label(label.to_string())));
    }

    pub fn nop(&mut self) {
        self.emit(0x0009);
    }
    pub fn clrt(&mut self) {
        self.emit(0x0008);
    }
    pub fn sett(&mut self) {
        self.emit(0x0018);
    }
    pub fn clrs(&mut self) {
        self.emit(0x0048);
    }
    pub fn sets(&mut self) {
        self.emit(0x0058);
    }
    pub fn clrmac(&mut self) {
        self.emit(0x0028);
    }
    pub fn div0u(&mut self) {
        self.emit(0x0019);
    }
    pub fn div0s(&mut self, rm: u16, rn: u16) {
        self.emit(0x2007 | (rn << 8) | (rm << 4));
    }
    pub fn div1(&mut self, rm: u16, rn: u16) {
        self.emit(0x3004 | (rn << 8) | (rm << 4));
    }
    pub fn rts(&mut self) {
        self.emit(0x000B);
    }
    pub fn rte(&mut self) {
        self.emit(0x002B);
    }
    pub fn sleep(&mut self) {
        self.emit(0x001B);
    }
    pub fn ldtlb(&mut self) {
        self.emit(0x0038);
    }
    pub fn synco(&mut self) {
        self.emit(0x00AB);
    }

    pub fn mov_imm(&mut self, rn: u16, imm: i8) {
        self.emit(0xE000 | (rn << 8) | (imm as u8 as u16));
    }
    pub fn mov_reg(&mut self, rm: u16, rn: u16) {
        self.emit(0x6003 | (rn << 8) | (rm << 4));
    }
    pub fn add_imm(&mut self, rn: u16, imm: i8) {
        self.emit(0x7000 | (rn << 8) | (imm as u8 as u16));
    }
    pub fn add_reg(&mut self, rm: u16, rn: u16) {
        self.emit(0x300C | (rn << 8) | (rm << 4));
    }
    pub fn sub_reg(&mut self, rm: u16, rn: u16) {
        self.emit(0x3008 | (rn << 8) | (rm << 4));
    }
    pub fn addc(&mut self, rm: u16, rn: u16) {
        self.emit(0x300E | (rn << 8) | (rm << 4));
    }
    pub fn addv(&mut self, rm: u16, rn: u16) {
        self.emit(0x300F | (rn << 8) | (rm << 4));
    }
    pub fn subc(&mut self, rm: u16, rn: u16) {
        self.emit(0x300A | (rn << 8) | (rm << 4));
    }
    pub fn subv(&mut self, rm: u16, rn: u16) {
        self.emit(0x300B | (rn << 8) | (rm << 4));
    }
    pub fn negc(&mut self, rm: u16, rn: u16) {
        self.emit(0x600A | (rn << 8) | (rm << 4));
    }
    pub fn cmp_str(&mut self, rm: u16, rn: u16) {
        self.emit(0x200C | (rn << 8) | (rm << 4));
    }
    pub fn xtrct(&mut self, rm: u16, rn: u16) {
        self.emit(0x200D | (rn << 8) | (rm << 4));
    }
    pub fn mul_l(&mut self, rm: u16, rn: u16) {
        self.emit(0x0007 | (rn << 8) | (rm << 4));
    }
    pub fn muls_w(&mut self, rm: u16, rn: u16) {
        self.emit(0x200F | (rn << 8) | (rm << 4));
    }
    pub fn mulu_w(&mut self, rm: u16, rn: u16) {
        self.emit(0x200E | (rn << 8) | (rm << 4));
    }
    pub fn dmuls_l(&mut self, rm: u16, rn: u16) {
        self.emit(0x300D | (rn << 8) | (rm << 4));
    }
    pub fn dmulu_l(&mut self, rm: u16, rn: u16) {
        self.emit(0x3005 | (rn << 8) | (rm << 4));
    }
    pub fn mac_w(&mut self, rm: u16, rn: u16) {
        self.emit(0x400F | (rn << 8) | (rm << 4));
    }
    pub fn mac_l(&mut self, rm: u16, rn: u16) {
        self.emit(0x000F | (rn << 8) | (rm << 4));
    }
    pub fn and_reg(&mut self, rm: u16, rn: u16) {
        self.emit(0x2009 | (rn << 8) | (rm << 4));
    }
    pub fn and_imm_r0(&mut self, imm: u8) {
        self.emit(0xC900 | (imm as u16));
    }
    pub fn or_reg(&mut self, rm: u16, rn: u16) {
        self.emit(0x200B | (rn << 8) | (rm << 4));
    }
    pub fn or_imm_r0(&mut self, imm: u8) {
        self.emit(0xCB00 | (imm as u16));
    }
    pub fn xor_reg(&mut self, rm: u16, rn: u16) {
        self.emit(0x200A | (rn << 8) | (rm << 4));
    }
    pub fn not_reg(&mut self, rm: u16, rn: u16) {
        self.emit(0x6007 | (rn << 8) | (rm << 4));
    }
    pub fn tst_reg(&mut self, rm: u16, rn: u16) {
        self.emit(0x2008 | (rn << 8) | (rm << 4));
    }
    pub fn cmp_eq_imm(&mut self, imm: i8) {
        self.emit(0x8800 | (imm as u8 as u16));
    }
    pub fn cmp_eq(&mut self, rm: u16, rn: u16) {
        self.emit(0x3000 | (rn << 8) | (rm << 4));
    }
    pub fn cmp_hs(&mut self, rm: u16, rn: u16) {
        self.emit(0x3002 | (rn << 8) | (rm << 4));
    }
    pub fn cmp_ge(&mut self, rm: u16, rn: u16) {
        self.emit(0x3003 | (rn << 8) | (rm << 4));
    }
    pub fn cmp_hi(&mut self, rm: u16, rn: u16) {
        self.emit(0x3006 | (rn << 8) | (rm << 4));
    }
    pub fn cmp_pz(&mut self, rn: u16) {
        self.emit(0x4011 | (rn << 8));
    }
    pub fn dt(&mut self, rn: u16) {
        self.emit(0x4010 | (rn << 8));
    }
    pub fn movt(&mut self, rn: u16) {
        self.emit(0x0029 | (rn << 8));
    }
    pub fn extu_b(&mut self, rm: u16, rn: u16) {
        self.emit(0x600C | (rn << 8) | (rm << 4));
    }
    pub fn extu_w(&mut self, rm: u16, rn: u16) {
        self.emit(0x600D | (rn << 8) | (rm << 4));
    }
    pub fn swap_b(&mut self, rm: u16, rn: u16) {
        self.emit(0x6008 | (rn << 8) | (rm << 4));
    }
    pub fn swap_w(&mut self, rm: u16, rn: u16) {
        self.emit(0x6009 | (rn << 8) | (rm << 4));
    }
    pub fn shad(&mut self, rm: u16, rn: u16) {
        self.emit(0x400C | (rn << 8) | (rm << 4));
    }
    pub fn shld(&mut self, rm: u16, rn: u16) {
        self.emit(0x400D | (rn << 8) | (rm << 4));
    }
    pub fn rotl(&mut self, rn: u16) {
        self.emit(0x4004 | (rn << 8));
    }
    pub fn rotr(&mut self, rn: u16) {
        self.emit(0x4005 | (rn << 8));
    }
    pub fn rotcl(&mut self, rn: u16) {
        self.emit(0x4024 | (rn << 8));
    }
    pub fn rotcr(&mut self, rn: u16) {
        self.emit(0x4025 | (rn << 8));
    }
    pub fn shar(&mut self, rn: u16) {
        self.emit(0x4021 | (rn << 8));
    }
    pub fn shll(&mut self, rn: u16) {
        self.emit(0x4000 | (rn << 8));
    }
    pub fn shll2(&mut self, rn: u16) {
        self.emit(0x4008 | (rn << 8));
    }
    pub fn shll8(&mut self, rn: u16) {
        self.emit(0x4018 | (rn << 8));
    }
    pub fn shll16(&mut self, rn: u16) {
        self.emit(0x4028 | (rn << 8));
    }
    pub fn shlr(&mut self, rn: u16) {
        self.emit(0x4001 | (rn << 8));
    }
    pub fn shlr2(&mut self, rn: u16) {
        self.emit(0x4009 | (rn << 8));
    }
    pub fn shlr8(&mut self, rn: u16) {
        self.emit(0x4019 | (rn << 8));
    }
    pub fn shlr16(&mut self, rn: u16) {
        self.emit(0x4029 | (rn << 8));
    }

    pub fn mov_b_load(&mut self, rm: u16, rn: u16) {
        self.emit(0x6000 | (rn << 8) | (rm << 4));
    }
    pub fn mov_w_load(&mut self, rm: u16, rn: u16) {
        self.emit(0x6001 | (rn << 8) | (rm << 4));
    }
    pub fn mov_l_load(&mut self, rm: u16, rn: u16) {
        self.emit(0x6002 | (rn << 8) | (rm << 4));
    }
    pub fn mov_b_load_postinc(&mut self, rm: u16, rn: u16) {
        self.emit(0x6004 | (rn << 8) | (rm << 4));
    }
    pub fn mov_w_load_postinc(&mut self, rm: u16, rn: u16) {
        self.emit(0x6005 | (rn << 8) | (rm << 4));
    }
    pub fn mov_l_load_postinc(&mut self, rm: u16, rn: u16) {
        self.emit(0x6006 | (rn << 8) | (rm << 4));
    }
    pub fn mov_b_store(&mut self, rm: u16, rn: u16) {
        self.emit(0x2000 | (rn << 8) | (rm << 4));
    }
    pub fn mov_w_store(&mut self, rm: u16, rn: u16) {
        self.emit(0x2001 | (rn << 8) | (rm << 4));
    }
    pub fn mov_l_store(&mut self, rm: u16, rn: u16) {
        self.emit(0x2002 | (rn << 8) | (rm << 4));
    }
    pub fn mov_b_load_r0(&mut self, rm: u16, rn: u16) {
        self.emit(0x000C | (rn << 8) | (rm << 4));
    }
    pub fn mov_b_store_r0(&mut self, rm: u16, rn: u16) {
        self.emit(0x0004 | (rn << 8) | (rm << 4));
    }
    pub fn mov_l_load_r0(&mut self, rm: u16, rn: u16) {
        self.emit(0x000E | (rn << 8) | (rm << 4));
    }
    pub fn mov_l_store_r0(&mut self, rm: u16, rn: u16) {
        self.emit(0x0006 | (rn << 8) | (rm << 4));
    }
    pub fn mov_l_push(&mut self, rm: u16, rn: u16) {
        self.emit(0x2006 | (rn << 8) | (rm << 4));
    }
    pub fn movua_l(&mut self, rn: u16) {
        self.emit(0x40A9 | (rn << 8));
    }
    pub fn movua_l_inc(&mut self, rn: u16) {
        self.emit(0x40E9 | (rn << 8));
    }
    pub fn movli_l(&mut self, rn: u16) {
        self.emit(0x0063 | (rn << 8));
    }
    pub fn movco_l(&mut self, rn: u16) {
        self.emit(0x0073 | (rn << 8));
    }
    pub fn tas_b(&mut self, rn: u16) {
        self.emit(0x401B | (rn << 8));
    }
    pub fn mov_l_load_disp(&mut self, rm: u16, disp4: u16, rn: u16) {
        self.emit(0x5000 | (rn << 8) | (rm << 4) | (disp4 & 0xF));
    }
    pub fn mov_l_store_disp(&mut self, rm: u16, rn: u16, disp4: u16) {
        self.emit(0x1000 | (rn << 8) | (rm << 4) | (disp4 & 0xF));
    }
    pub fn mov_b_load_disp_r0(&mut self, rm: u16, disp4: u16) {
        self.emit(0x8400 | (rm << 4) | (disp4 & 0xF));
    }
    pub fn mov_b_store_disp_r0(&mut self, rn: u16, disp4: u16) {
        self.emit(0x8000 | (rn << 4) | (disp4 & 0xF));
    }
    pub fn mov_w_load_disp(&mut self, rm: u16, disp4: u16, rn: u16) {
        assert_eq!(rn, 0, "MOV.W @(disp, Rm), Rn only supports R0");
        self.emit(0x8500 | (rm << 4) | (disp4 & 0xF));
    }
    pub fn mov_w_store_disp(&mut self, rm: u16, rn: u16, disp4: u16) {
        assert_eq!(rm, 0, "MOV.W Rm, @(disp, Rn) only supports R0");
        self.emit(0x8100 | (rn << 4) | (disp4 & 0xF));
    }
    pub fn mov_w_store_disp_r0(&mut self, rn: u16, disp4: u16) {
        self.emit(0x8100 | (rn << 4) | (disp4 & 0xF));
    }
    pub fn mov_l_load_gbr(&mut self, disp8_words: u8) {
        self.emit(0xC600 | (disp8_words as u16));
    }
    pub fn mov_l_store_gbr(&mut self, disp8_words: u8) {
        self.emit(0xC200 | (disp8_words as u16));
    }
    pub fn or_b_gbr(&mut self, imm: u8) {
        self.emit(0xCF00 | (imm as u16));
    }
    pub fn and_b_gbr(&mut self, imm: u8) {
        self.emit(0xCD00 | (imm as u16));
    }
    pub fn xor_b_gbr(&mut self, imm: u8) {
        self.emit(0xCE00 | (imm as u16));
    }
    pub fn tst_b_gbr(&mut self, imm: u8) {
        self.emit(0xCC00 | (imm as u16));
    }

    pub fn sts_mach(&mut self, rn: u16) {
        self.emit(0x000A | (rn << 8));
    }
    pub fn sts_macl(&mut self, rn: u16) {
        self.emit(0x001A | (rn << 8));
    }
    pub fn lds_mach(&mut self, rn: u16) {
        self.emit(0x400A | (rn << 8));
    }
    pub fn lds_macl(&mut self, rn: u16) {
        self.emit(0x401A | (rn << 8));
    }
    pub fn sts_pr(&mut self, rn: u16) {
        self.emit(0x002A | (rn << 8));
    }
    pub fn lds_pr(&mut self, rn: u16) {
        self.emit(0x402A | (rn << 8));
    }
    pub fn sts_l_pr_push(&mut self, rn: u16) {
        self.emit(0x4022 | (rn << 8));
    }
    pub fn lds_l_pr_pop(&mut self, rn: u16) {
        self.emit(0x4026 | (rn << 8));
    }
    pub fn stc_sr(&mut self, rn: u16) {
        self.emit(0x0002 | (rn << 8));
    }
    pub fn stc_gbr(&mut self, rn: u16) {
        self.emit(0x0012 | (rn << 8));
    }
    pub fn stc_vbr(&mut self, rn: u16) {
        self.emit(0x0022 | (rn << 8));
    }
    pub fn stc_ssr(&mut self, rn: u16) {
        self.emit(0x0032 | (rn << 8));
    }
    pub fn stc_spc(&mut self, rn: u16) {
        self.emit(0x0042 | (rn << 8));
    }
    pub fn ldc_sr(&mut self, rn: u16) {
        self.emit(0x400E | (rn << 8));
    }
    pub fn ldc_gbr(&mut self, rn: u16) {
        self.emit(0x401E | (rn << 8));
    }
    pub fn ldc_vbr(&mut self, rn: u16) {
        self.emit(0x402E | (rn << 8));
    }
    pub fn ldc_ssr(&mut self, rn: u16) {
        self.emit(0x403E | (rn << 8));
    }
    pub fn ldc_spc(&mut self, rn: u16) {
        self.emit(0x404E | (rn << 8));
    }

    pub fn pref(&mut self, rn: u16) {
        self.emit(0x0083 | (rn << 8));
    }
    pub fn ocbp(&mut self, rn: u16) {
        self.emit(0x00A3 | (rn << 8));
    }
    pub fn icbi(&mut self, rn: u16) {
        self.emit(0x00E3 | (rn << 8));
    }
    pub fn trapa(&mut self, imm: u8) {
        self.emit(0xC300 | (imm as u16));
    }

    pub fn jsr(&mut self, rn: u16) {
        self.emit(0x400B | (rn << 8));
    }
    pub fn jmp(&mut self, rn: u16) {
        self.emit(0x402B | (rn << 8));
    }
    pub fn bra(&mut self, target: &str) {
        let pos = self.code.len();
        self.emit(0xA000);
        self.branch_fixups
            .push((pos, BranchKind::Disp12, target.to_string()));
    }
    pub fn bsr(&mut self, target: &str) {
        let pos = self.code.len();
        self.emit(0xB000);
        self.branch_fixups
            .push((pos, BranchKind::Disp12, target.to_string()));
    }
    pub fn bt_far(&mut self, target: &str) {
        let skip = self.uid("bt_skip");
        self.bf(&skip);
        self.bra(target);
        self.nop();
        self.label(&skip);
    }
    pub fn bf_far(&mut self, target: &str) {
        let skip = self.uid("bf_skip");
        self.bt(&skip);
        self.bra(target);
        self.nop();
        self.label(&skip);
    }
    pub fn bt(&mut self, target: &str) {
        let pos = self.code.len();
        self.emit(0x8900);
        self.branch_fixups
            .push((pos, BranchKind::Disp8, target.to_string()));
    }
    pub fn bf(&mut self, target: &str) {
        let pos = self.code.len();
        self.emit(0x8B00);
        self.branch_fixups
            .push((pos, BranchKind::Disp8, target.to_string()));
    }

    /// Assembles into big-endian bytes, resolving label pointers against `base_vaddr`.
    pub fn finish(mut self, base_vaddr: u32) -> Vec<u8> {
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
            let vaddr = base_vaddr + target as u32;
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
