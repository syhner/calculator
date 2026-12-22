//! Probe v1 sections (1..5): register snapshot, CPU edge cases, BCD, LCD VRAM, wait-state benchmarks.

use crate::asm::Asm;

use super::{OFF_SCRATCH, REG_SNAPSHOT, RegWidth, emit_record};

pub(super) fn emit_sections(a: &mut Asm, names: &mut Vec<String>) {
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
        emit_record(a, names, name, 0);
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
        emit_record(a, names, label, 1);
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
        emit_record(a, names, label, 1);
    }

    // ADDV / SUBV / ADDC / SUBC / NEGC (result + T bit)
    // ADDV: 0x7FFF_FFFF + 1 -> 0x8000_0000, T=1
    a.mov_l_lit(1, 0x7FFF_FFFF);
    a.mov_imm(2, 1);
    a.addv(2, 1);
    a.movt(3);
    emit_record(a, names, "CPU_ADDV_OVF_RES", 1);
    emit_record(a, names, "CPU_ADDV_OVF_T", 3);

    // SUBV: 0x8000_0000 - 1 -> 0x7FFF_FFFF, T=1
    a.mov_l_lit(1, 0x8000_0000);
    a.mov_imm(2, 1);
    a.subv(2, 1);
    a.movt(3);
    emit_record(a, names, "CPU_SUBV_OVF_RES", 1);
    emit_record(a, names, "CPU_SUBV_OVF_T", 3);

    // ADDC: 0xFFFF_FFFF + 0 + T(1) -> 0, T=1
    a.sett();
    a.mov_imm(1, -1);
    a.mov_imm(2, 0);
    a.addc(2, 1);
    a.movt(3);
    emit_record(a, names, "CPU_ADDC_CARRY_RES", 1);
    emit_record(a, names, "CPU_ADDC_CARRY_T", 3);

    // SUBC: 0 - 0 - T(1) -> 0xFFFF_FFFF, T=1
    a.sett();
    a.mov_imm(1, 0);
    a.mov_imm(2, 0);
    a.subc(2, 1);
    a.movt(3);
    emit_record(a, names, "CPU_SUBC_BORROW_RES", 1);
    emit_record(a, names, "CPU_SUBC_BORROW_T", 3);

    // NEGC(0, T=0) -> 0, T=0; NEGC(0, T=1) -> 0xFFFF_FFFF, T=1
    a.clrt();
    a.mov_imm(2, 0);
    a.negc(2, 1);
    a.movt(3);
    emit_record(a, names, "CPU_NEGC_0_T0_RES", 1);
    emit_record(a, names, "CPU_NEGC_0_T0_T", 3);
    a.sett();
    a.mov_imm(2, 0);
    a.negc(2, 1);
    a.movt(3);
    emit_record(a, names, "CPU_NEGC_0_T1_RES", 1);
    emit_record(a, names, "CPU_NEGC_0_T1_T", 3);

    // CMP/STR & XTRCT
    a.mov_l_lit(1, 0x1234_5678);
    a.mov_l_lit(2, 0x9934_AABB);
    a.cmp_str(2, 1);
    a.movt(3);
    emit_record(a, names, "CPU_CMPSTR_HIT", 3);
    a.mov_l_lit(2, 0x1122_3344);
    a.cmp_str(2, 1);
    a.movt(3);
    emit_record(a, names, "CPU_CMPSTR_MISS", 3);
    a.mov_l_lit(1, 0xAABB_CCDD);
    a.mov_l_lit(2, 0x1122_3344);
    a.xtrct(2, 1);
    emit_record(a, names, "CPU_XTRCT", 1);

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
    emit_record(a, names, "CPU_DIV1_QUOT", 1);
    emit_record(a, names, "CPU_DIV1_RAW_REM", 2);
    emit_record(a, names, "CPU_DIV1_T", 5);

    // DIV0S + single DIV1 step: (-100, 7)
    a.mov_l_lit(1, (-100i32) as u32);
    a.mov_imm(2, 7);
    a.div0s(2, 1);
    a.div1(2, 1);
    a.stc_sr(3);
    a.mov_l_lit(4, 0x0000_0303);
    a.and_reg(4, 3);
    emit_record(a, names, "CPU_DIV0S_DIV1_RN", 1);
    emit_record(a, names, "CPU_DIV0S_DIV1_MQST", 3);

    // DMULS.L / DMULU.L
    a.mov_l_lit(1, (-100_000i32) as u32);
    a.mov_l_lit(2, 100_000);
    a.dmuls_l(2, 1);
    a.sts_mach(3);
    a.sts_macl(4);
    emit_record(a, names, "CPU_DMULS_MACH", 3);
    emit_record(a, names, "CPU_DMULS_MACL", 4);

    a.mov_imm(1, -1);
    a.mov_imm(2, -1);
    a.dmulu_l(2, 1);
    a.sts_mach(3);
    a.sts_macl(4);
    emit_record(a, names, "CPU_DMULU_MACH", 3);
    emit_record(a, names, "CPU_DMULU_MACL", 4);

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
    emit_record(a, names, "CPU_MACW_SATP_MACH", 3);
    emit_record(a, names, "CPU_MACW_SATP_MACL", 4);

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
    emit_record(a, names, "CPU_MACW_SATN_MACH", 3);
    emit_record(a, names, "CPU_MACW_SATN_MACL", 4);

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
    emit_record(a, names, "CPU_MACL_SATP_MACH", 3);
    emit_record(a, names, "CPU_MACL_SATP_MACL", 4);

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
    emit_record(a, names, "CPU_MOVUA_OFF1", 0);
    a.add_imm(1, 2); // now +3
    a.movua_l_inc(1);
    emit_record(a, names, "CPU_MOVUA_OFF3", 0);
    a.sub_reg(5, 1); // delta should be 7
    emit_record(a, names, "CPU_MOVUA_INC_DELTA", 1);

    // MOVLI.L / MOVCO.L
    a.mov_l_lit(0, 0xDEAD_BEEF);
    a.mov_l_store(0, 5);
    a.movli_l(5);
    emit_record(a, names, "CPU_MOVLI_VAL", 0);
    a.mov_l_lit(0, 0xCAFE_BABE);
    a.movco_l(5);
    a.movt(3);
    a.mov_l_load(5, 4);
    emit_record(a, names, "CPU_MOVCO_OK_T", 3);
    emit_record(a, names, "CPU_MOVCO_OK_MEM", 4);
    // Second MOVCO.L without MOVLI.L should fail (T=0, memory unchanged)
    a.mov_l_lit(0, 0x1234_5678);
    a.movco_l(5);
    a.movt(3);
    a.mov_l_load(5, 4);
    emit_record(a, names, "CPU_MOVCO_FAIL_T", 3);
    emit_record(a, names, "CPU_MOVCO_FAIL_MEM", 4);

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
        emit_record(a, names, label, 1);
        a.mov_w_load(6, 2);
        a.extu_w(2, 2);
        emit_record(a, names, &format!("{label}_FASCR"), 2);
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
        emit_record(a, names, label, 3);
    }

    // ---- Section 5: Real-Silicon Timing / Wait-State Benchmarks (16 R64CNT ticks = 125 ms each) ----
    // Helper macro: wait for R64CNT tick edge, then run 64 inner ops per outer loop until
    // ((R64CNT - start) & 0x7F) >= 16, recording outer iteration count!
    a.mov_l_lit(10, 0xA413_FEC0); // r10 = R64CNT

    // Capture starting R64CNT + check max value seen over 5 benchmarks (625 ms)
    a.mov_b_load(10, 0);
    a.extu_b(0, 0);
    emit_record(a, names, "RTC_R64_START", 0);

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
        a,
        names,
        "BENCH_ALU_64X_125MS",
        &|a| a.mov_imm(2, 0),
        &|a| a.add_imm(2, 1),
    );
    // Bench 2: Cached RAM load (r4 = stack scratchpad in P1/cached RAM)
    emit_bench(
        a,
        names,
        "BENCH_RAM_CACHED_64X_125MS",
        &|a| {
            a.mov_l_lit(4, OFF_SCRATCH);
            a.add_reg(14, 4);
        },
        &|a| a.mov_l_load(4, 2),
    );
    // Bench 3: Uncached P2 RAM load (r4 = (r14 + OFF_SCRATCH) | 0x2000_0000)
    emit_bench(
        a,
        names,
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
        a,
        names,
        "BENCH_FLASH_UNCACHED_64X_125MS",
        &|a| a.mov_l_lit(4, 0xA000_0000),
        &|a| a.mov_l_load(4, 2),
    );
    // Bench 5: P4 XRAM load (r4 = 0xE500_7000, read-only)
    emit_bench(
        a,
        names,
        "BENCH_XRAM_64X_125MS",
        &|a| a.mov_l_lit(4, 0xE500_7000),
        &|a| a.mov_l_load(4, 2),
    );

    // Record end R64CNT (should have advanced by ~80 ticks = ~0x50 mod 128!)
    a.mov_b_load(10, 0);
    a.extu_b(0, 0);
    emit_record(a, names, "RTC_R64_END", 0);
}
