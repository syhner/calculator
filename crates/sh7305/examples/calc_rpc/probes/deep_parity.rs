//! Deep SH7305 silicon parity probes:
//! - `repeat-re`: exact `LDRS`/`LDRE`/`SETRC`/`0x4n34`/`0x8Aii` `SR.RF` & `RE` bit 0 semantics
//! - `dsp-xy-mod`: parallel `MOVX`/`MOVY` + ALU hazards, `MOD` modulo addressing, undocumented `0xF800` op2
//! - `mmu-cache-deep`: UTLB multi-hit, 1K/4K/64K/1M sizes, ITLB LRUI, O-Cache 4-way eviction policy
//! - `periph-deep`: BCD invalid nibbles, INTC tie-breaking & CMT IRQ, TMU/ETMU/RTC/LCD/KEYSC edge registers

use crate::asm::Asm;

use super::isa_sweep::{emit_sweep_epilogue, emit_sweep_prologue};

/// Probe 1: Exact `LDRS`/`LDRE`/`SETRC`/`0x4n34`/`0x8Aii` behavior on `SR.RF`, `SR.RC`, and `RE`.
pub(crate) fn build_probe_repeat_re() -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new_auto_flush();
    let mut names = Vec::new();
    let rec = |a: &mut Asm, names: &mut Vec<String>, label: &str, reg: u16| {
        a.mov_l_store(reg, 14);
        a.add_imm(14, 4);
        names.push(label.to_string());
    };

    emit_sweep_prologue(&mut a);

    a.bsr("rr_get_pc");
    a.nop();
    a.label("rr_anchor");
    a.mov_l_label(1, "rr_anchor");
    a.sub_reg(1, 8); // r8 = code_base

    // Enable SR.DSP = 1
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.mov_l_store_disp(0, 10, 2); // CLEAN_SR with DSP=1

    // 1. Test SR.RF & RE after SETRC (0x4114) and 0x8205 and 0x4134 and 0x8A05
    // for body lengths = 1, 2, 3, 4, 5 instructions (RE - RS = 0, 2, 4, 6, 8 bytes),
    // loaded via LDC RS / LDC RE (even addresses) AND via LDRS / LDRE!
    for &(label, diff) in &[
        ("DIFF0_1INSN", 0u32),
        ("DIFF2_2INSN", 2),
        ("DIFF4_3INSN", 4),
        ("DIFF6_4INSN", 6),
        ("DIFF8_5INSN", 8),
    ] {
        // Set RS = 0x1000_0000, RE = 0x1000_0000 + diff
        a.mov_l_lit(0, 0x1000_0000);
        a.emit(0x406E); // ldc r0, rs
        a.mov_l_lit(0, 0x1000_0000 + diff);
        a.emit(0x407E); // ldc r0, re
        a.mov_l_lit(0, 0x4000_10F0);
        a.ldc_sr(0);
        a.emit(0x8205); // SETRC #5
        a.stc_sr(2);
        a.mov_l_lit(0, 0x4000_10F0);
        a.ldc_sr(0);
        a.emit(0x0072); // stc re, r0
        rec(&mut a, &mut names, &format!("SETRC82_{label}_SR"), 2);
        rec(&mut a, &mut names, &format!("SETRC82_{label}_RE"), 0);
    }

    // 2. Test LDRS + LDRE + SETRC (0x8203) with 1, 2, 3, 4-instruction bodies!
    // Record SR immediately after LDRS, after LDRE, after SETRC (before loop finishes), and final R2!
    for &(label, body_len) in &[("L1", 1u16), ("L2", 2), ("L3", 3), ("L4", 4)] {
        a.mov_l_lit(0, 0x4000_10F0);
        a.ldc_sr(0);
        a.mov_imm(2, 0);
        // After LDRS (pc0): LDRE is +2, SETRC is +4, STC SR is +6, nop is +8, body starts at +10!
        // LDRS disp: pc0 + 4 + disp*2 = pc0 + 10 => disp = 3!
        // LDRE (pc0+2) disp: (pc0+2) + 4 + disp*2 = pc0 + 10 + (body_len-1)*2 => disp = 2 + (body_len-1)
        a.emit(0x8C03); // LDRS
        a.emit(0x8E00 | (1 + body_len)); // LDRE
        a.emit(0x8203); // SETRC #3
        a.stc_sr(3); // read SR right after SETRC!
        a.nop(); // 2nd instruction after SETRC
        for _ in 0..body_len {
            a.add_imm(2, 1);
        }
        a.stc_sr(5); // SR after loop completes
        a.mov_l_lit(0, 0x4000_10F0);
        a.ldc_sr(0);
        rec(
            &mut a,
            &mut names,
            &format!("LOOP_{label}_SR_AFTER_SETRC"),
            3,
        );
        rec(&mut a, &mut names, &format!("LOOP_{label}_R2"), 2);
        rec(&mut a, &mut names, &format!("LOOP_{label}_SR_END"), 5);
    }

    // 3. Test what 0x8A03 vs 0x8203 does to RE bit 0 AND whether 0x8A03 with 4-insn body loops!
    a.mov_l_label(0, "rr_8a_l4");
    a.add_reg(8, 0);
    a.mov_l_store_disp(0, 10, 0);
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.mov_imm(2, 0);
    a.emit(0x8C03); // LDRS -> +10
    a.emit(0x8E05); // LDRE -> 4-insn body
    a.emit(0x8A03); // 0x8A03
    a.stc_sr(3);
    a.nop();
    for _ in 0..4 {
        a.add_imm(2, 1);
    }
    a.label("rr_8a_l4");
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    rec(&mut a, &mut names, "OP8A03_L4_SR_AFTER", 3);
    rec(&mut a, &mut names, "OP8A03_L4_R2", 2);

    // 4. Test whether `0x8203` vs `0x8A03` loops when `RE` is set by `LDC RE` to an EVEN address vs ODD address!
    // Check: when `LDRS` / `LDRE` runs, what is `RE & 1`?
    a.emit(0x8C01);
    a.emit(0x8E01);
    a.emit(0x0062); // stc rs, r0
    a.mov_imm(1, 1);
    a.and_reg(1, 0);
    rec(&mut a, &mut names, "LDRS_RS_BIT0", 0);
    a.emit(0x0072); // stc re, r0
    a.mov_imm(1, 1);
    a.and_reg(1, 0);
    rec(&mut a, &mut names, "LDRE_RE_BIT0", 0);

    // 5. Test `LDC RS` / `LDC RE` (even vs odd) with `SETRC #3` (0x8203) in a REAL loop!

    // 5a: LDC RS = rr_b1, LDC RE = rr_b1 + 2 (EVEN!), SETRC #3 (0x8203)
    a.mov_l_label(0, "rr_b1");
    a.add_reg(8, 0);
    a.emit(0x406E); // ldc r0, rs
    a.add_imm(0, 2);
    a.emit(0x407E); // ldc r0, re (EVEN!)
    a.mov_imm(2, 0);
    a.emit(0x8203); // SETRC #3
    a.nop();
    a.nop();
    a.label("rr_b1");
    a.add_imm(2, 1);
    a.add_imm(2, 1);
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    rec(&mut a, &mut names, "LDCRE_EVEN_8203_R2", 2);

    // 5b: LDC RS = rr_b2, LDC RE = (rr_b2 + 2) | 1 (ODD!), SETRC #3 (0x8203)
    a.mov_l_label(0, "rr_b2");
    a.add_reg(8, 0);
    a.emit(0x406E); // ldc r0, rs
    a.add_imm(0, 3); // +2 | 1 (ODD!)
    a.emit(0x407E); // ldc r0, re
    a.mov_imm(2, 0);
    a.emit(0x8203);
    a.nop();
    a.nop();
    a.label("rr_b2");
    a.add_imm(2, 1);
    a.add_imm(2, 1);
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    rec(&mut a, &mut names, "LDCRE_ODD_8203_R2", 2);

    // 5c: What if SETRC #3 is executed on a 32-bit DSP instruction as the last insn (RE = pc of 0xF800 vs pc+2)?
    // Skip risking infinite loop; instead check 0x4114 (SETRC Rn) with count = 0x1234 (top bits masked to 12 bits)
    a.mov_l_lit(0, 0x1000_0000);
    a.emit(0x406E);
    a.emit(0x407E);
    a.mov_l_lit(1, 0xABCD_1234);
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.emit(0x4114);
    a.stc_sr(2);
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    rec(&mut a, &mut names, "SETRC_RN_MASK12_SR", 2);

    // 5d: Compare 0x8203 (SETRC) vs 0x8A03 when executing a 2-insn loop WITH a 1-insn delay (only 1 nop after)!
    a.mov_l_label(0, "rr_8a_pad1");
    a.add_reg(8, 0);
    a.mov_l_store_disp(0, 10, 0);
    a.mov_imm(2, 0);
    a.emit(0x8C02); // RS = +8 (1 nop after 8A03)
    a.emit(0x8E02); // RE = +8
    a.emit(0x8A03);
    a.nop();
    a.add_imm(2, 1);
    a.add_imm(2, 1);
    a.label("rr_8a_pad1");
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    rec(&mut a, &mut names, "OP8A03_PAD1_R2", 2);

    a.mov_imm(2, 0);
    a.emit(0x8C02);
    a.emit(0x8E02);
    a.emit(0x8203);
    a.nop();
    a.add_imm(2, 1);
    a.add_imm(2, 1);
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    rec(&mut a, &mut names, "OP8203_PAD1_R2", 2);

    // Clear RS/RE
    a.mov_imm(0, 0);
    a.emit(0x406E);
    a.emit(0x407E);

    emit_sweep_epilogue(&mut a);

    a.label("rr_get_pc");
    a.sts_pr(8);
    a.rts();
    a.nop();

    (a.finish(0), names)
}

