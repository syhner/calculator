//! Live hardware probe suites for MMU/exceptions and silicon MBT edge cases.

use crate::asm::Asm;

/// Probes SH7305 MMU, UTLB/ITLB, exceptions (EXPEVT/TEA/SPC/SSR/TRA/PTEH), user-mode traps,
/// MMUCR.URC/URB/SV, associative 0xF600 writes, and P0 UTLB WT=0 vs WT=1 cache policy.
/// Runs uncached in P2 with a local VBR sub-handler in scratch_buf and restores all state cleanly.
pub(crate) fn build_probe_mmu_exc() -> (Vec<u8>, Vec<String>) {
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
        a.flush_lits();
    }
    a.mov_l_lit(1, 0x400);
    a.add_reg(10, 1);
    for &chunk in h400.as_chunks::<4>().0 {
        let w = u32::from_be_bytes(chunk);
        a.mov_l_lit(0, w);
        a.mov_l_store(0, 1);
        a.add_imm(1, 4);
        a.flush_lits();
    }
    a.mov_l_lit(1, 0x600);
    a.add_reg(10, 1);
    a.mov_l_lit(0, 0x002B_0009); // rte; nop
    a.mov_l_store(0, 1);

    // Install VBR_PROBE
    a.ldc_vbr(10);
    a.flush_lits();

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
        a.flush_lits();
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

/// Targeted probe answering exact SH7305 silicon questions uncovered by stateful MBT:
/// 1. DMAC decrement mode (SM=2/DM=2) across TS=0(1B),1(2B),2(4B),3(16B),4(32B) + DMAOR.AE
/// 2. LDRS/LDRE/SETRC behavior when SR.DSP=0
/// 3. RTE delay-slot SR visibility (RB/BL/MD)
pub(crate) fn build_probe_silicon_mbt() -> (Vec<u8>, Vec<String>) {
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
        a.flush_lits();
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
        a.flush_lits();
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
