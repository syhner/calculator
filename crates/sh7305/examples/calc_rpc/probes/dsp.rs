//! Live hardware probe suites for the SH4AL-DSP extension.

use crate::asm::Asm;

use super::emit_probe_rec;

pub(crate) fn build_probe_dsp_basic() -> (Vec<u8>, Vec<String>) {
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

pub(crate) fn build_probe_dsp_explore() -> (Vec<u8>, Vec<String>) {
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
    a.flush_lits();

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

pub(crate) fn build_probe_dsp_enc() -> (Vec<u8>, Vec<String>) {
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
    a.flush_lits();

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

/// Targeted probe covering every SH4AL-DSP ALU/MAC/shift/MOVX/MOVY/MOD op against real silicon.
pub(crate) fn build_probe_dsp_ops() -> (Vec<u8>, Vec<String>) {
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
        a.flush_lits();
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
pub(crate) fn build_probe_dsp_ops2() -> (Vec<u8>, Vec<String>) {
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
        a.emit(0x400A); // lds r0, mach = 0
        a.emit(0x401A); // lds r0, macl = 0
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
        a.flush_lits();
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
    a.flush_lits();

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
pub(crate) fn build_probe_dsp_dual_mod() -> (Vec<u8>, Vec<String>) {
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
        a.flush_lits();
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
        a.flush_lits();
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
pub(crate) fn build_probe_dsp_regs() -> (Vec<u8>, Vec<String>) {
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
        a.flush_lits();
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
pub(crate) fn build_probe_dsp_dsr() -> (Vec<u8>, Vec<String>) {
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
        a.flush_lits();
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
        a.flush_lits();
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
            a.and_imm_r0(1);
            for _ in 0..bit_i {
                a.shll(0);
            }
            a.or_reg(0, 8);
        }
        emit_rec_r14(&mut a, &mut names, &format!("DSR_CS{cs}_PZN_DC"), 8);
        a.flush_lits();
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
pub(crate) fn build_probe_dsp_edge() -> (Vec<u8>, Vec<String>) {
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
        a.flush_lits();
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
        a.flush_lits();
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
    a.flush_lits();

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
    a.flush_lits();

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
        a.flush_lits();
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
        a.flush_lits();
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