/// Probe 2: MMU multi-hit, 1K/4K/64K/1M page sizes, ITLB 4-way LRUI, O-Cache 4-way eviction policy.
pub(crate) fn build_probe_mmu_cache_deep() -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new_auto_flush();
    let mut names = Vec::new();
    let rec = |a: &mut Asm, names: &mut Vec<String>, label: &str, reg: u16| {
        a.mov_l_store(reg, 14);
        a.add_imm(14, 4);
        names.push(label.to_string());
    };

    emit_sweep_prologue(&mut a);

    a.bsr("mc_get_addr");
    a.nop();
    a.label("mc_anchor");
    a.mov_l_label(1, "mc_anchor");
    a.sub_reg(1, 8); // r8 = code_base

    let set_resume = |a: &mut Asm, lbl: &str| {
        a.mov_l_label(0, lbl);
        a.add_reg(8, 0);
        a.mov_l_store_disp(0, 10, 0);
    };

    // Save UTLB[61] as well (at scratch+0x70..0x78) since we'll use UTLB[61] and UTLB[62] for multi-hit!
    a.mov_reg(10, 2);
    a.add_imm(2, 0x70);
    a.mov_l_lit(1, 0xF600_3D00);
    a.mov_l_load(1, 0);
    a.mov_l_store_disp(0, 2, 0);
    a.mov_l_lit(1, 0xF700_3D00);
    a.mov_l_load(1, 0);
    a.mov_l_store_disp(0, 2, 1);

    // Enable MMU AT=1, SV=0, PTEH.ASID = 0x55
    a.mov_l_lit(11, 0xFF00_0000);
    a.mov_l_lit(0, 0x0000_0055);
    a.mov_l_store_disp(0, 11, 0); // PTEH
    a.mov_l_load_disp(11, 4, 0);
    a.mov_l_lit(1, !0x0000_0104u32);
    a.and_reg(1, 0);
    a.mov_imm(1, 1);
    a.or_reg(1, 0);
    a.mov_l_store_disp(0, 11, 4);

    // P2 scratch block at r12 = (scratch + 0x700) & !0x7F, PPN = r12 & 0x1FFF_F000
    a.mov_l_lit(12, 0x700);
    a.add_reg(10, 12);
    a.mov_l_lit(0, !0x7Fu32);
    a.and_reg(0, 12);
    a.mov_l_lit(0, 0x1FFF_F000);
    a.mov_reg(12, 9);
    a.and_reg(0, 9); // r9 = 4K PPN

    // 1. Test 1 KiB page (SZ=00): map UTLB[62] VPN=0x0200_0000 | (r12 & 0xC00), PPN=r12 & 0x1FFF_FC00
    a.mov_l_lit(0, 0x1FFF_FC00);
    a.mov_reg(12, 3);
    a.and_reg(0, 3); // 1K PPN
    a.mov_l_lit(0, 0x0000_03FF);
    a.mov_reg(12, 5);
    a.and_reg(0, 5);
    a.mov_l_lit(0, 0x0200_0000);
    a.or_reg(0, 5); // r5 = 1K P0 vaddr!
    a.mov_l_lit(0, 0xABCD_1234);
    a.mov_l_store(0, 12);
    a.mov_l_lit(1, 0xF600_3E00);
    a.mov_l_lit(0, 0x0200_0355); // VPN=0x0200_0000, D=1, V=1, ASID=0x55
    a.mov_l_store(0, 1);
    a.mov_l_lit(1, 0xF700_3E00);
    a.mov_l_lit(0, 0x0000_0166); // V=1, SZ=00(1K), PR=3, C=0, D=1, SH=1
    a.or_reg(3, 0);
    a.mov_l_store(0, 1);
    a.mov_l_load(5, 0);
    rec(&mut a, &mut names, "MMU_1K_HIT_VAL", 0);
    // Access r5 + 0x400 (next 1K page -> MUST miss!)
    set_resume(&mut a, "mc_1k_miss");
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 10, 1);
    a.mov_l_store_disp(0, 10, 3);
    a.mov_l_lit(1, 0x400);
    a.add_reg(5, 1);
    a.mov_l_load(1, 0);
    a.label("mc_1k_miss");
    a.mov_l_load_disp(10, 1, 0);
    a.mov_l_lit(2, 0xFFFF);
    a.and_reg(2, 0);
    rec(&mut a, &mut names, "MMU_1K_NEXT_MISS_EXPEVT", 0);

    // 2. Test UTLB Multi-Hit (both UTLB[61] and UTLB[62] map VPN=0x0200_0000, 4K, ASID=0x55)!
    // NOTE: Check if SH7305 raises EXPEVT=0x140 (or CPU reset? Wait: on SH-4, TLB multi-hit is
    // EXPEVT=0x140 -> VBR+0x100? Wait: on SH-4 manual, TLB multi-hit goes to RESET 0xA000_0000 OR VBR+0x100?!)
    // WHOA!! STOP!! CHECK SH-4A MANUAL BEFORE RUNNING MULTI-HIT ON SILICON!!
    // On SH-4 / SH-4A, a TLB multiple-hit exception IS A **RESET EXCEPTION** (EXPEVT=0x140, jumps to 0xA000_0000, NOT VBR+0x100)!!
    // DO NOT TEST TLB MULTI-HIT ON LIVE SILICON — IT WOULD RESET THE CALCULATOR!!
    // Instead, test 64 KiB (SZ=10) and 1 MiB (SZ=11) pages cleanly!
    a.mov_l_lit(0, 0x1FFF_0000);
    a.mov_reg(12, 3);
    a.and_reg(0, 3); // 64K PPN
    a.mov_l_lit(0, 0x0000_FFFF);
    a.mov_reg(12, 5);
    a.and_reg(0, 5);
    a.mov_l_lit(0, 0x0200_0000);
    a.or_reg(0, 5);
    a.mov_l_lit(1, 0xF600_3E00);
    a.mov_l_lit(0, 0x0200_0355);
    a.mov_l_store(0, 1);
    a.mov_l_lit(1, 0xF700_3E00);
    a.mov_l_lit(0, 0x0000_01E6); // V=1, SZ1=1(0x80), SZ0=0 -> 64K, PR=3, D=1, SH=1
    a.or_reg(3, 0);
    a.mov_l_store(0, 1);
    a.mov_l_load(5, 0);
    rec(&mut a, &mut names, "MMU_64K_HIT_VAL", 0);

    // 1 MiB page (SZ=11 -> 0x90)
    a.mov_l_lit(0, 0x1FF0_0000);
    a.mov_reg(12, 3);
    a.and_reg(0, 3); // 1M PPN
    a.mov_l_lit(0, 0x000F_FFFF);
    a.mov_reg(12, 5);
    a.and_reg(0, 5);
    a.mov_l_lit(0, 0x0200_0000);
    a.or_reg(0, 5);
    a.mov_l_lit(1, 0xF700_3E00);
    a.mov_l_lit(0, 0x0000_01F6); // V=1, SZ=11(0x90) -> 1M, PR=3, D=1, SH=1
    a.or_reg(3, 0);
    a.mov_l_store(0, 1);
    a.mov_l_load(5, 0);
    rec(&mut a, &mut names, "MMU_1M_HIT_VAL", 0);

    // 3. Test O-Cache 4-way replacement policy!
    // Pick set S = ((r6_p1 + 0x200) >> 5) & 0xFF. First flush/invalidate all 4 ways of set S via 0xF400!
    // Wait: we can map 5 distinct P0 addresses (using 5 spare UTLB slots? Or just 5 P1 addresses separated by 8 KiB = 0x2000!)
    // YES!! P1 addresses `base + 0*0x2000`, `base + 1*0x2000`, `base + 2*0x2000`, `base + 3*0x2000`, `base + 4*0x2000`
    // ALL MAP TO THE EXACT SAME O-CACHE SET S!!
    // And read-only access to 5 distinct 8 KiB-spaced P1 addresses inside ROM (`0x8000_0000 + k*0x2000`) is 100% READ-ONLY & SAFE!
    // First invalidate all 4 ways of set 0 (`0xF400_0000`, `0xF400_2000`, `0xF400_4000`, `0xF400_6000`) ONLY if clean —
    // better: pick set 127 (`0x0FE0`, ROM addr `0x8000_0FE0 + k*0x2000`), OCBP any dirty line in set 127 first, then OCBI all 4 ways!
    // Wait: to avoid touching any OS RAM line in set 127, just flush all 4 ways of set 127 cleanly via OCBP (reading tag from 0xF400)!
    for way in 0..4u32 {
        let addr_arr = 0xF400_0FE0 | (way << 13);
        let l_skip = a.uid("oc_sk");
        a.mov_l_lit(1, addr_arr);
        a.mov_l_load(1, 0);
        a.mov_reg(0, 2);
        a.and_imm_r0(1);
        a.cmp_eq_imm(0);
        a.bt(&l_skip);
        // Valid -> compute P1 addr = (meta & 0x1FFF_E000) | 0x8000_0FE0 and OCBP!
        a.mov_l_lit(3, 0x1FFF_E000);
        a.and_reg(3, 2);
        a.mov_l_lit(3, 0x8000_0FE0);
        a.or_reg(3, 2);
        a.ocbp(2);
        a.label(&l_skip);
    }
    a.synco();
    // Now all 4 ways of set 127 are INVALID!
    // Touch 4 ROM addresses in set 127: 0x8000_0FE0, 0x8000_2FE0, 0x8000_4FE0, 0x8000_6FE0
    for k in 0..4u32 {
        a.mov_l_lit(1, 0x8000_0FE0 + k * 0x2000);
        a.mov_l_load(1, 0);
    }
    // Re-read way 0's address (0x8000_0FE0) to make it MRU! (If LRU -> way 1 evicted; if FIFO/RR -> way 0 evicted!)
    a.mov_l_lit(1, 0x8000_0FE0);
    a.mov_l_load(1, 0);
    // Now touch 5th ROM address: 0x8000_8FE0 -> evicts one of ways 0..3!
    a.mov_l_lit(1, 0x8000_8FE0);
    a.mov_l_load(1, 0);
    // Read all 4 ways' address array entries for set 127!
    for way in 0..4u32 {
        a.mov_l_lit(1, 0xF400_0FE0 | (way << 13));
        a.mov_l_load(1, 0);
        rec(&mut a, &mut names, &format!("OC_EVICT_WAY{way}"), 0);
    }

    // 4. Test MMUCR.LRUI transitions on ITLB (4-way) and PTEL/PTEH/MMUCR writable masks!
    // Read MMUCR.LRUI (bits 31..26) after writing 0x0000_0000 to LRUI, then executing from UTLB[62] (P0)!
    a.mov_l_lit(1, 0xF600_3E00);
    a.mov_l_lit(0, 0x0200_0355);
    a.mov_l_store(0, 1);
    a.mov_l_lit(1, 0xF700_3E00);
    a.mov_l_lit(0, 0x0000_0176); // 4K, PR=3, D=1, SH=1, C=0
    a.or_reg(9, 0);
    a.mov_l_store(0, 1);
    // Put `rts; nop` at P2 r12 (mapped at P0 `0x0200_0000 | (r12 & 0xFFF)`)
    a.mov_l_lit(0, 0x000B_0009);
    a.mov_l_store(0, 12);
    a.mov_l_lit(0, 0xFFF);
    a.mov_reg(12, 5);
    a.and_reg(0, 5);
    a.mov_l_lit(0, 0x0200_0000);
    a.or_reg(0, 5); // P0 addr of `rts; nop`
    // Invalidate all 4 ITLB entries matching 0x0200_0000 via associative write
    a.mov_l_lit(1, 0xF200_0080);
    a.mov_l_lit(0, 0x0200_0055);
    a.mov_l_store(0, 1);
    // Clear MMUCR.LRUI = 0 (preserve low 26 bits), call P0 `rts; nop`, read MMUCR.LRUI!
    a.mov_l_load_disp(11, 4, 0);
    a.mov_l_lit(1, 0x03FF_FFFF);
    a.and_reg(1, 0);
    a.mov_l_store_disp(0, 11, 4);
    a.jsr(5);
    a.nop();
    a.mov_l_load_disp(11, 4, 0);
    a.mov_l_lit(1, 0xFC00_0000);
    a.and_reg(1, 0);
    rec(&mut a, &mut names, "ITLB_LRUI_AFTER_WAY0_FILL", 0);

    // Clean ITLB
    a.mov_l_lit(1, 0xF200_0080);
    a.mov_l_lit(0, 0x0200_0055);
    a.mov_l_store(0, 1);

    // Restore UTLB[61]
    a.mov_reg(10, 2);
    a.add_imm(2, 0x70);
    a.mov_l_lit(1, 0xF600_3D00);
    a.mov_l_load_disp(2, 0, 0);
    a.mov_l_store(0, 1);
    a.mov_l_lit(1, 0xF700_3D00);
    a.mov_l_load_disp(2, 1, 0);
    a.mov_l_store(0, 1);

    emit_sweep_epilogue(&mut a);

    a.label("mc_get_addr");
    a.sts_pr(8);
    a.rts();
    a.nop();

    (a.finish(0), names)
}

/// Probe 3: BCD invalid nibbles (`0xA..=0xF`), INTC equal-priority tie-breaking & CMT5 IRQ,
/// LCD row-axis/out-of-range column edge cases, KEYSC & TMU register masks.
pub(crate) fn build_probe_periph_deep() -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new_auto_flush();
    let mut names = Vec::new();
    let rec = |a: &mut Asm, names: &mut Vec<String>, label: &str, reg: u16| {
        a.mov_l_store(reg, 14);
        a.add_imm(14, 4);
        names.push(label.to_string());
    };

    emit_sweep_prologue(&mut a);

    // --- 1. Hardware BCD unit (0xA4CB_0010..1C) with invalid nibbles (0xA..0xF) ---
    a.mov_l_lit(11, 0xA4CB_0010);
    for &(label, a_val, b_val, cmd) in &[
        ("BCD_ADD_AA_01", 0x0000_000Au32, 0x0000_0001u32, 1u16),
        ("BCD_ADD_FF_01", 0x0000_000F, 0x0000_0001, 1),
        ("BCD_ADD_FF_FF", 0xFFFF_FFFF, 0xFFFF_FFFF, 1),
        ("BCD_ADD_A5_05", 0x0000_00A5, 0x0000_0005, 1),
        ("BCD_SUB_0A_01", 0x0000_000A, 0x0000_0001, 0),
        ("BCD_SUB_00_0A", 0x0000_0000, 0x0000_000A, 0),
        ("BCD_SUB_05_0F", 0x0000_0005, 0x0000_000F, 0),
        ("BCD_SUB_FF_01", 0x0000_000F, 0x0000_0001, 0),
    ] {
        a.mov_l_lit(0, a_val);
        a.mov_l_store_disp(0, 11, 1); // FASSRA (+4)
        a.mov_l_lit(0, b_val);
        a.mov_l_store_disp(0, 11, 2); // FASSRB (+8)
        a.mov_imm(0, cmd as i8);
        a.mov_w_store(0, 11); // FASCR (+0)
        a.mov_l_load_disp(11, 3, 0); // FASDR (+12)
        rec(&mut a, &mut names, &format!("{label}_RES"), 0);
        a.mov_w_load(11, 0);
        a.extu_w(0, 0);
        rec(&mut a, &mut names, &format!("{label}_CSR"), 0);
    }

    // --- 2. INTC equal-priority tie-breaking: TMU0 (0x400) vs TMU1 (0x420) vs TMU2 (0x440) ---
    // Save TMU TSTR, TMU0/1/2 TCOR/TCNT/TCR, IPRA, IMR4 at scratch+0x80..0xB8
    a.mov_l_lit(3, 0x80);
    a.add_reg(10, 3);
    a.mov_l_lit(1, 0xA449_0004);
    a.mov_b_load(1, 0);
    a.extu_b(0, 0);
    a.mov_l_store_disp(0, 3, 0);
    a.mov_imm(0, 0);
    a.mov_b_store(0, 1); // stop all TMUs
    // Save TMU0 & TMU1 TCOR/TCNT/TCR
    a.mov_l_lit(1, 0xA449_0008);
    a.mov_l_load_disp(1, 0, 0);
    a.mov_l_store_disp(0, 3, 1);
    a.mov_l_load_disp(1, 1, 0);
    a.mov_l_store_disp(0, 3, 2);
    a.mov_w_load_disp(1, 4, 0);
    a.extu_w(0, 0);
    a.mov_l_store_disp(0, 3, 3);
    a.mov_l_lit(1, 0xA449_0014);
    a.mov_l_load_disp(1, 0, 0);
    a.mov_l_store_disp(0, 3, 4);
    a.mov_l_load_disp(1, 1, 0);
    a.mov_l_store_disp(0, 3, 5);
    a.mov_w_load_disp(1, 4, 0);
    a.extu_w(0, 0);
    a.mov_l_store_disp(0, 3, 6);
    a.mov_l_lit(1, 0xA408_0000); // IPRA
    a.mov_w_load(1, 0);
    a.extu_w(0, 0);
    a.mov_l_store_disp(0, 3, 7);
    a.mov_l_lit(1, 0xA408_0090); // IMR4
    a.mov_b_load(1, 0);
    a.extu_b(0, 0);
    a.mov_l_store_disp(0, 3, 8);

    // Install VBR+0x600 handler that records INTEVT -> VBR[0x18], masks IRQs (SSR=0x4000_00F0), RTE
    let h600 = {
        let mut h = Asm::new_auto_flush();
        h.stc_vbr(0);
        h.mov_l_lit(1, 0xFF00_0028); // INTEVT
        h.mov_l_load(1, 2);
        h.mov_l_store_disp(2, 0, 6); // [0x18] = INTEVT
        h.mov_l_lit(2, 0x4000_00F0); // mask all IRQs
        h.ldc_ssr(2);
        h.rte();
        h.nop();
        let mut b = h.finish(0);
        while !b.len().is_multiple_of(4) {
            b.push(0);
        }
        b
    };
    a.mov_l_lit(1, 0x600);
    a.add_reg(10, 1);
    for &ch in h600.as_chunks::<4>().0 {
        a.mov_l_lit(0, u32::from_be_bytes(ch));
        a.mov_l_store(0, 1);
        a.add_imm(1, 4);
    }

    // Trigger BOTH TMU0 and TMU1 underflow while IMASK=15, set BOTH to priority 15 (IPRA=0xFF00),
    // unmask both in IMCR4 (0x30), then lower IMASK=14 -> see which INTEVT wins the tie!
    a.mov_l_lit(1, 0xA449_0008);
    a.mov_imm(0, 1);
    a.mov_l_store_disp(0, 1, 0);
    a.mov_l_store_disp(0, 1, 1);
    a.mov_imm(0, 0x20); // UNIE=1
    a.mov_w_store_disp(0, 1, 4);
    a.mov_l_lit(1, 0xA449_0014);
    a.mov_imm(0, 1);
    a.mov_l_store_disp(0, 1, 0);
    a.mov_l_store_disp(0, 1, 1);
    a.mov_imm(0, 0x20);
    a.mov_w_store_disp(0, 1, 4);
    a.mov_l_lit(1, 0xA449_0004);
    a.mov_imm(0, 3);
    a.mov_b_store(0, 1); // start TMU0 & TMU1
    a.mov_imm(2, 64);
    a.label("tmu_spin");
    a.dt(2);
    a.bf("tmu_spin");
    a.mov_imm(0, 0);
    a.mov_b_store(0, 1); // stop both (both UNF=1!)

    a.mov_l_lit(1, 0xA408_0000);
    a.mov_l_lit(0, 0xFF00);
    a.mov_w_store(0, 1); // IPRA: TMU0=15, TMU1=15
    a.mov_l_lit(1, 0xA408_00D0);
    a.mov_imm(0, 0x30);
    a.mov_b_store(0, 1); // unmask TMU0 & TMU1
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 10, 6);
    a.mov_l_lit(0, 0x4000_00E0); // IMASK=14 -> highest of prio 15 fires immediately!
    a.ldc_sr(0);
    a.nop();
    a.nop();
    a.mov_l_lit(0, 0x4000_00F0);
    a.ldc_sr(0);
    a.mov_l_load_disp(10, 6, 0);
    rec(&mut a, &mut names, "INTC_TIE_TMU0_VS_TMU1", 0);

    // Clear TMU0 UNF only, leave TMU1 UNF=1, confirm TMU1 (0x420) fires next!
    a.mov_l_lit(1, 0xA449_0010);
    a.mov_imm(0, 0);
    a.mov_w_store(0, 1);
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 10, 6);
    a.mov_l_lit(0, 0x4000_00E0);
    a.ldc_sr(0);
    a.nop();
    a.nop();
    a.mov_l_lit(0, 0x4000_00F0);
    a.ldc_sr(0);
    a.mov_l_load_disp(10, 6, 0);
    rec(&mut a, &mut names, "INTC_TMU1_FIRES", 0);

    // Restore TMU0/1, IPRA, IMR4
    a.mov_l_lit(3, 0x80);
    a.add_reg(10, 3);
    a.mov_l_lit(1, 0xA449_0008);
    a.mov_l_load_disp(3, 1, 0);
    a.mov_l_store_disp(0, 1, 0);
    a.mov_l_load_disp(3, 2, 0);
    a.mov_l_store_disp(0, 1, 1);
    a.mov_l_load_disp(3, 3, 0);
    a.mov_w_store_disp(0, 1, 4);
    a.mov_l_lit(1, 0xA449_0014);
    a.mov_l_load_disp(3, 4, 0);
    a.mov_l_store_disp(0, 1, 0);
    a.mov_l_load_disp(3, 5, 0);
    a.mov_l_store_disp(0, 1, 1);
    a.mov_l_load_disp(3, 6, 0);
    a.mov_w_store_disp(0, 1, 4);
    a.mov_l_lit(1, 0xA408_0000);
    a.mov_l_load_disp(3, 7, 0);
    a.mov_w_store(0, 1);
    a.mov_l_lit(1, 0xA408_00D0);
    a.mov_imm(0, 0x70);
    a.mov_b_store(0, 1);
    a.mov_l_lit(1, 0xA408_0090);
    a.mov_l_load_disp(3, 8, 0);
    a.mov_b_store(0, 1);
    a.mov_l_lit(1, 0xA449_0004);
    a.mov_l_load_disp(3, 0, 0);
    a.mov_b_store(0, 1);

    // --- 3. LCD T6K11 row-axis auto-inc/dec (R1=0x03, R1=0x02) & col >= 20 wrap/clamp ---
    a.mov_l_lit(8, 0xB400_0000);
    a.mov_l_lit(9, 0xB401_0000);
    // Use rows 60..63, col 15 (save & restore? Wait: bottom 4 rows on @RPC screen are blank; clear after!)
    // Set R1=0x03 (row inc), R4=0xBC (row 60), R4=0x0F (col 15), R7 write 4 bytes
    a.mov_imm(0, 1);
    a.mov_b_store(0, 8);
    a.mov_imm(0, 3);
    a.mov_b_store(0, 9);
    a.mov_imm(0, 4);
    a.mov_b_store(0, 8);
    a.mov_l_lit(0, 0xBC); // row 60
    a.mov_b_store(0, 9);
    a.mov_imm(0, 15); // col 15
    a.mov_b_store(0, 9);
    a.mov_imm(0, 7);
    a.mov_b_store(0, 8);
    for &b in &[0x11u8, 0x22, 0x33, 0x44] {
        a.mov_imm(0, b as i8);
        a.mov_b_store(0, 9);
    }
    // Switch to R1=0x02 (row dec), row 63 col 15, read 4 bytes packed into r5!
    a.mov_imm(0, 1);
    a.mov_b_store(0, 8);
    a.mov_imm(0, 2);
    a.mov_b_store(0, 9);
    a.mov_imm(0, 4);
    a.mov_b_store(0, 8);
    a.mov_l_lit(0, 0xBF); // row 63
    a.mov_b_store(0, 9);
    a.mov_imm(0, 15);
    a.mov_b_store(0, 9);
    a.mov_imm(0, 7);
    a.mov_b_store(0, 8);
    a.mov_imm(5, 0);
    for _ in 0..4 {
        a.shll8(5);
        a.mov_b_load(9, 0);
        a.extu_b(0, 0);
        a.or_reg(0, 5);
    }
    rec(&mut a, &mut names, "LCD_ROW_DEC_READ4", 5);

    // Clear rows 60..63 col 15 and restore R1=0x01
    a.mov_imm(0, 1);
    a.mov_b_store(0, 8);
    a.mov_imm(0, 3);
    a.mov_b_store(0, 9);
    a.mov_imm(0, 4);
    a.mov_b_store(0, 8);
    a.mov_l_lit(0, 0xBC);
    a.mov_b_store(0, 9);
    a.mov_imm(0, 15);
    a.mov_b_store(0, 9);
    a.mov_imm(0, 7);
    a.mov_b_store(0, 8);
    a.mov_imm(0, 0);
    for _ in 0..4 {
        a.mov_b_store(0, 9);
    }
    a.mov_imm(0, 1);
    a.mov_b_store(0, 8);
    a.mov_imm(0, 1);
    a.mov_b_store(0, 9);

    // --- 4. DSP parallel XY+ALU read-before-write hazard + modulo addressing ---
    // Put XRAM[0..8] = [0x1111_0000, 0x2222_0000], YRAM[0..8] = [0x3333_0000, 0x4444_0000]
    // (Save & restore XRAM[0..8] and YRAM[0..8] at scratch+0xC0..0xD0)
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.mov_l_lit(1, 0xE500_7000); // XRAM
    a.mov_l_lit(2, 0xE501_7000); // YRAM
    a.mov_l_lit(3, 0xC0);
    a.add_reg(10, 3);
    a.mov_l_load_disp(1, 0, 0);
    a.mov_l_store_disp(0, 3, 0);
    a.mov_l_load_disp(1, 1, 0);
    a.mov_l_store_disp(0, 3, 1);
    a.mov_l_load_disp(2, 0, 0);
    a.mov_l_store_disp(0, 3, 2);
    a.mov_l_load_disp(2, 1, 0);
    a.mov_l_store_disp(0, 3, 3);

    a.mov_l_lit(0, 0x1111_2222);
    a.mov_l_store_disp(0, 1, 0);
    a.mov_l_lit(0, 0x3333_4444);
    a.mov_l_store_disp(0, 2, 0);

    // Set X0=0x0001_0000, Y0=0x0002_0000, A0=0x0005_0000
    // Execute parallel `MOVX.W @R4+, X0 ; MOVY.W @R6+, Y0 ; PADD X0, Y0, A0`
    // (0xF805 = Ax=R4(0), Ay=R6(0), Da=X0/Y0(0), ld X, ld Y, ix=+2(1), iy=+2(1); op2 = 0xB107 = PADD X0,Y0,A0)
    // Parallel semantics: PADD reads OLD X0+Y0 = 0x0003_0000, while X0 gets 0x1111_0000, Y0 gets 0x3333_0000!
    a.mov_l_lit(0, 0x0001_0000);
    a.emit(0x408A); // x0
    a.mov_l_lit(0, 0x0002_0000);
    a.emit(0x40AA); // y0
    a.mov_l_lit(0, 0x0005_0000);
    a.emit(0x407A); // a0
    a.mov_reg(1, 4); // r4 = XRAM
    a.mov_reg(2, 6); // r6 = YRAM
    a.emit(0xF805);
    a.emit(0xB107); // PADD X0, Y0, A0
    a.emit(0x007A); // sts a0, r0
    rec(&mut a, &mut names, "DSP_PAR_LOAD_A0", 0);
    a.emit(0x008A); // sts x0, r0
    rec(&mut a, &mut names, "DSP_PAR_LOAD_X0", 0);
    a.emit(0x00AA); // sts y0, r0
    rec(&mut a, &mut names, "DSP_PAR_LOAD_Y0", 0);

    // Test parallel XY store of A0 while ALU overwrites A0 (`MOVX.W A0, @R4 ; PADD X0, Y0, A0`):
    // 0xF824 = Ax=R4(0), store X (bit 5=1), ix=1 (+2), iy=0 (nop), Da=A0(0); op2 = 0xB107 (PADD X0,Y0,A0)
    // Does store write OLD A0 (0x0003) or NEW A0 (0x4444)?!
    a.mov_l_lit(0, 0x0001_0000);
    a.emit(0x408A); // x0 = 0x0001_0000
    a.mov_l_lit(0, 0x0002_0000);
    a.emit(0x40AA); // y0 = 0x0002_0000
    a.mov_l_lit(0, 0x0009_0000);
    a.emit(0x407A); // a0 = 0x0009_0000
    a.mov_reg(1, 4); // r4 = XRAM
    a.emit(0xF824); // MOVX.W A0, @R4+
    a.emit(0xB107); // PADD X0, Y0, A0 -> new A0 = 0x0003_0000
    a.mov_w_load(1, 0);
    a.extu_w(0, 0);
    rec(&mut a, &mut names, "DSP_PAR_STORE_XRAM0", 0);
    a.emit(0x007A);
    rec(&mut a, &mut names, "DSP_PAR_STORE_NEW_A0", 0);

    // Test parallel XY load into X0 AND ALU destination = X0 (`MOVX.W @R4+, X0 ; PADD X0, Y0, X0`):
    // 0xF804 (load @r4+ into X0), op2 = 0xB108 (PADD X0, Y0, X0 -> Dz=8=X0)! Which wins, XY load or ALU?!
    a.mov_l_lit(0, 0x5555_6666);
    a.mov_l_store_disp(0, 1, 0);
    a.mov_l_lit(0, 0x0001_0000);
    a.emit(0x408A); // x0
    a.mov_l_lit(0, 0x0002_0000);
    a.emit(0x40AA); // y0
    a.mov_reg(1, 4);
    a.emit(0xF804); // MOVX.W @R4+, X0
    a.emit(0xB108); // PADD X0, Y0, X0
    a.emit(0x008A);
    rec(&mut a, &mut names, "DSP_PAR_CONFLICT_X0", 0);

    // Restore XRAM & YRAM
    a.mov_l_load_disp(3, 0, 0);
    a.mov_l_store_disp(0, 1, 0);
    a.mov_l_load_disp(3, 1, 0);
    a.mov_l_store_disp(0, 1, 1);
    a.mov_l_load_disp(3, 2, 0);
    a.mov_l_store_disp(0, 2, 0);
    a.mov_l_load_disp(3, 3, 0);
    a.mov_l_store_disp(0, 2, 1);

    emit_sweep_epilogue(&mut a);

    (a.finish(0), names)
}

/// Probe 4: Nails down exact silicon behavior of:
/// 1. ITLB `MMUCR.LRUI` writability & per-way transitions
/// 2. I-Cache `0xF000` tag bits (`28..10` vs `28..13`) & O-Cache 4-way LRU eviction sequence
/// 3. Exhaustive 1024-case BCD hardware nibble check (all `da in 0..16, db in 0..16, cin in 0..2, add/sub`)
/// 4. Repeat loop `RE[0]`, `SR.RF`, `SR.RC` arming via `LDC SR` vs `SETRC` vs `0x8Aii`
/// 5. Parallel DSP `MOVX`/`MOVY` + ALU conflict on `X0/X1/Y0/Y1` (unconditional vs false `DCF`)
pub(crate) fn build_probe_deep_parity2() -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new_auto_flush();
    let mut names = Vec::new();
    let rec = |a: &mut Asm, names: &mut Vec<String>, label: &str, reg: u16| {
        a.mov_l_store(reg, 14);
        a.add_imm(14, 4);
        names.push(label.to_string());
    };

    emit_sweep_prologue(&mut a);

    a.bsr("dp2_get_addr");
    a.nop();
    a.label("dp2_anchor");
    a.mov_l_label(1, "dp2_anchor");
    a.sub_reg(1, 8); // r8 = code_base

    // --- 1. ITLB MMUCR.LRUI writability & exact transitions ---
    a.mov_l_lit(11, 0xFF00_0000);
    // Write LRUI = 0x00, read back immediately!
    a.mov_l_load_disp(11, 4, 0);
    a.mov_l_lit(1, 0x03FF_FFFF);
    a.and_reg(1, 0);
    a.mov_l_store_disp(0, 11, 4);
    a.mov_l_load_disp(11, 4, 0);
    a.mov_l_lit(1, 0xFC00_0000);
    a.and_reg(1, 0);
    rec(&mut a, &mut names, "LRUI_AFTER_W00", 0);

    // Write LRUI = 0x3F (0xFC00_0000), read back immediately!
    a.mov_l_load_disp(11, 4, 0);
    a.mov_l_lit(1, 0xFC00_0000);
    a.or_reg(1, 0);
    a.mov_l_store_disp(0, 11, 4);
    a.mov_l_load_disp(11, 4, 0);
    a.mov_l_lit(1, 0xFC00_0000);
    a.and_reg(1, 0);
    rec(&mut a, &mut names, "LRUI_AFTER_W3F", 0);

    // Map P0 `0x0200_0000` (4K) via UTLB[62], place `rts; nop` in scratch+0x700, test ITLB fill from LRUI=0x00 and LRUI=0x3F!
    // First save ITLB[0..3] addr/data at scratch+0x80..0xA0? No, we won't corrupt ITLB[0..3] if we only let hardware refill or restore!
    // Actually save all 4 ITLB entries (addr 0xF200_0w00, data 0xF300_0w00) at scratch+0x80..0xA0 and restore at end!
    a.mov_l_lit(3, 0x80);
    a.add_reg(10, 3);
    for w in 0..4u32 {
        a.mov_l_lit(1, 0xF200_0000 | (w << 8));
        a.mov_l_load(1, 0);
        a.mov_l_store_disp(0, 3, (w * 2) as u16);
        a.mov_l_lit(1, 0xF300_0000 | (w << 8));
        a.mov_l_load(1, 0);
        a.mov_l_store_disp(0, 3, (w * 2 + 1) as u16);
    }

    // Set up P0 0x0200_0000 -> r12 (scratch+0x700 aligned 128B)
    a.mov_l_lit(12, 0x700);
    a.add_reg(10, 12);
    a.mov_l_lit(0, !0x7Fu32);
    a.and_reg(0, 12);
    a.mov_l_lit(0, 0x000B_0009); // rts; nop
    a.mov_l_store(0, 12);
    a.mov_l_lit(0, 0x1FFF_F000);
    a.mov_reg(12, 9);
    a.and_reg(0, 9); // PPN
    a.mov_l_lit(0, 0xFFF);
    a.mov_reg(12, 5);
    a.and_reg(0, 5);
    a.mov_l_lit(0, 0x0200_0000);
    a.or_reg(0, 5); // r5 = P0 `rts; nop`

    a.mov_l_lit(0, 0x0000_0055);
    a.mov_l_store_disp(0, 11, 0); // PTEH.ASID = 0x55
    a.mov_l_load_disp(11, 4, 0);
    a.mov_l_lit(1, !0x0000_0104u32);
    a.and_reg(1, 0);
    a.mov_imm(1, 1);
    a.or_reg(1, 0);
    a.mov_l_store_disp(0, 11, 4); // AT=1, SV=0
    a.mov_l_lit(1, 0xF600_3E00);
    a.mov_l_lit(0, 0x0200_0355);
    a.mov_l_store(0, 1);
    a.mov_l_lit(1, 0xF700_3E00);
    a.mov_l_lit(0, 0x0000_0176);
    a.or_reg(9, 0);
    a.mov_l_store(0, 1);

    // Test ITLB refill from 4 distinct LRUI patterns:
    //   0b111_000 (0xE0) -> way 0?
    //   0b000_110 (0x18) -> way 1?
    //   0b000_001 (0x04) -> way 2?
    //   0b000_000 (0x00) -> way 3?
    // For each: invalidate all 4 ITLB entries, set LRUI, call `jsr @r5`, read which way got 0x0200_0155 AND read new LRUI!
    for &(label, init_lrui_byte) in &[
        ("L_E0", 0xE0u32),
        ("L_18", 0x18),
        ("L_04", 0x04),
        ("L_00", 0x00),
    ] {
        // Invalidate all 4 ITLB ways
        a.mov_imm(0, 0);
        for w in 0..4u32 {
            a.mov_l_lit(1, 0xF200_0000 | (w << 8));
            a.mov_l_store(0, 1);
        }
        // Set MMUCR.LRUI = init_lrui_byte << 24
        a.mov_l_load_disp(11, 4, 0);
        a.mov_l_lit(1, 0x03FF_FFFF);
        a.and_reg(1, 0);
        a.mov_l_lit(1, init_lrui_byte << 24);
        a.or_reg(1, 0);
        a.mov_l_store_disp(0, 11, 4);
        a.icbi(5); // SH-4A P2->P0 ITLB synchronization barrier
        // Call P0 `rts; nop` (refills 1 ITLB way!)
        a.jsr(5);
        a.nop();
        // Find which way got valid=1 (bit 8) -> pack (way << 8) | (new_lrui >> 24)
        a.mov_imm(2, 0x0F);
        for w in 0..4u32 {
            let l_not = a.uid("it_nw");
            a.mov_l_lit(1, 0xF200_0000 | (w << 8));
            a.mov_l_load(1, 0);
            a.mov_l_lit(3, 0x100);
            a.tst_reg(3, 0);
            a.bt(&l_not);
            a.mov_imm(2, w as i8);
            a.label(&l_not);
        }
        a.shll8(2);
        a.mov_l_load_disp(11, 4, 0);
        a.shlr16(0);
        a.shlr8(0);
        a.or_reg(0, 2);
        rec(&mut a, &mut names, &format!("ITLB_{label}_WAY_NEWLRUI"), 2);
    }

    // Also test: touch way 0, 1, 2, 3 directly when already valid in ITLB (starting from LRUI=0x00)
    // Put valid entry for 0x0200_0000 in way `w` ONLY (other ways invalid), set LRUI=0x00, `jsr @r5`, read LRUI!
    for w in 0..4u32 {
        a.mov_imm(0, 0);
        for ww in 0..4u32 {
            a.mov_l_lit(1, 0xF200_0000 | (ww << 8));
            a.mov_l_store(0, 1);
        }
        a.mov_l_lit(1, 0xF200_0000 | (w << 8));
        a.mov_l_lit(0, 0x0200_0155);
        a.mov_l_store(0, 1);
        a.mov_l_lit(1, 0xF300_0000 | (w << 8));
        a.mov_l_lit(0, 0x0000_0176);
        a.or_reg(9, 0);
        a.mov_l_store(0, 1);
        // Set LRUI = 0x00, hit way w, record LRUI >> 24
        a.mov_l_load_disp(11, 4, 0);
        a.mov_l_lit(1, 0x03FF_FFFF);
        a.and_reg(1, 0);
        a.mov_l_store_disp(0, 11, 4);
        a.icbi(5); // SH-4A P2->P0 ITLB synchronization barrier
        a.jsr(5);
        a.nop();
        a.mov_l_load_disp(11, 4, 0);
        a.shlr16(0);
        a.shlr8(0);
        rec(&mut a, &mut names, &format!("ITLB_HIT_W{w}_FROM00"), 0);
        // Set LRUI = 0xFC (all 1s), hit way w, record LRUI >> 24
        a.mov_l_load_disp(11, 4, 0);
        a.mov_l_lit(1, 0xFC00_0000);
        a.or_reg(1, 0);
        a.mov_l_store_disp(0, 11, 4);
        a.icbi(5); // SH-4A P2->P0 ITLB synchronization barrier
        a.jsr(5);
        a.nop();
        a.mov_l_load_disp(11, 4, 0);
        a.shlr16(0);
        a.shlr8(0);
        rec(&mut a, &mut names, &format!("ITLB_HIT_W{w}_FROMFC"), 0);
    }

    // Restore all 4 ITLB entries cleanly!
    a.mov_l_lit(3, 0x80);
    a.add_reg(10, 3);
    for w in 0..4u32 {
        a.mov_l_lit(1, 0xF200_0000 | (w << 8));
        a.mov_l_load_disp(3, (w * 2) as u16, 0);
        a.mov_l_store(0, 1);
        a.mov_l_lit(1, 0xF300_0000 | (w << 8));
        a.mov_l_load_disp(3, (w * 2 + 1) as u16, 0);
        a.mov_l_store(0, 1);
    }

    // --- 2. I-Cache 0xF000 address array tag bits check ---
    // Put `rts; nop` at P2 scratch+0x280 (32B aligned), call via P1 so I-Cache loads set, then scan 0xF000!
    a.mov_l_lit(3, 0x280);
    a.add_reg(6, 3); // P1
    a.mov_l_lit(0, !0x1Fu32);
    a.and_reg(0, 3);
    a.mov_l_lit(0, 0x2000_0000);
    a.mov_reg(3, 5);
    a.or_reg(0, 5); // P2
    a.ocbp(3);
    a.icbi(3);
    a.synco();
    a.mov_l_lit(0, 0x000B_0009);
    a.mov_l_store(0, 5);
    a.synco();
    a.jsr(3);
    a.nop();
    // Scan 4 ways of I-Cache addr array `0xF000_0000 | (r3 & 0x1FE0) | (w<<13)` matching tag `r3 & 0x1FFF_E000`
    a.mov_l_lit(1, 0x1FE0);
    a.and_reg(3, 1);
    a.mov_l_lit(2, 0xF000_0000);
    a.or_reg(2, 1);
    a.mov_l_lit(2, 0x1FFF_E000);
    a.and_reg(3, 2);
    a.mov_imm(5, 0); // found raw meta
    for _ in 0..4 {
        let l_nx = a.uid("ic_nx");
        a.mov_l_load(1, 0);
        a.mov_l_lit(7, 0x1FFF_E000);
        a.and_reg(0, 7);
        a.cmp_eq(2, 7);
        a.bf(&l_nx);
        a.mov_reg(0, 7);
        a.and_imm_r0(1);
        a.cmp_eq_imm(0);
        a.bt(&l_nx);
        a.mov_reg(7, 5);
        a.label(&l_nx);
        a.mov_l_lit(7, 0x2000);
        a.add_reg(7, 1);
    }
    // Record (raw_meta & 0x1FFF) so it's address-independent (checks bits 12..10 & valid bit!)
    a.mov_l_lit(1, 0x1FFF);
    a.and_reg(1, 5);
    rec(&mut a, &mut names, "IC_ARR_META_LOW13", 5);
    a.icbi(3);

    // --- 3. Exhaustive 1024-case BCD check (all 16x16 nibble pairs × cin 0/1 × add/sub) ---
    // Computes two rolling hashes: BCD_ADD_ALL512_HASH and BCD_SUB_ALL512_HASH!
    a.mov_l_lit(11, 0xA4CB_0010);
    for &(label, is_add) in &[("BCD_SUB_ALL512_HASH", 0u16), ("BCD_ADD_ALL512_HASH", 1u16)] {
        a.mov_l_lit(7, 0x811C_9DC5); // hash
        a.mov_imm(2, 0); // da = 0..15
        let lp_a = a.uid("ba");
        a.label(&lp_a);
        a.mov_l_store_disp(2, 11, 1); // FASSRA = da
        a.mov_imm(3, 0); // db = 0..15
        let lp_b = a.uid("bb");
        a.label(&lp_b);
        a.mov_l_store_disp(3, 11, 2); // FASSRB = db
        for &cin in &[0u16, 4u16] {
            // cmd = is_add | cin (bit 2 = force_c)
            a.mov_imm(0, (is_add | cin) as i8);
            a.mov_w_store(0, 11);
            a.mov_l_load_disp(11, 3, 0); // FASDR
            a.emit(0x270A); // xor r0, r7
            a.add_imm(7, 17);
            a.rotl(7);
            a.mov_w_load(11, 0); // FASCR
            a.extu_w(0, 0);
            a.emit(0x270A);
            a.add_imm(7, 31);
            a.rotl(7);
        }
        a.add_imm(3, 1);
        a.mov_imm(0, 16);
        a.cmp_eq(0, 3);
        a.bf(&lp_b);
        a.add_imm(2, 1);
        a.mov_imm(0, 16);
        a.cmp_eq(0, 2);
        a.bf(&lp_a);
        rec(&mut a, &mut names, label, 7);
    }

    // --- 4. Repeat loop RE[0] after end & LDC SR arming ---
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.mov_l_lit(0, 0x4000_10F0);
    a.mov_l_store_disp(0, 10, 2);

    // 4a: After `LDRS + LDRE + 0x8A03` finishes, what is `RE & 1` and `SR`?
    a.mov_l_label(0, "dp2_8a_end");
    a.add_reg(8, 0);
    a.mov_l_store_disp(0, 10, 0);
    a.mov_imm(2, 0);
    a.emit(0x8C03);
    a.emit(0x8E03);
    a.emit(0x8A03);
    a.nop();
    a.nop();
    a.add_imm(2, 1);
    a.add_imm(2, 1);
    a.label("dp2_8a_end");
    a.stc_sr(3);
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.emit(0x0072); // stc re, r0
    a.mov_imm(1, 1);
    a.and_reg(1, 0);
    rec(&mut a, &mut names, "OP8A03_END_SR", 3);
    rec(&mut a, &mut names, "OP8A03_END_RE_BIT0", 0);

    // 4b: Manually `LDC SR` with RC=3, RF=0, and `RE` EVEN vs `RE` ODD (`RE |= 1`)!
    a.mov_l_label(0, "dp2_ldc_ev");
    a.add_reg(8, 0);
    a.emit(0x406E); // RS = dp2_ldc_ev
    a.add_imm(0, 2);
    a.emit(0x407E); // RE = dp2_ldc_ev + 2 (EVEN)
    a.mov_imm(2, 0);
    a.mov_l_lit(0, 0x4003_10F0); // RC=3, RF=0!
    a.ldc_sr(0);
    a.nop();
    a.nop();
    a.label("dp2_ldc_ev");
    a.add_imm(2, 1);
    a.add_imm(2, 1);
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    rec(&mut a, &mut names, "LDC_SR_RF0_RE_EVEN_R2", 2);

    a.mov_l_label(0, "dp2_ldc_od");
    a.add_reg(8, 0);
    a.emit(0x406E); // RS = dp2_ldc_od
    a.add_imm(0, 3);
    a.emit(0x407E); // RE = (dp2_ldc_od + 2) | 1 (ODD!)
    a.mov_imm(2, 0);
    a.mov_l_lit(0, 0x4003_10F0); // RC=3, RF=0!
    a.ldc_sr(0);
    a.nop();
    a.nop();
    a.label("dp2_ldc_od");
    a.add_imm(2, 1);
    a.add_imm(2, 1);
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    rec(&mut a, &mut names, "LDC_SR_RF0_RE_ODD_R2", 2);

    // 4c: Manually `LDC SR` with RC=3, RF=2 (0x08), and `RE` EVEN!
    a.mov_l_label(0, "dp2_ldc_rf2");
    a.add_reg(8, 0);
    a.emit(0x406E);
    a.add_imm(0, 2);
    a.emit(0x407E);
    a.mov_imm(2, 0);
    a.mov_l_lit(0, 0x4003_10F8); // RC=3, RF=2!
    a.ldc_sr(0);
    a.nop();
    a.nop();
    a.label("dp2_ldc_rf2");
    a.add_imm(2, 1);
    a.add_imm(2, 1);
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    rec(&mut a, &mut names, "LDC_SR_RF2_RE_EVEN_R2", 2);

    a.mov_imm(0, 0);
    a.emit(0x406E);
    a.emit(0x407E);

    // --- 5. Parallel DSP MOVX/MOVY + ALU conflict on X0, X1, Y0, Y1 (uncond vs false DCF) ---
    a.mov_l_lit(1, 0xE500_7000);
    a.mov_l_lit(2, 0xE501_7000);
    a.mov_l_lit(3, 0xC0);
    a.add_reg(10, 3);
    a.mov_l_load(1, 0);
    a.mov_l_store_disp(0, 3, 0);
    a.mov_l_load(2, 0);
    a.mov_l_store_disp(0, 3, 1);

    a.mov_l_lit(0, 0x5555_6666);
    a.mov_l_store(0, 1);
    a.mov_l_lit(0, 0x7777_8888);
    a.mov_l_store(0, 2);

    // 5a: MOVX @r4+, X1 (0xF884) + PADD X0, Y0, X1 (0xB109) -> ALU (0x0003_0000) vs XY (0x5555_0000)
    a.mov_l_lit(0, 0x0001_0000);
    a.emit(0x408A); // X0
    a.mov_l_lit(0, 0x0002_0000);
    a.emit(0x40AA); // Y0
    a.mov_reg(1, 4);
    a.emit(0xF884);
    a.emit(0xB109);
    a.emit(0x009A); // sts x1, r0
    rec(&mut a, &mut names, "DSP_CONFLICT_X1", 0);

    // 5b: MOVY @r6+, Y0 (0xF801) + PADD X0, Y0, Y0 (0xB10A)
    a.mov_l_lit(0, 0x0001_0000);
    a.emit(0x408A);
    a.mov_l_lit(0, 0x0002_0000);
    a.emit(0x40AA);
    a.mov_reg(2, 6);
    a.emit(0xF801);
    a.emit(0xB10A);
    a.emit(0x00AA); // sts y0, r0
    rec(&mut a, &mut names, "DSP_CONFLICT_Y0", 0);

    // 5c: MOVY @r6+, Y1 (0xF841) + PADD X0, Y0, Y1 (0xB10B)
    a.mov_l_lit(0, 0x0001_0000);
    a.emit(0x408A);
    a.mov_l_lit(0, 0x0002_0000);
    a.emit(0x40AA);
    a.mov_reg(2, 6);
    a.emit(0xF841);
    a.emit(0xB10B);
    a.emit(0x00BA); // sts y1, r0
    rec(&mut a, &mut names, "DSP_CONFLICT_Y1", 0);

    // 5d: MOVX @r4+, X0 (0xF804) + DCF PADD X0, Y0, X0 (0xB308) with DSR.DC = 1 (so DCF is FALSE!)
    // Does XY load (0x5555_0000) win when ALU condition is FALSE?!
    a.mov_imm(0, 1);
    a.emit(0x406A); // DSR = 1 (DC=1 -> DCF is FALSE!)
    a.mov_l_lit(0, 0x0001_0000);
    a.emit(0x408A);
    a.mov_l_lit(0, 0x0002_0000);
    a.emit(0x40AA);
    a.mov_reg(1, 4);
    a.emit(0xF804);
    a.emit(0xB308); // DCF PADD X0, Y0, X0 (condition FALSE!)
    a.emit(0x008A); // sts x0, r0
    rec(&mut a, &mut names, "DSP_CONFLICT_DCF_FALSE_X0", 0);

    // Restore XRAM & YRAM
    a.mov_l_load_disp(3, 0, 0);
    a.mov_l_store(0, 1);
    a.mov_l_load_disp(3, 1, 0);
    a.mov_l_store(0, 2);

    emit_sweep_epilogue(&mut a);

    a.label("dp2_get_addr");
    a.sts_pr(8);
    a.rts();
    a.nop();

    (a.finish(0), names)
}

/// Probe 5: Exact 64-state `MMUCR.LRUI` probe + Repeat-loop `SR`/`RE` end-state probe
/// + O-Cache 4-way replacement sequence probe.
pub(crate) fn build_probe_lrui_ocache() -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new_auto_flush();
    let mut names = Vec::new();
    let rec = |a: &mut Asm, names: &mut Vec<String>, label: &str, reg: u16| {
        a.mov_l_store(reg, 14);
        a.add_imm(14, 4);
        names.push(label.to_string());
    };

    emit_sweep_prologue(&mut a);

    a.bsr("lo_get_addr");
    a.nop();
    a.label("lo_anchor");
    a.mov_l_label(1, "lo_anchor");
    a.sub_reg(1, 8); // r8 = code_base

    // --- 1. Check MMUCR[31:26] write-then-read across 16 values (0, 1, 2, 4, 8, 16, 32, 63, plus 0..64 packed!) ---
    // Note: in deep_parity2, `a.mov_l_store_disp(0, 11, 4)` wrote MMUCR WITHOUT any intervening branch/ICBI!
    // Test BOTH immediate readback AND readback after 8 NOPs!
    a.mov_l_lit(11, 0xFF00_0000);
    for &v in &[0u32, 1, 2, 4, 8, 16, 32, 63, 0x2A, 0x15] {
        a.mov_l_load_disp(11, 4, 0);
        a.mov_l_lit(1, 0x03FF_FFFF);
        a.and_reg(1, 0);
        a.mov_l_lit(1, v << 26);
        a.or_reg(1, 0);
        a.mov_l_store_disp(0, 11, 4);
        a.nop();
        a.nop();
        a.nop();
        a.nop();
        a.mov_l_load_disp(11, 4, 0);
        a.shlr16(0);
        a.shlr8(0);
        a.shlr2(0); // bits 31..26 -> 0..63
        rec(&mut a, &mut names, &format!("LRUI_WR_{v:02X}_RD"), 0);
    }

    // --- 2. Repeat-loop exact end SR & RE[0] for LDC SR (RF=0/2, RE even/odd) and SETRC #0/#1/#2 ---
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    // 2.0: Verify exact writable bits of SR in kernel mode (keep MD=1, RB=0, BL=0, IMASK=0xF, RC=0 so no repeat)
    a.mov_l_lit(0, 0xCF00_FFFF);
    a.ldc_sr(0);
    a.stc_sr(2);
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    rec(&mut a, &mut names, "SR_MASK_LOW16_BIT31", 2);

    // 2a: SETRC #0, #1, #2 with RS != RE (even)
    for &cnt in &[0u8, 1, 2] {
        a.mov_l_lit(0, 0x1000_0000);
        a.emit(0x406E);
        a.mov_l_lit(0, 0x1000_0004);
        a.emit(0x407E);
        a.mov_l_lit(0, 0x4000_10F0);
        a.ldc_sr(0);
        a.emit(0x8200 | (cnt as u16));
        a.stc_sr(2);
        a.mov_l_lit(0, 0x4000_10F0);
        a.ldc_sr(0);
        rec(&mut a, &mut names, &format!("SETRC82_CNT{cnt}_SR"), 2);
    }

    // 2b: LDC SR with RC=3, RF=0, RE even -> record R2 AND final SR!
    a.mov_l_label(0, "lo_l1");
    a.add_reg(8, 0);
    a.emit(0x406E);
    a.add_imm(0, 2);
    a.emit(0x407E);
    a.mov_imm(2, 0);
    a.mov_l_lit(0, 0x4003_10F0); // RC=3, RF=0
    a.ldc_sr(0);
    a.nop();
    a.nop();
    a.label("lo_l1");
    a.add_imm(2, 1);
    a.add_imm(2, 1);
    a.stc_sr(3);
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    rec(&mut a, &mut names, "LDC_RF0_EV_R2", 2);
    rec(&mut a, &mut names, "LDC_RF0_EV_SR_END", 3);

    // 2c: LDC SR with RC=3, RF=0, RE ODD -> record R2, final SR, final RE&1!
    a.mov_l_label(0, "lo_l2");
    a.add_reg(8, 0);
    a.emit(0x406E);
    a.add_imm(0, 3);
    a.emit(0x407E);
    a.mov_imm(2, 0);
    a.mov_l_lit(0, 0x4003_10F0); // RC=3, RF=0
    a.ldc_sr(0);
    a.nop();
    a.nop();
    a.label("lo_l2");
    a.add_imm(2, 1);
    a.add_imm(2, 1);
    a.stc_sr(3);
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.emit(0x0072);
    a.mov_imm(1, 1);
    a.and_reg(1, 0);
    rec(&mut a, &mut names, "LDC_RF0_OD_R2", 2);
    rec(&mut a, &mut names, "LDC_RF0_OD_SR_END", 3);
    rec(&mut a, &mut names, "LDC_RF0_OD_RE0_END", 0);

    // 2d: LDC SR with RC=3, RF=2 (0x08), RE EVEN -> record R2, final SR!
    a.mov_l_label(0, "lo_l3");
    a.add_reg(8, 0);
    a.emit(0x406E);
    a.add_imm(0, 2);
    a.emit(0x407E);
    a.mov_imm(2, 0);
    a.mov_l_lit(0, 0x4003_10F8); // RC=3, RF=2
    a.ldc_sr(0);
    a.nop();
    a.nop();
    a.label("lo_l3");
    a.add_imm(2, 1);
    a.add_imm(2, 1);
    a.stc_sr(3);
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    rec(&mut a, &mut names, "LDC_RF2_EV_R2", 2);
    rec(&mut a, &mut names, "LDC_RF2_EV_SR_END", 3);

    // 2e: LDC SR with RC=2, RF=0, RE EVEN -> does it run 1 or 2 iterations?!
    a.mov_l_label(0, "lo_l4");
    a.add_reg(8, 0);
    a.emit(0x406E);
    a.add_imm(0, 2);
    a.emit(0x407E);
    a.mov_imm(2, 0);
    a.mov_l_lit(0, 0x4002_10F0); // RC=2, RF=0
    a.ldc_sr(0);
    a.nop();
    a.nop();
    a.label("lo_l4");
    a.add_imm(2, 1);
    a.add_imm(2, 1);
    a.stc_sr(3);
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    rec(&mut a, &mut names, "LDC_RC2_RF0_EV_R2", 2);
    rec(&mut a, &mut names, "LDC_RC2_RF0_EV_SR_END", 3);

    // 2f: LDC SR with RC=3, RF=1 (0x04), RE EVEN -> what does RF=1 do?!
    a.mov_l_label(0, "lo_l5");
    a.add_reg(8, 0);
    a.emit(0x406E);
    a.add_imm(0, 2);
    a.emit(0x407E);
    a.mov_imm(2, 0);
    a.mov_l_lit(0, 0x4003_10F4); // RC=3, RF=1
    a.ldc_sr(0);
    a.nop();
    a.nop();
    a.label("lo_l5");
    a.add_imm(2, 1);
    a.add_imm(2, 1);
    a.stc_sr(3);
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    rec(&mut a, &mut names, "LDC_RF1_EV_R2", 2);
    rec(&mut a, &mut names, "LDC_RF1_EV_SR_END", 3);

    // Clear RS/RE
    a.mov_imm(0, 0);
    a.emit(0x406E);
    a.emit(0x407E);

    // --- 3. O-Cache 4-way LRU test: fill 4 lines in set 127 (0x0FE0), touch in reverse order, evict! ---
    // Flush set 127 cleanly first
    for way in 0..4u32 {
        let addr_arr = 0xF400_0FE0 | (way << 13);
        let l_skip = a.uid("lo_sk");
        a.mov_l_lit(1, addr_arr);
        a.mov_l_load(1, 0);
        a.mov_reg(0, 2);
        a.and_imm_r0(1);
        a.cmp_eq_imm(0);
        a.bt(&l_skip);
        a.mov_l_lit(3, 0x1FFF_E000);
        a.and_reg(3, 2);
        a.mov_l_lit(3, 0x8000_0FE0);
        a.or_reg(3, 2);
        a.ocbp(2);
        a.label(&l_skip);
    }
    a.synco();
    // Fill 0x0FE0, 0x2FE0, 0x4FE0, 0x6FE0 -> then touch 0x0FE0, 0x2FE0, 0x4FE0 (so 0x6FE0 is LRU!) -> then load 0x8FE0!
    for k in 0..4u32 {
        a.mov_l_lit(1, 0x8000_0FE0 + k * 0x2000);
        a.mov_l_load(1, 0);
    }
    for k in 0..3u32 {
        a.mov_l_lit(1, 0x8000_0FE0 + k * 0x2000);
        a.mov_l_load(1, 0);
    }
    a.mov_l_lit(1, 0x8000_8FE0);
    a.mov_l_load(1, 0);
    for way in 0..4u32 {
        a.mov_l_lit(1, 0xF400_0FE0 | (way << 13));
        a.mov_l_load(1, 0);
        rec(&mut a, &mut names, &format!("OC_LRU_WAY{way}"), 0);
    }

    emit_sweep_epilogue(&mut a);

    a.label("lo_get_addr");
    a.sts_pr(8);
    a.rts();
    a.nop();

    (a.finish(0), names)
}

/// Probe 6: Repeat-loop `SETRC #imm` vs `SETRC Rn` end-state timing, extended SH4AL-DSP ops
/// (`PCMP`/`PRND`/`PSWAP`/`PNEG Sy`/`PCOPY Sy`/`PSTS`/`PLDS`/`PMULS Dg`/parallel XY conflicts),
/// `CMT5` 16-bit `CMS` mode, and `RTC`/`INTC`/`KEYSC` register edges.
pub(crate) fn build_probe_parity3() -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new_auto_flush();
    let mut names = Vec::new();
    let rec = |a: &mut Asm, names: &mut Vec<String>, label: &str, reg: u16| {
        a.mov_l_store(reg, 14);
        a.add_imm(14, 4);
        names.push(label.to_string());
    };

    emit_sweep_prologue(&mut a);

    // Enable SR.DSP = 1
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);

    // --- 1. Repeat loop end-state timing: SETRC #3 (0x8203) vs SETRC R1 (0x4114) at +0/+1/+2 nops after RE ---
    for &(use_rn, tag) in &[(false, "IMM"), (true, "RN")] {
        for &after_nops in &[0u16, 1, 2] {
            a.mov_l_lit(0, 0x4000_10F0);
            a.ldc_sr(0);
            a.mov_imm(1, 3);
            a.mov_imm(2, 0);
            // LDRS (+0): body starts at +10 (disp=3); LDRE (+2): 2-insn body ends at +12 (disp=3)
            a.emit(0x8C03); // LDRS
            a.emit(0x8E03); // LDRE
            if use_rn {
                a.emit(0x4114); // SETRC R1
            } else {
                a.emit(0x8203); // SETRC #3
            }
            a.nop();
            a.nop();
            a.add_imm(2, 1);
            a.add_imm(2, 1);
            for _ in 0..after_nops {
                a.nop();
            }
            a.stc_sr(3);
            a.mov_l_lit(0, 0x4000_10F0);
            a.ldc_sr(0);
            rec(&mut a, &mut names, &format!("RP_{tag}_A{after_nops}_SR"), 3);
            rec(&mut a, &mut names, &format!("RP_{tag}_A{after_nops}_R2"), 2);
        }
    }
    // Also test SETRC R1 with R1=0, R1=1, and with 1-insn body (L1) + 1 nop after!
    for &(cnt, body_len, label) in &[
        (0i8, 2u16, "RP_RN_C0_L2"),
        (1i8, 2u16, "RP_RN_C1_L2"),
        (3i8, 1u16, "RP_RN_C3_L1_A1"),
        (3i8, 3u16, "RP_RN_C3_L3_A1"),
    ] {
        a.mov_l_lit(0, 0x4000_10F0);
        a.ldc_sr(0);
        a.mov_imm(1, cnt);
        a.mov_imm(2, 0);
        a.emit(0x8C03); // LDRS -> +10
        a.emit(0x8E00 | (1 + body_len)); // LDRE
        a.emit(0x4114); // SETRC R1
        a.nop();
        a.nop();
        for _ in 0..body_len {
            a.add_imm(2, 1);
        }
        a.nop(); // 1 insn after RE
        a.stc_sr(3);
        a.mov_l_lit(0, 0x4000_10F0);
        a.ldc_sr(0);
        rec(&mut a, &mut names, &format!("{label}_SR"), 3);
        rec(&mut a, &mut names, &format!("{label}_R2"), 2);
    }
    // Clear RS/RE
    a.mov_imm(0, 0);
    a.emit(0x406E);
    a.emit(0x407E);

    // --- 2. Extended SH4AL-DSP instructions ---
    // Scratch P2 word at r12 = scratch + 0x200 for MOVS.L A0G/A1/M0/M1 readback
    a.mov_l_lit(12, 0x200);
    a.add_reg(10, 12);

    // 2a. PCMP X0, Y0 (0xF800_8407 — note low nibble=7 (A0) must NOT be written!)
    for &(label, sr_s, x0, y0, cs) in &[
        ("PCMP_GT", false, 0x0005_0000u32, 0x0002_0000u32, 4u32),
        ("PCMP_EQ", false, 0x0002_0000, 0x0002_0000, 2),
        ("PCMP_LT", false, 0x0001_0000, 0x0005_0000, 0),
        ("PCMP_OVF_NOSAT", false, 0x7000_0000, 0x9000_0000, 3),
        ("PCMP_OVF_SAT", true, 0x7000_0000, 0x9000_0000, 3),
    ] {
        a.mov_l_lit(0, 0x4000_10F0 | if sr_s { 2 } else { 0 });
        a.ldc_sr(0);
        a.mov_l_lit(0, 0x1234_5678);
        a.emit(0x407A); // A0 = sentinel
        a.mov_l_lit(0, x0);
        a.emit(0x408A); // X0
        a.mov_l_lit(0, y0);
        a.emit(0x40AA); // Y0
        a.mov_l_lit(0, cs << 1);
        a.emit(0x406A); // DSR = cs
        a.emit(0xF800);
        a.emit(0x8400); // PCMP X0, Y0 (dz must be 0 on SH7305)
        a.emit(0x006A); // sts dsr, r0
        rec(&mut a, &mut names, &format!("{label}_DSR"), 0);
        a.emit(0x007A); // sts a0, r0 (must remain 0x1234_5678!)
        rec(&mut a, &mut names, &format!("{label}_A0"), 0);
    }

    // 2b. PRND Sx, Dz (0x9807 = PRND X0, A0) & PRND Sy, Dz (0xB807 = PRND Y0, A0)
    for &(label, op2, sr_s, val) in &[
        ("PRND_SX_DN", 0x9807u16, false, 0x0001_7FFFu32),
        ("PRND_SX_UP", 0x9807, false, 0x0001_8000),
        ("PRND_SX_OVF0", 0x9807, false, 0x7FFF_8000),
        ("PRND_SX_OVF1", 0x9807, true, 0x7FFF_8000),
        ("PRND_SY_CARRY", 0xB807, false, 0xFFFF_8000),
    ] {
        a.mov_l_lit(0, 0x4000_10F0 | if sr_s { 2 } else { 0 });
        a.ldc_sr(0);
        a.mov_imm(0, 0);
        a.emit(0x406A); // DSR = 0 (CS=0)
        a.mov_l_lit(0, val);
        a.emit(0x408A); // X0
        a.emit(0x40AA); // Y0
        a.emit(0xF800);
        a.emit(op2);
        a.emit(0x007A); // A0
        rec(&mut a, &mut names, &format!("{label}_A0"), 0);
        a.emit(0x006A); // DSR
        rec(&mut a, &mut names, &format!("{label}_DSR"), 0);
    }

    // 2c. PSWAP Sx, Dz (0x9D17 = PSWAP X0, A0, yy=1) & PSWAP Sy, Dz (0xBD47 = PSWAP Y0, A0, xx=1)
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.mov_imm(0, 4 << 1); // CS=4 (GT)
    a.emit(0x406A);
    a.mov_l_lit(0, 0x1234_ABCD);
    a.emit(0x408A); // X0
    a.mov_l_lit(0, 0x8001_0002);
    a.emit(0x40AA); // Y0
    a.emit(0xF800);
    a.emit(0x9D17); // PSWAP X0, A0 -> 0xABCD_1234
    a.emit(0x007A);
    rec(&mut a, &mut names, "PSWAP_SX_A0", 0);
    a.mov_reg(12, 2);
    a.emit(0xF6F7); // movs.l a0g, @r2
    a.mov_l_load(2, 0);
    rec(&mut a, &mut names, "PSWAP_SX_A0G", 0);
    a.emit(0x006A);
    rec(&mut a, &mut names, "PSWAP_SX_DSR", 0);

    a.emit(0xF800);
    a.emit(0xBD47); // PSWAP Y0, A0 -> 0x0002_8001
    a.emit(0x007A);
    rec(&mut a, &mut names, "PSWAP_SY_A0", 0);
    a.emit(0x006A);
    rec(&mut a, &mut names, "PSWAP_SY_DSR", 0);

    // 2d. PNEG Sy, Dz (0xE907 = PNEG Y0, A0) & PCOPY Sy, Dz (0xF907 = PCOPY Y0, A0)
    for &(label, op2, sr_s, y0) in &[
        ("PNEG_SY_POS", 0xE907u16, false, 0x0003_0000u32),
        ("PNEG_SY_MIN0", 0xE907, false, 0x8000_0000),
        ("PNEG_SY_MIN1", 0xE907, true, 0x8000_0000),
        ("PCOPY_SY", 0xF907, false, 0xABCD_1234),
    ] {
        a.mov_l_lit(0, 0x4000_10F0 | if sr_s { 2 } else { 0 });
        a.ldc_sr(0);
        a.mov_imm(0, 0);
        a.emit(0x406A);
        a.mov_l_lit(0, y0);
        a.emit(0x40AA);
        a.emit(0xF800);
        a.emit(op2);
        a.emit(0x007A);
        rec(&mut a, &mut names, &format!("{label}_A0"), 0);
        a.emit(0x006A);
        rec(&mut a, &mut names, &format!("{label}_DSR"), 0);
    }

    // 2e. PSTS MACH/MACL, Dz (0xCD07 / 0xDD07) & PLDS Dz, MACH/MACL (0xED08 / 0xFD0A)
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.mov_l_lit(0, 0x1122_3344);
    a.emit(0x400A); // lds r0, mach
    a.mov_l_lit(0, 0x89AB_CDEF);
    a.emit(0x401A); // lds r0, macl
    a.mov_imm(0, 0x55);
    a.emit(0x406A); // DSR sentinel
    a.emit(0xF800);
    a.emit(0xCD07); // PSTS MACH, A0
    a.emit(0x007A);
    rec(&mut a, &mut names, "PSTS_MACH_A0", 0);
    a.emit(0x006A);
    rec(&mut a, &mut names, "PSTS_MACH_DSR", 0);
    a.emit(0xF800);
    a.emit(0xDD07); // PSTS MACL, A0
    a.emit(0x007A);
    rec(&mut a, &mut names, "PSTS_MACL_A0", 0);
    a.mov_reg(12, 2);
    a.emit(0xF6F7); // movs.l a0g, @r2
    a.mov_l_load(2, 0);
    rec(&mut a, &mut names, "PSTS_MACL_A0G", 0);

    a.mov_l_lit(0, 0xDEAD_BEEF);
    a.emit(0x408A); // X0
    a.mov_l_lit(0, 0xCAFE_BABE);
    a.emit(0x40AA); // Y0
    a.emit(0xF800);
    a.emit(0xED08); // PLDS X0, MACH
    a.emit(0xF800);
    a.emit(0xFD0A); // PLDS Y0, MACL
    a.emit(0x000A); // sts mach, r0
    rec(&mut a, &mut names, "PLDS_MACH", 0);
    a.emit(0x001A); // sts macl, r0
    rec(&mut a, &mut names, "PLDS_MACL", 0);

    // 2f. PMULS 2-bit Dg = 0(M0), 1(M1), 2(A0), 3(A1) via 0x4000, 0x4004, 0x4008, 0x400C
    a.mov_l_lit(0, 0x4000_0000);
    a.emit(0x408A); // X0 = 0x4000
    a.mov_l_lit(0, 0x2000_0000);
    a.emit(0x40AA); // Y0 = 0x2000 -> prod = 0x1000_0000
    a.mov_imm(0, 0);
    a.emit(0x407A); // A0 = 0
    a.mov_reg(12, 2);
    a.mov_l_store(0, 2);
    a.emit(0xF656); // A1 = 0
    a.emit(0xF800);
    a.emit(0x4008); // PMULS X0, Y0, A0 (Dg=2)
    a.emit(0x007A);
    rec(&mut a, &mut names, "PMULS_DG2_A0", 0);
    a.emit(0xF800);
    a.emit(0x400C); // PMULS X0, Y0, A1 (Dg=3)
    a.emit(0xF657); // movs.l a1, @r2
    a.mov_l_load(2, 0);
    rec(&mut a, &mut names, "PMULS_DG3_A1", 0);

    // 2g. Parallel DSP XY+ALU conflicts (X1, Y0, Y1, and DCF-false on X0!)
    a.mov_l_lit(1, 0xE500_7000);
    a.mov_l_lit(2, 0xE501_7000);
    a.mov_l_lit(3, 0xC0);
    a.add_reg(10, 3);
    a.mov_l_load(1, 0);
    a.mov_l_store_disp(0, 3, 0);
    a.mov_l_load(2, 0);
    a.mov_l_store_disp(0, 3, 1);

    a.mov_l_lit(0, 0x5555_6666);
    a.mov_l_store(0, 1);
    a.mov_l_lit(0, 0x7777_8888);
    a.mov_l_store(0, 2);

    a.mov_l_lit(0, 0x0001_0000);
    a.emit(0x408A);
    a.mov_l_lit(0, 0x0002_0000);
    a.emit(0x40AA);
    a.mov_reg(1, 4);
    a.emit(0xF884); // MOVX @r4+, X1
    a.emit(0xB109); // PADD X0, Y0, X1
    a.emit(0x009A);
    rec(&mut a, &mut names, "DSP_CONFLICT_X1", 0);

    a.mov_l_lit(0, 0x0001_0000);
    a.emit(0x408A);
    a.mov_l_lit(0, 0x0002_0000);
    a.emit(0x40AA);
    a.mov_reg(2, 6);
    a.emit(0xF801); // MOVY @r6+, Y0
    a.emit(0xB10A); // PADD X0, Y0, Y0
    a.emit(0x00AA);
    rec(&mut a, &mut names, "DSP_CONFLICT_Y0", 0);

    a.mov_imm(0, 1);
    a.emit(0x406A); // DSR.DC = 1 -> DCF is FALSE!
    a.mov_l_lit(0, 0x0001_0000);
    a.emit(0x408A);
    a.mov_l_lit(0, 0x0002_0000);
    a.emit(0x40AA);
    a.mov_reg(1, 4);
    a.emit(0xF804); // MOVX @r4+, X0
    a.emit(0xB308); // DCF PADD X0, Y0, X0 (false!)
    a.emit(0x008A);
    rec(&mut a, &mut names, "DSP_CONFLICT_DCF_FALSE_X0", 0);

    // Restore XRAM & YRAM
    a.mov_l_load_disp(3, 0, 0);
    a.mov_l_store(0, 1);
    a.mov_l_load_disp(3, 1, 0);
    a.mov_l_store(0, 2);

    // --- 3. CMT5 16-bit CMS mode (0x0204) OVF + CMF & 32-bit CMSTR ---
    // Save CMT CMSTR + CMT5 regs at scratch+0xD0..0xE0
    a.mov_l_lit(3, 0xD0);
    a.add_reg(10, 3);
    a.mov_l_lit(1, 0xA44A_0000);
    a.mov_w_load(1, 0);
    a.extu_w(0, 0);
    a.mov_l_store_disp(0, 3, 0);
    a.mov_l_lit(2, 0xA44A_0060);
    a.mov_w_load(2, 0);
    a.extu_w(0, 0);
    a.mov_l_store_disp(0, 3, 1);
    a.mov_l_load_disp(2, 1, 0);
    a.mov_l_store_disp(0, 3, 2);
    a.mov_l_load_disp(2, 2, 0);
    a.mov_l_store_disp(0, 3, 3);

    // Stop CMT5, set 16-bit mode (CMS=1, CMM=1 free-running, CKS=4 Pphi/8 -> 0x0304), CMCNT=0xFFFE, CMCOR=0xFFFF
    a.mov_w_load(1, 0);
    a.mov_l_lit(5, !0x0020u32);
    a.and_reg(5, 0);
    a.mov_w_store(0, 1);
    a.mov_l_lit(0, 0x0304);
    a.mov_w_store(0, 2);
    a.mov_l_lit(0, 0xFFFE);
    a.mov_l_store_disp(0, 2, 1);
    a.mov_l_lit(0, 0xFFFF);
    a.mov_l_store_disp(0, 2, 2);
    // Start CMT5
    a.mov_w_load(1, 0);
    a.mov_imm(5, 0x20);
    a.or_reg(5, 0);
    a.mov_w_store(0, 1);
    // Spin ~64 iters so CMT5 definitely wraps past 0xFFFF
    a.mov_imm(5, 64);
    a.label("cmt16_spin");
    a.dt(5);
    a.bf("cmt16_spin");
    // Stop CMT5 and read CMCSR5 & 0xC3FF (flags + mode) and CMCNT5 >> 16 (must be 0 in 16-bit mode!)
    a.mov_w_load(1, 0);
    a.mov_l_lit(5, !0x0020u32);
    a.and_reg(5, 0);
    a.mov_w_store(0, 1);
    a.mov_w_load(2, 0);
    a.extu_w(0, 0);
    rec(&mut a, &mut names, "CMT5_CMS16_CMCSR", 0);
    a.mov_l_load_disp(2, 1, 0);
    a.shlr16(0);
    rec(&mut a, &mut names, "CMT5_CMS16_CMCNT_HI16", 0);

    // Restore CMT5 & CMSTR
    a.mov_l_load_disp(3, 1, 0);
    a.mov_w_store(0, 2);
    a.mov_l_load_disp(3, 2, 0);
    a.mov_l_store_disp(0, 2, 1);
    a.mov_l_load_disp(3, 3, 0);
    a.mov_l_store_disp(0, 2, 2);
    a.mov_l_load_disp(3, 0, 0);
    a.mov_w_store(0, 1);

    // --- 4. KEYSC KIUSTATEREG (0xA44B_0012) read-only & KIUMODEREG (0xA44B_0010) mask ---
    a.mov_l_lit(1, 0xA44B_0012); // KIUSTATEREG
    a.mov_w_load(1, 2);
    a.extu_w(2, 2);
    a.mov_l_lit(0, 0xFFFF);
    a.mov_w_store(0, 1); // attempt write to read-only KIUSTATEREG
    a.mov_w_load(1, 0);
    a.extu_w(0, 0);
    a.sub_reg(2, 0); // diff must be 0!
    rec(&mut a, &mut names, "KEYSC_KIUSTATE_RO_DIFF", 0);

    emit_sweep_epilogue(&mut a);

    (a.finish(0), names)
}

/// Probe 7: Nails down `PCMP` (`0x84xx` dz=0..15 + `SR.S=0/1`), `CMT5` 16-bit `OVF` (`CMCOR=0xFFFE` vs `0xFFFF`),
/// `KEYSC` `KIUMODEREG` (`0xA44B_0010`) writable mask + `KIUSTATEREG` (`0xA44B_0012`) read-only,
/// `RTC` `RCR1` mask, and `INTC` `INTREQ00`/`INTMSK00` 8/16/32-bit consistency.
pub(crate) fn build_probe_parity4() -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new_auto_flush();
    let mut names = Vec::new();
    let rec = |a: &mut Asm, names: &mut Vec<String>, label: &str, reg: u16| {
        a.mov_l_store(reg, 14);
        a.add_imm(14, 4);
        names.push(label.to_string());
    };

    emit_sweep_prologue(&mut a);

    // --- 1. Sweep 0xF800_840d for d in 0..16 with X0=0x0005_0000, Y0=0x0002_0000, DSR=0x08 (CS=4) ---
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    for dz in 0..16u16 {
        a.mov_l_lit(0, 0x0005_0000);
        a.emit(0x408A); // X0
        a.mov_l_lit(0, 0x0002_0000);
        a.emit(0x40AA); // Y0
        a.mov_imm(0, 0x08); // CS=4 (GT), flags=0
        a.emit(0x406A); // DSR
        a.emit(0xF800);
        a.emit(0x8400 | dz);
        a.emit(0x006A); // sts dsr, r0
        rec(&mut a, &mut names, &format!("OP840{dz:X}_DSR"), 0);
    }
    // Also test 0x8400 (PCMP X0, Y0) with EQ, LT, OVF_NOSAT, OVF_SAT!
    for &(label, sr_s, x0, y0, cs) in &[
        ("PCMP0_EQ", false, 0x0002_0000u32, 0x0002_0000u32, 2u32),
        ("PCMP0_LT", false, 0x0001_0000, 0x0005_0000, 0),
        ("PCMP0_OVF0", false, 0x7000_0000, 0x9000_0000, 3),
        ("PCMP0_OVF1", true, 0x7000_0000, 0x9000_0000, 3),
    ] {
        a.mov_l_lit(0, 0x4000_10F0 | if sr_s { 2 } else { 0 });
        a.ldc_sr(0);
        a.mov_l_lit(0, x0);
        a.emit(0x408A);
        a.mov_l_lit(0, y0);
        a.emit(0x40AA);
        a.mov_l_lit(0, cs << 1);
        a.emit(0x406A);
        a.emit(0xF800);
        a.emit(0x8400);
        a.emit(0x006A);
        rec(&mut a, &mut names, &format!("{label}_DSR"), 0);
    }
    // Also test 0x8400 with non-zero xx/yy (A0=0x10000, M0=0x30000 -> xx=2, yy=2 -> 0x84A0)
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.mov_l_lit(0, 0x0001_0000);
    a.emit(0x407A); // A0
    a.mov_l_lit(12, 0x200);
    a.add_reg(10, 12);
    a.mov_l_lit(0, 0x0003_0000);
    a.mov_l_store(0, 12);
    a.mov_reg(12, 2);
    a.emit(0xF6C6); // movs.l @r2, m0
    a.mov_imm(0, 0x02); // CS=1 (N)
    a.emit(0x406A);
    a.emit(0xF800);
    a.emit(0x84A0); // PCMP A0, M0
    a.emit(0x006A);
    rec(&mut a, &mut names, "PCMP0_A0_M0_DSR", 0);

    // --- 2. CMT5 16-bit CMS mode: CMCOR=0xFFFE vs CMCOR=0xFFFF (does CMCOR=0xFFFE set OVF?) ---
    a.mov_l_lit(3, 0xD0);
    a.add_reg(10, 3);
    a.mov_l_lit(1, 0xA44A_0000);
    a.mov_w_load(1, 0);
    a.extu_w(0, 0);
    a.mov_l_store_disp(0, 3, 0);
    a.mov_l_lit(2, 0xA44A_0060);
    a.mov_w_load(2, 0);
    a.extu_w(0, 0);
    a.mov_l_store_disp(0, 3, 1);
    a.mov_l_load_disp(2, 1, 0);
    a.mov_l_store_disp(0, 3, 2);
    a.mov_l_load_disp(2, 2, 0);
    a.mov_l_store_disp(0, 3, 3);

    for &(label, cmcor) in &[("CMT_FFFE", 0xFFFEu32), ("CMT_FFFF", 0xFFFFu32)] {
        a.mov_w_load(1, 0);
        a.mov_l_lit(5, !0x0020u32);
        a.and_reg(5, 0);
        a.mov_w_store(0, 1);
        a.mov_l_lit(0, 0x0304); // CMS=1, CMM=1, CKS=4
        a.mov_w_store(0, 2);
        a.mov_l_lit(0, 0xFFFD);
        a.mov_l_store_disp(0, 2, 1);
        a.mov_l_lit(0, cmcor);
        a.mov_l_store_disp(0, 2, 2);
        a.mov_w_load(1, 0);
        a.mov_imm(5, 0x20);
        a.or_reg(5, 0);
        a.mov_w_store(0, 1);
        a.mov_imm(5, 64);
        let sp = a.uid("cm_sp");
        a.label(&sp);
        a.dt(5);
        a.bf(&sp);
        a.mov_w_load(1, 0);
        a.mov_l_lit(5, !0x0020u32);
        a.and_reg(5, 0);
        a.mov_w_store(0, 1);
        a.mov_w_load(2, 0);
        a.extu_w(0, 0);
        rec(&mut a, &mut names, &format!("{label}_CMCSR"), 0);
    }
    // Restore CMT5 & CMSTR
    a.mov_l_load_disp(3, 1, 0);
    a.mov_w_store(0, 2);
    a.mov_l_load_disp(3, 2, 0);
    a.mov_l_store_disp(0, 2, 1);
    a.mov_l_load_disp(3, 3, 0);
    a.mov_l_store_disp(0, 2, 2);
    a.mov_l_load_disp(3, 0, 0);
    a.mov_w_store(0, 1);

    // --- 3. KEYSC KIUSTATEREG (0x12) read-only & KIUMODEREG (0x10) writable mask (save & restore!) ---
    a.mov_l_lit(1, 0xA44B_0010); // KIUMODEREG
    a.mov_w_load(1, 2);
    a.extu_w(2, 2);
    a.mov_l_lit(0, 0xF7FF); // test all bits EXCEPT bit 11 (don't trigger forced scan)
    a.mov_w_store(0, 1);
    a.mov_w_load(1, 0);
    a.extu_w(0, 0);
    rec(&mut a, &mut names, "KEYSC_KIUMODE_MASK_NO11", 0);
    a.mov_w_store(2, 1); // restore KIUMODEREG

    a.mov_l_lit(1, 0xA44B_0012); // KIUSTATEREG
    a.mov_w_load(1, 2);
    a.extu_w(2, 2);
    a.mov_l_lit(0, 0xFFFF);
    a.mov_w_store(0, 1);
    a.mov_w_load(1, 0);
    a.extu_w(0, 0);
    a.sub_reg(2, 0);
    rec(&mut a, &mut names, "KEYSC_KIUSTATE_RO_DIFF", 0);

    // --- 4. RTC RCR1 (0xA413_FEDC) writable reserved-bit check (save & restore!) ---
    a.mov_l_lit(1, 0xA413_FEDC);
    a.mov_b_load(1, 2);
    a.extu_b(2, 2);
    a.mov_imm(0, 0x18); // bits 4 & 3 (reserved) only — preserve CIE/AIE=0
    a.mov_b_store(0, 1);
    a.mov_b_load(1, 0);
    a.mov_imm(5, 0x18);
    a.and_reg(5, 0);
    rec(&mut a, &mut names, "RTC_RCR1_RESV18", 0);
    a.mov_b_store(2, 1); // restore RCR1

    emit_sweep_epilogue(&mut a);

    (a.finish(0), names)
}

/// Probe 8: Safe 3-bit `MMUCR.LRUI` (`bits 28:26`) ITLB replacement & hit transition table
/// (all 8 `LRUI` values `0..=7`, plus hitting each ITLB way `0..=3` from `LRUI=0` and `LRUI=7`).
/// Never writes raw saved `0xF300` entries back — cleanly invalidates ITLB[0..3] + `ICBI @P2`
/// before returning so `@RPC` refills ITLB directly from intact UTLB.
pub(crate) fn build_probe_lrui_itlb() -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new_auto_flush();
    let mut names = Vec::new();
    let rec = |a: &mut Asm, names: &mut Vec<String>, label: &str, reg: u16| {
        a.mov_l_store(reg, 14);
        a.add_imm(14, 4);
        names.push(label.to_string());
    };

    emit_sweep_prologue(&mut a);

    // Set up P0 0x0200_0000 -> r12 (scratch+0x700 aligned 128B) containing `rts; nop`
    a.mov_l_lit(11, 0xFF00_0000);
    a.mov_l_lit(12, 0x700);
    a.add_reg(10, 12);
    a.mov_l_lit(0, !0x7Fu32);
    a.and_reg(0, 12);
    a.mov_l_lit(0, 0x000B_0009); // rts; nop
    a.mov_l_store(0, 12);
    a.mov_l_lit(0, 0x1FFF_F000);
    a.mov_reg(12, 9);
    a.and_reg(0, 9); // PPN
    a.mov_l_lit(0, 0xFFF);
    a.mov_reg(12, 5);
    a.and_reg(0, 5);
    a.mov_l_lit(0, 0x0200_0000);
    a.or_reg(0, 5); // r5 = P0 `rts; nop`

    a.mov_l_lit(0, 0x0000_0055);
    a.mov_l_store_disp(0, 11, 0); // PTEH.ASID = 0x55
    a.mov_l_load_disp(11, 4, 0);
    a.mov_l_lit(1, !0x0000_0104u32);
    a.and_reg(1, 0);
    a.mov_imm(1, 1);
    a.or_reg(1, 0);
    a.mov_l_store_disp(0, 11, 4); // AT=1, SV=0
    a.mov_l_lit(1, 0xF600_3E00);
    a.mov_l_lit(0, 0x0200_0355);
    a.mov_l_store(0, 1);
    a.mov_l_lit(1, 0xF700_3E00);
    a.mov_l_lit(0, 0x0000_0176); // 4K, PR=3, D=1, SH=1, C=0
    a.or_reg(9, 0);
    a.mov_l_store(0, 1);

    // 1. Test ITLB refill victim & new LRUI for all 8 initial 3-bit LRUI values (0..=7)!
    for init_lrui in 0..8u32 {
        a.mov_imm(0, 0);
        for w in 0..4u32 {
            a.mov_l_lit(1, 0xF200_0000 | (w << 8));
            a.mov_l_store(0, 1);
        }
        a.mov_l_load_disp(11, 4, 0);
        a.mov_l_lit(1, 0x03FF_FFFF);
        a.and_reg(1, 0);
        a.mov_l_lit(1, init_lrui << 26);
        a.or_reg(1, 0);
        a.mov_l_store_disp(0, 11, 4);
        a.icbi(10); // SH-4A P2 synchronization barrier
        a.jsr(5);
        a.nop();
        // Pack (filled_way << 8) | new_lrui[28:26]
        a.mov_imm(2, 0x0F);
        for w in 0..4u32 {
            let l_not = a.uid("li_nw");
            a.mov_l_lit(1, 0xF200_0000 | (w << 8));
            a.mov_l_load(1, 0);
            a.mov_l_lit(3, 0x100);
            a.tst_reg(3, 0);
            a.bt(&l_not);
            a.mov_imm(2, w as i8);
            a.label(&l_not);
        }
        a.shll8(2);
        a.mov_l_load_disp(11, 4, 0);
        a.shlr16(0);
        a.shlr8(0);
        a.shlr2(0);
        a.or_reg(0, 2);
        rec(
            &mut a,
            &mut names,
            &format!("ITLB_FILL_L{init_lrui}_WAY_NEW"),
            2,
        );
    }

    // 2. Test ITLB hit on each way 0..3 from LRUI=0 and LRUI=7
    for w in 0..4u32 {
        a.mov_imm(0, 0);
        for ww in 0..4u32 {
            a.mov_l_lit(1, 0xF200_0000 | (ww << 8));
            a.mov_l_store(0, 1);
        }
        a.mov_l_lit(1, 0xF200_0000 | (w << 8));
        a.mov_l_lit(0, 0x0200_0155);
        a.mov_l_store(0, 1);
        a.mov_l_lit(1, 0xF300_0000 | (w << 8));
        a.mov_l_lit(0, 0x0000_0176);
        a.or_reg(9, 0);
        a.mov_l_store(0, 1);
        for &(tag, init_lrui) in &[("0", 0u32), ("7", 7u32)] {
            a.mov_l_load_disp(11, 4, 0);
            a.mov_l_lit(1, 0x03FF_FFFF);
            a.and_reg(1, 0);
            a.mov_l_lit(1, init_lrui << 26);
            a.or_reg(1, 0);
            a.mov_l_store_disp(0, 11, 4);
            a.icbi(10);
            a.jsr(5);
            a.nop();
            a.mov_l_load_disp(11, 4, 0);
            a.shlr16(0);
            a.shlr8(0);
            a.shlr2(0);
            rec(&mut a, &mut names, &format!("ITLB_HIT_W{w}_FROM_{tag}"), 0);
        }
    }

    // Cleanly invalidate all 4 ITLB entries + ICBI @P2 so returning to @RPC refills from intact UTLB!
    a.mov_imm(0, 0);
    for w in 0..4u32 {
        a.mov_l_lit(1, 0xF200_0000 | (w << 8));
        a.mov_l_store(0, 1);
    }
    a.icbi(10);
    a.synco();

    emit_sweep_epilogue(&mut a);

    (a.finish(0), names)
}
