//! Exhaustive SH7305 ISA decode, delay-slot legality, user-mode privilege, and
//! register/addressing edge-case sweeps (live silicon vs emulator).

use crate::asm::Asm;

/// Builds the tiny P2 exception handler copied to `VBR + 0x100` (vec_tag=1) and
/// `VBR + 0x400` (vec_tag=4).
///
/// Layout at `VBR` (`r10 = scratch_buf | 0x2000_0000`):
/// - `[0x00]`: `RESUME_PC`
/// - `[0x04]`: packed result `(spc_off << 24) | (vec_tag << 16) | (expevt & 0xFFFF)`
/// - `[0x08]`: `CLEAN_SR`
/// - `[0x0C]`: `SLOT_PC` (subtracted from `SPC` to produce `spc_off`)
/// - `[0x10]`: raw `TEA`
/// - `[0x14]`: raw `SSR`
fn build_sweep_exc_handler(vec_tag: i8) -> Vec<u8> {
    let mut h = Asm::new_auto_flush();
    h.stc_vbr(0); // bank1 r0 = VBR
    h.mov_l_lit(1, 0xFF00_0024); // EXPEVT
    h.mov_l_load(1, 2); // r2 = EXPEVT
    h.mov_l_lit(3, 0xFFFF);
    h.and_reg(3, 2);
    h.mov_imm(3, vec_tag);
    h.emit(0x4328); // shll16 r3
    h.or_reg(3, 2);
    // spc_off = (SPC - SLOT_PC) & 0xFF
    h.stc_spc(3);
    h.mov_l_load_disp(0, 3, 4); // r4 = SLOT_PC ([0x0C])
    h.sub_reg(4, 3);
    h.extu_b(3, 3);
    h.emit(0x4328); // shll16 r3
    h.emit(0x4318); // shll8 r3
    h.or_reg(3, 2);
    h.mov_l_store_disp(2, 0, 1); // [0x04] = packed exc word

    h.mov_l_lit(1, 0xFF00_000C); // TEA
    h.mov_l_load(1, 2);
    h.mov_l_store_disp(2, 0, 4); // [0x10] = TEA
    h.stc_ssr(2);
    h.mov_l_store_disp(2, 0, 5); // [0x14] = SSR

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
}

/// Emits prologue that sets up `r14 = P2 out_buf`, `r10 = P2 scratch_buf (VBR)`,
/// saves VBR/SR/GBR/MOD/RS/RE/MMUCR/PTEH/PTEL/UTLB[62], installs VBR handlers at
/// `+0x100`, `+0x400`, `+0x600`, and sets `CLEAN_SR = 0x4000_00F0` at `VBR[0x08]`.
/// Uses `VBR + 0x40..0x80` for saved registers.
pub(super) fn emit_sweep_prologue(a: &mut Asm) {
    let h100 = build_sweep_exc_handler(1);
    let h400 = build_sweep_exc_handler(4);

    a.sts_l_pr_push(15);
    for r in 8..=14 {
        a.mov_l_push(r, 15);
    }

    // r14 = P2 out_buf, r10 = P2 scratch_buf (VBR)
    a.mov_l_lit(0, 0x2000_0000);
    a.mov_reg(4, 14);
    a.or_reg(0, 14);
    a.mov_reg(6, 10);
    a.or_reg(0, 10);

    // Save VBR, SR, GBR first, then temporarily set SR.DSP=1 to save MOD, RS, RE
    // (discovered on live SH7305 silicon: STC MOD/RS/RE traps EXPEVT=0x180 when SR.DSP == 0!).
    a.mov_reg(10, 2);
    a.add_imm(2, 0x40);
    a.stc_vbr(0);
    a.mov_l_store_disp(0, 2, 0); // +0x40 VBR
    a.stc_sr(0);
    a.mov_l_store_disp(0, 2, 1); // +0x44 SR
    a.emit(0x0012); // stc gbr, r0
    a.mov_l_store_disp(0, 2, 2); // +0x48 GBR
    a.mov_l_lit(0, 0x4000_10F0); // MD=1, DSP=1, IMASK=15
    a.ldc_sr(0);
    a.emit(0x0052); // stc mod, r0
    a.mov_l_store_disp(0, 2, 3); // +0x4C MOD
    a.emit(0x0062); // stc rs, r0
    a.mov_l_store_disp(0, 2, 4); // +0x50 RS
    a.emit(0x0072); // stc re, r0
    a.mov_l_store_disp(0, 2, 5); // +0x54 RE

    a.mov_l_lit(1, 0xFF00_0000);
    a.mov_l_load_disp(1, 0, 0); // PTEH
    a.mov_l_store_disp(0, 2, 6); // +0x58 PTEH
    a.mov_l_load_disp(1, 1, 0); // PTEL
    a.mov_l_store_disp(0, 2, 7); // +0x5C PTEL
    a.mov_l_load_disp(1, 4, 0); // MMUCR
    a.mov_l_store_disp(0, 2, 8); // +0x60 MMUCR
    a.mov_l_lit(1, 0xF600_3E00);
    a.mov_l_load(1, 0);
    a.mov_l_store_disp(0, 2, 9); // +0x64 UTLB[62] addr
    a.mov_l_lit(1, 0xF700_3E00);
    a.mov_l_load(1, 0);
    a.mov_l_store_disp(0, 2, 10); // +0x68 UTLB[62] data

    // Switch to CLEAN_SR (MD=1, RB=0, BL=0, IMASK=15, DSP=0)
    a.mov_l_lit(0, 0x4000_00F0);
    a.mov_l_store_disp(0, 10, 2); // [0x08] = CLEAN_SR
    a.ldc_sr(0);

    // Copy h100 -> VBR+0x100, h400 -> VBR+0x400, RTE;NOP -> VBR+0x600
    a.mov_l_lit(1, 0x100);
    a.add_reg(10, 1);
    for &ch in h100.as_chunks::<4>().0 {
        a.mov_l_lit(0, u32::from_be_bytes(ch));
        a.mov_l_store(0, 1);
        a.add_imm(1, 4);
    }
    a.mov_l_lit(1, 0x400);
    a.add_reg(10, 1);
    for &ch in h400.as_chunks::<4>().0 {
        a.mov_l_lit(0, u32::from_be_bytes(ch));
        a.mov_l_store(0, 1);
        a.add_imm(1, 4);
    }
    a.mov_l_lit(1, 0x600);
    a.add_reg(10, 1);
    a.mov_l_lit(0, 0x002B_0009);
    a.mov_l_store(0, 1);

    a.ldc_vbr(10);
}

pub(super) fn emit_sweep_epilogue(a: &mut Asm) {
    a.mov_reg(10, 2);
    a.add_imm(2, 0x40);
    // Restore UTLB[62], PTEH, PTEL, MMUCR
    a.mov_l_lit(1, 0xF600_3E00);
    a.mov_l_load_disp(2, 9, 0);
    a.mov_l_store(0, 1);
    a.mov_l_lit(1, 0xF700_3E00);
    a.mov_l_load_disp(2, 10, 0);
    a.mov_l_store(0, 1);
    a.mov_l_lit(1, 0xFF00_0000);
    a.mov_l_load_disp(2, 6, 0);
    a.mov_l_store_disp(0, 1, 0);
    a.mov_l_load_disp(2, 7, 0);
    a.mov_l_store_disp(0, 1, 1);
    a.mov_l_load_disp(2, 8, 0);
    a.mov_l_store_disp(0, 1, 4);

    // Restore GBR, MOD, RS, RE (with SR.DSP=1!), then VBR, SR
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.mov_l_load_disp(2, 2, 0);
    a.emit(0x401E); // ldc r0, gbr
    a.mov_l_load_disp(2, 3, 0);
    a.emit(0x405E); // ldc r0, mod
    a.mov_l_load_disp(2, 4, 0);
    a.emit(0x406E); // ldc r0, rs
    a.mov_l_load_disp(2, 5, 0);
    a.emit(0x407E); // ldc r0, re
    a.mov_l_load_disp(2, 0, 0);
    a.ldc_vbr(0);
    a.mov_l_load_disp(2, 1, 0);
    a.ldc_sr(0);

    for r in (8..=14).rev() {
        a.mov_l_load_postinc(15, r);
    }
    a.lds_l_pr_pop(15);
    a.mov_imm(0, 0);
    a.rts();
    a.nop();
}

/// Table-driven P2 opcode sweep runner.
///
/// For each `(label, op, sr_dsp)` in `tests`, writes `[op, nop, nop, jmp @r13, nop]`
/// into P2 `scratch + 0x300`, sets `R0..R7 = scratch + 0x240`, `GBR = scratch + 0x240`,
/// `PR = after`, `SPC = after`, `SSR = test_sr`, `MMUCR.URC = 62`, `PTEL = 0`,
/// executes the slot, and records `(spc_off << 24) | (vec_tag << 16) | expevt` (0 if no trap).
fn build_table_decode_sweep(tests: &[(String, u16, bool)]) -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new_auto_flush();
    emit_sweep_prologue(&mut a);

    // Set up P2 slot at r12 = scratch + 0x300:
    //   +0: <op>
    //   +2: nop (0x0009)
    //   +4: nop (0x0009)
    //   +6: jmp @r13 (0x4D2B)
    //   +8: nop (0x0009)
    a.mov_l_lit(12, 0x300);
    a.add_reg(10, 12);
    a.mov_l_store_disp(12, 10, 3); // [0x0C] = SLOT_PC
    a.mov_l_lit(0, 0x0009_0009);
    a.mov_l_store_disp(0, 12, 1); // +4? Wait: disp=1 -> +4! Let's write +2, +4, +6, +8 as u16!
    a.mov_l_lit(0, 0x0009);
    a.mov_w_store_disp(0, 12, 1); // +2: nop
    a.mov_w_store_disp(0, 12, 2); // +4: nop
    a.mov_l_lit(0, 0x4D2B);
    a.mov_w_store_disp(0, 12, 3); // +6: jmp @r13
    a.mov_l_lit(0, 0x0009);
    a.mov_w_store_disp(0, 12, 4); // +8: nop

    // Point MMUCR.URC = 62, PTEH = 0x0200_0055, PTEL = 0 so LDTLB (0x0?38) is 100% harmless!
    a.mov_l_lit(1, 0xFF00_0000);
    a.mov_l_lit(0, 0x0200_0055);
    a.mov_l_store_disp(0, 1, 0); // PTEH
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 1, 1); // PTEL (V=0)
    a.mov_l_load_disp(1, 4, 0);
    a.mov_l_lit(2, !(0x3Fu32 << 10));
    a.and_reg(2, 0);
    a.mov_l_lit(2, 62 << 10);
    a.or_reg(2, 0);
    a.mov_l_store_disp(0, 1, 4);

    // Initialize r8 = table ptr (PC-relative via bsr), r9 = count, r11 = safe_buf (scratch+0x240)
    a.mov_l_lit(11, 0x240);
    a.add_reg(10, 11);
    // Seed scratch+0x200..0x280 with safe clean values (0x0000_0000)
    a.mov_l_lit(1, 0x200);
    a.add_reg(10, 1);
    a.mov_imm(0, 0);
    a.mov_imm(2, 32);
    a.label("zero_sb");
    a.mov_l_store(0, 1);
    a.add_imm(1, 4);
    a.dt(2);
    a.bf("zero_sb");

    // Get runtime addresses of `after_op` (into r13) and `op_table` (into r8) using BSR trick
    // Since code runs in P2 (`0xA802_xxxx`), PR from BSR is exact P2 runtime address!
    a.bsr("get_table_addr");
    a.nop();
    a.label("table_anchor");
    // r8 = PR + (op_table - table_anchor) -> compute via mov_l_label? No, mov_l_label emits link-time 0-based offset!
    // So runtime_addr = (PR - table_anchor_off) + target_off!
    // Even simpler: use `bsr` right above `op_table` or compute `base = PR - anchor`!
    a.mov_l_label(1, "table_anchor");
    a.sub_reg(1, 8); // r8 = code_runtime_base!
    a.mov_l_label(13, "after_op");
    a.add_reg(8, 13); // r13 = runtime address of `after_op`!
    a.mov_l_store_disp(13, 10, 0); // VBR[0x00] = RESUME_PC = after_op
    a.mov_l_label(1, "op_table");
    a.add_reg(1, 8); // r8 = runtime address of `op_table`!
    a.mov_l_lit(9, tests.len() as u32);

    // Main sweep loop: each table entry is u32 `(sr_dsp << 16) | op`
    a.label("sweep_loop");
    a.mov_l_load_postinc(8, 0); // r0 = (sr_dsp << 16) | op
    a.mov_w_store(0, 12); // write low 16 bits (op) into P2 slot+0!
    // Build test_sr in r1 = 0x4000_00F0 | ((r0 & 0x10000) ? 0x1000 : 0)
    a.mov_l_lit(2, 0x0001_0000);
    a.tst_reg(2, 0);
    a.mov_l_lit(1, 0x4000_00F0);
    a.bt("no_dsp_bit");
    a.mov_l_lit(2, 0x0000_1000);
    a.or_reg(2, 1);
    a.label("no_dsp_bit");
    a.mov_l_store_disp(1, 10, 2); // VBR[0x08] = CLEAN_SR for handler return
    a.ldc_sr(1);
    a.ldc_ssr(1);
    a.ldc_spc(13);

    // Clear exc slot [0x04] and reset RS=0, RE=0 (while SR.DSP=1!), GBR=r11, R0..R7=r11, PR=r13
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 10, 1); // [0x04] = 0
    a.emit(0x406E); // ldc r0, rs
    a.emit(0x407E); // ldc r0, re
    a.ldc_sr(1); // restore test_sr (DSP=0 or DSP=1) AFTER clearing RS/RE!
    a.mov_reg(11, 0);
    a.emit(0x401E); // ldc r0, gbr
    for reg in 0..8u16 {
        a.mov_reg(11, reg);
    }
    a.emit(0x4D2A); // lds r13, pr (PR = after_op!)
    a.jmp(12);
    a.nop();

    a.label("after_op");
    // Restore clean kernel SR immediately (clears any RF/RC/S/T/DSP side effects)
    a.mov_l_lit(0, 0x4000_00F0);
    a.ldc_sr(0);
    // Record packed result word from VBR[0x04] -> out_buf
    a.mov_l_load_disp(10, 1, 0);
    a.mov_l_store(0, 14);
    a.add_imm(14, 4);

    a.dt(9);
    a.bf("sweep_loop");

    emit_sweep_epilogue(&mut a);

    a.label("get_table_addr");
    a.sts_pr(8);
    a.rts();
    a.nop();

    a.flush_lits_raw();
    // 4-byte align table
    if !a.pc_off().is_multiple_of(4) {
        a.nop();
    }
    a.label("op_table");
    let mut names = Vec::with_capacity(tests.len());
    for (name, op, dsp) in tests {
        let word = ((*dsp as u32) << 16) | (*op as u32);
        a.emit((word >> 16) as u16);
        a.emit(word as u16);
        names.push(name.clone());
    }

    (a.finish(0), names)
}

/// Sweep 1A: All sparse low-bytes of `0x00xx` and `0x01xx` (low nibbles `0,1,2,3,8,9,A,B`),
/// skipping `0x*1B` (SLEEP, tested with TMU0 wakeup in `sweep-edges`) and `0x*03`/`0x*23`
/// (`BSRF`/`BRAF`, tested with `Rn=0` in `sweep-edges`), with both `SR.DSP=0` and `SR.DSP=1`.
pub(crate) fn build_sweep_decode_0() -> (Vec<u8>, Vec<String>) {
    let mut tests = Vec::new();
    for dsp in [false, true] {
        let dtag = if dsp { "D1" } else { "D0" };
        for hi_n in [0x0000u16, 0x0100u16] {
            for low in 0x00u16..=0xFF {
                let nib = low & 0xF;
                if matches!(nib, 4 | 5 | 6 | 7 | 0xC | 0xD | 0xE | 0xF) {
                    continue; // standard MOV/MUL/MAC
                }
                if matches!(low, 0x1B | 0x03 | 0x23) {
                    continue; // SLEEP / BSRF / BRAF tested separately
                }
                let op = hi_n | low;
                tests.push((format!("OP_{op:04X}_{dtag}"), op, dsp));
            }
        }
    }
    build_table_decode_sweep(&tests)
}

/// Sweep 1B: All sparse low-bytes of `0x41xx` (skipping `0x*C/D/F` and `07/0E/27/2E/0B/2B`),
/// plus `0x2123`, `0x3121`, `0x3129`, and all 16 sub-opcodes of `0x8xxx`, with `SR.DSP=0` and `1`.
pub(crate) fn build_sweep_decode_4_8() -> (Vec<u8>, Vec<String>) {
    let mut tests = Vec::new();
    for dsp in [false, true] {
        let dtag = if dsp { "D1" } else { "D0" };
        // 0x2xxx / 0x3xxx undefined low nibbles
        for op in [0x2123u16, 0x3121, 0x3129] {
            tests.push((format!("OP_{op:04X}_{dtag}"), op, dsp));
        }
        // 0x41xx sparse space
        for low in 0x00u16..=0xFF {
            let nib = low & 0xF;
            if matches!(nib, 0xC | 0xD | 0xF) {
                continue; // SHAD / SHLD / MAC.W
            }
            if matches!(low, 0x07 | 0x0E | 0x27 | 0x2E | 0x0B | 0x2B) {
                continue; // LDC SR / LDC VBR / JSR / JMP (tested separately)
            }
            let op = 0x4100 | low;
            tests.push((format!("OP_{op:04X}_{dtag}"), op, dsp));
        }
        // All 16 0x8xxx sub-opcodes (safe Rn=R1 or disp=0)
        for sub in 0u16..16 {
            let op = match sub {
                0x0 | 0x1 | 0x4 | 0x5 => 0x8000 | (sub << 8) | 0x0010, // @(0, r1)
                _ => 0x8000 | (sub << 8),                              // disp=0 / imm=0
            };
            tests.push((format!("OP_{op:04X}_{dtag}"), op, dsp));
        }
    }
    build_table_decode_sweep(&tests)
}

/// Sweep 1C: `0xFxxx` DSP decode space (`MOVS` all 16 `ds` codes × 4 `MM` modes × W/L × ld/st,
/// standalone `0xF000..=0xF3FF` XY transfers, and `0xF800` + undocumented `op2` top nibbles/gaps).
pub(crate) fn build_sweep_decode_f() -> (Vec<u8>, Vec<String>) {
    let mut tests = Vec::new();
    // 1. MOVS (0xF400..0xF7FF): AA=1 (r5 -> scratch+0x240), all 16 ds codes × MM=0..=3 × L/W × ld/st
    // Wait: test MM=0..3 for ds=7 (A0) and all ds=0..15 for MM=1 (@r5) W/L ld/st
    for ds in 0u16..16 {
        for wl in [0u16, 2] {
            for dir in [0u16, 1] {
                // AA=1 (r5), MM=1 (@r5): 0xF504 | (ds<<4) | wl | dir
                let op = 0xF504 | (ds << 4) | wl | dir;
                tests.push((format!("MOVS_DS{ds:X}_{op:04X}"), op, true));
            }
        }
    }
    // MM=0 (0xF500), MM=2 (@r5+), MM=3 (@r5+r8) for ds=7 (A0)
    for mm in [0u16, 2, 3] {
        for wl in [0u16, 2] {
            for dir in [0u16, 1] {
                let op = 0xF570 | (mm << 2) | wl | dir;
                tests.push((format!("MOVS_MM{mm}_{op:04X}"), op, true));
            }
        }
    }
    // 2. Standalone 0xF000..0xF3FF: ix=0..3, iy=0..3, x/y store/load (using r4..r7 = scratch+0x240, r8? WAIT: r8 is table ptr!)
    // CAREFUL: MOVX/MOVY with ix==3 or iy==3 reads R8 as index register (never writes R8!), which is safe!
    // Wait: if R8 is code address (~0xA802_xxxx), R4 += R8 would make R4 wrap to invalid address ONLY on next op,
    // and each loop iteration resets R4..R7 = r11! Still, test ix in 0..=2, iy in 0..=2 here so R8 isn't even added!
    for op in [
        0xF000u16, 0xF001, 0xF004, 0xF005, 0xF010, 0xF011, 0xF020, 0xF024, 0xF035, 0xF105, 0xF205,
        0xF305, 0xF0C5, 0xF0F5,
    ] {
        tests.push((format!("XY_{op:04X}"), op, true));
    }
    // 3. Test SR.DSP=0 trapping on representative F0xx, F4xx, F8xx
    for op in [0xF000u16, 0xF574, 0xF800] {
        tests.push((format!("DSP0_{op:04X}"), op, false));
    }
    build_table_decode_sweep(&tests)
}

/// Sweep 2: Delay-slot legality (`BRA +0; <op>`).
/// Tests every instruction family in the delay slot of `BRA +0` (`0xA000`) with `SR.DSP=1`.
pub(crate) fn build_sweep_slot() -> (Vec<u8>, Vec<String>) {
    let candidates: &[(&str, u16)] = &[
        ("NOP", 0x0009),
        ("ADD_IMM", 0x7101),
        ("BRA", 0xA000),
        ("BSR", 0xB000),
        ("BT", 0x8900),
        ("BF", 0x8B00),
        ("BT_S", 0x8D00),
        ("BF_S", 0x8F00),
        ("BRAF", 0x0123),
        ("BSRF", 0x0103),
        ("JMP", 0x412B),
        ("JSR", 0x410B),
        ("RTS", 0x000B),
        ("RTE", 0x002B),
        ("TRAPA", 0xC301),
        ("MOVA", 0xC701),
        ("MOVW_PC", 0x9101),
        ("MOVL_PC", 0xD101),
        ("LDRS", 0x8C01),
        ("LDRE", 0x8E01),
        ("SETRC_IMM", 0x8200),
        ("SETRC_RN", 0x4114),
        ("STC_SR", 0x0102),
        ("LDC_SR", 0x420E),  // R2 holds CLEAN_SR!
        ("LDCL_SR", 0x4107), // @R1 holds CLEAN_SR!
        ("LDC_GBR", 0x411E),
        ("LDC_VBR", 0x432E), // R3 holds VBR!
        ("LDC_SSR", 0x413E),
        ("LDC_SPC", 0x414E),
        ("LDC_MOD", 0x415E),
        ("LDC_RS", 0x416E),
        ("LDC_RE", 0x417E),
        ("LDC_R0B", 0x418E),
        ("LDS_PR", 0x412A),
        ("LDS_DSR", 0x416A),
        ("LDTLB", 0x0038),
        ("SYNCO", 0x00AB),
        ("PREF", 0x0183),
        ("PREFI", 0x01D3),
        ("OCBI", 0x0193),
        ("OCBP", 0x01A3),
        ("OCBWB", 0x01B3),
        ("ICBI", 0x01E3),
        ("MOVCA", 0x01C3),
        ("MOVLI", 0x0163),
        ("MOVCO", 0x0173),
        ("TAS_B", 0x411B),
        ("CLRT", 0x0008),
        ("SETT", 0x0018),
        ("CLRS", 0x0048),
        ("SETS", 0x0058),
        ("CLRMAC", 0x0028),
        ("DIV0U", 0x0019),
        ("MOVS_W", 0xF574),
        ("MOVXY_NOP", 0xF000),
        ("DSP32_F800", 0xF800),
        ("ILL_0000", 0x0000),
        ("ILL_410C_NO_2123", 0x2123),
        ("ILL_8300", 0x8300),
    ];

    let mut a = Asm::new_auto_flush();
    emit_sweep_prologue(&mut a);

    // P2 slot at r12 = scratch + 0x300:
    //   +0: bra +0 (0xA000 -> jumps to +4!)
    //   +2: <op>   (delay slot!)
    //   +4: nop    (0x0009)
    //   +6: nop    (0x0009)
    //   +8: jmp @r13 (0x4D2B)
    //   +A: nop    (0x0009)
    a.mov_l_lit(12, 0x300);
    a.add_reg(10, 12);
    a.mov_l_store_disp(12, 10, 3); // [0x0C] = SLOT_PC
    a.mov_l_lit(0, 0xA000);
    a.mov_w_store_disp(0, 12, 0); // +0: bra +0
    a.mov_l_lit(0, 0x0009);
    a.mov_w_store_disp(0, 12, 2); // +4: nop
    a.mov_w_store_disp(0, 12, 3); // +6: nop
    a.mov_l_lit(0, 0x4D2B);
    a.mov_w_store_disp(0, 12, 4); // +8: jmp @r13
    a.mov_l_lit(0, 0x0009);
    a.mov_w_store_disp(0, 12, 5); // +A: nop

    // MMUCR.URC = 62, PTEL = 0 so LDTLB is harmless
    a.mov_l_lit(1, 0xFF00_0000);
    a.mov_l_lit(0, 0x0200_0055);
    a.mov_l_store_disp(0, 1, 0);
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 1, 1);
    a.mov_l_load_disp(1, 4, 0);
    a.mov_l_lit(2, !(0x3Fu32 << 10));
    a.and_reg(2, 0);
    a.mov_l_lit(2, 62 << 10);
    a.or_reg(2, 0);
    a.mov_l_store_disp(0, 1, 4);

    // Safe buffer r11 = scratch + 0x240, holding CLEAN_SR (0x4000_10F0) so LDCL_SR is safe!
    a.mov_l_lit(11, 0x240);
    a.add_reg(10, 11);
    a.mov_l_lit(0, 0x4000_10F0);
    a.mov_l_store(0, 11);
    a.mov_l_store_disp(0, 10, 2); // VBR[0x08] = CLEAN_SR with DSP=1

    a.bsr("slot_get_addr");
    a.nop();
    a.label("slot_anchor");
    a.mov_l_label(1, "slot_anchor");
    a.sub_reg(1, 8);
    a.mov_l_label(13, "slot_after");
    a.add_reg(8, 13);
    a.mov_l_store_disp(13, 10, 0); // RESUME_PC
    a.mov_l_label(1, "slot_table");
    a.add_reg(1, 8);
    a.mov_l_lit(9, candidates.len() as u32);

    a.label("slot_loop");
    a.mov_w_load(8, 0);
    a.add_imm(8, 2);
    a.mov_w_store_disp(0, 12, 1); // write <op> at slot+2 (delay slot of BRA +0)

    a.mov_l_lit(0, 0x4000_10F0); // MD=1, DSP=1, IMASK=15
    a.ldc_sr(0);
    a.ldc_ssr(0);
    a.ldc_spc(13);
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 10, 1); // clear exc word
    a.emit(0x406E); // RS = 0
    a.emit(0x407E); // RE = 0
    a.mov_reg(11, 0);
    a.emit(0x401E); // GBR = r11
    a.mov_reg(11, 1); // R1 = scratch+0x240 (contains CLEAN_SR!)
    a.mov_l_lit(2, 0x4000_10F0); // R2 = CLEAN_SR (for LDC R2, SR)
    a.mov_reg(10, 3); // R3 = VBR (for LDC R3, VBR)
    a.mov_reg(11, 4);
    a.mov_reg(11, 5);
    a.mov_reg(11, 6);
    a.mov_reg(11, 7);
    a.emit(0x4D2A); // PR = after
    a.jmp(12);
    a.nop();

    a.label("slot_after");
    a.mov_l_lit(0, 0x4000_00F0);
    a.ldc_sr(0);
    a.mov_l_load_disp(10, 1, 0);
    a.mov_l_store(0, 14);
    a.add_imm(14, 4);
    // Restore @r11 = CLEAN_SR in case TAS.B/MOVCA/etc. touched it
    a.mov_l_lit(0, 0x4000_10F0);
    a.mov_l_store(0, 11);

    a.dt(9);
    a.bf("slot_loop");

    emit_sweep_epilogue(&mut a);

    a.label("slot_get_addr");
    a.sts_pr(8);
    a.rts();
    a.nop();

    a.flush_lits_raw();
    a.label("slot_table");
    let mut names = Vec::with_capacity(candidates.len());
    for &(name, op) in candidates {
        a.emit(op);
        names.push(format!("SLOT_{name}"));
    }
    (a.finish(0), names)
}

/// Sweep 3: Exhaustive User-Mode (`SR.MD=0`) privilege table.
/// Maps `scratch` P2 page at `P0 0x0200_0000` (PR=3 RW, D=1, V=1, C=0, SH=1), places
/// `[op, TRAPA #1]` in the page, enters User Mode via `RTE`, and records exact
/// `(spc_off << 24) | (vec_tag << 16) | expevt`:
/// - `0x02010160` (TRAPA #1 at +2) => ALLOWED in user mode!
/// - `0x00010180` (EXPEVT 0x180 at +0) => PRIVILEGED / ILLEGAL in user mode!
pub(crate) fn build_sweep_user() -> (Vec<u8>, Vec<String>) {
    let mut tests: Vec<(String, u16, bool)> = Vec::new();
    let ops: &[(&str, u16)] = &[
        // STC Rn (0x01m2)
        ("STC_SR", 0x0102),
        ("STC_GBR", 0x0112),
        ("STC_VBR", 0x0122),
        ("STC_SSR", 0x0132),
        ("STC_SPC", 0x0142),
        ("STC_MOD", 0x0152),
        ("STC_RS", 0x0162),
        ("STC_RE", 0x0172),
        ("STC_R0B", 0x0182),
        // STC.L @-Rn (0x41m3)
        ("STCL_SR", 0x4103),
        ("STCL_GBR", 0x4113),
        ("STCL_VBR", 0x4123),
        ("STCL_SSR", 0x4133),
        ("STCL_SPC", 0x4143),
        ("STCL_MOD", 0x4153),
        ("STCL_RS", 0x4163),
        ("STCL_RE", 0x4173),
        ("STCL_R0B", 0x4183),
        // LDC Rn (0x41mE)
        ("LDC_SR", 0x410E),
        ("LDC_GBR", 0x411E),
        ("LDC_VBR", 0x412E),
        ("LDC_SSR", 0x413E),
        ("LDC_SPC", 0x414E),
        ("LDC_MOD", 0x415E),
        ("LDC_RS", 0x416E),
        ("LDC_RE", 0x417E),
        ("LDC_R0B", 0x418E),
        // LDC.L @Rn+ (0x41m7)
        ("LDCL_SR", 0x4107),
        ("LDCL_GBR", 0x4117),
        ("LDCL_VBR", 0x4127),
        ("LDCL_SSR", 0x4137),
        ("LDCL_SPC", 0x4147),
        ("LDCL_MOD", 0x4157),
        ("LDCL_RS", 0x4167),
        ("LDCL_RE", 0x4177),
        ("LDCL_R0B", 0x4187),
        // STS / STS.L / LDS / LDS.L (MACH, MACL, PR, SGR, DSR, A0, X0, DBR)
        ("STS_MACH", 0x010A),
        ("STS_PR", 0x012A),
        ("STS_SGR", 0x013A),
        ("STS_DSR", 0x016A),
        ("STS_A0", 0x017A),
        ("STS_X0", 0x018A),
        ("STS_DBR", 0x01FA),
        ("STSL_SGR", 0x4132),
        ("STSL_DSR", 0x4162),
        ("STSL_DBR", 0x41F2),
        ("LDS_MACH", 0x410A),
        ("LDS_DSR", 0x416A),
        ("LDS_A0", 0x417A),
        ("LDS_DBR", 0x41FA),
        ("LDSL_DSR", 0x4166),
        ("LDSL_DBR", 0x41F6),
        // System / Cache / Barrier / LL-SC / DSP repeat
        ("LDTLB", 0x0038),
        ("SLEEP", 0x001B),
        ("RTE", 0x002B),
        ("SYNCO", 0x00AB),
        ("PREF", 0x0183),
        ("PREFI", 0x01D3),
        ("OCBI", 0x0193),
        ("OCBP", 0x01A3),
        ("OCBWB", 0x01B3),
        ("ICBI", 0x01E3),
        ("MOVCA", 0x01C3),
        ("MOVLI", 0x0163),
        ("MOVCO", 0x0173),
        ("TAS_B", 0x411B),
        ("SETRC_IMM", 0x8200),
        ("SETRC_RN", 0x4114),
        ("LDRS", 0x8C00),
        ("LDRE", 0x8E00),
        ("MOVS_W", 0xF574),
        ("MOVXY_NOP", 0xF000),
        ("DSP32_F800", 0xF800),
    ];
    // Test with SR.DSP=1, and also key DSP/MOD/RS/RE/DSR ops with SR.DSP=0!
    for &(name, op) in ops {
        tests.push((format!("U_D1_{name}"), op, true));
    }
    for &(name, op) in &[
        ("STC_MOD", 0x0152u16),
        ("STC_RS", 0x0162),
        ("STC_RE", 0x0172),
        ("LDC_MOD", 0x415E),
        ("STS_DSR", 0x016A),
        ("STS_A0", 0x017A),
        ("LDS_DSR", 0x416A),
        ("SETRC_IMM", 0x8200),
        ("LDRS", 0x8C00),
        ("LDRE", 0x8E00),
        ("MOVS_W", 0xF574),
    ] {
        tests.push((format!("U_D0_{name}"), op, false));
    }

    let mut a = Asm::new_auto_flush();
    emit_sweep_prologue(&mut a);

    // Pick 128B-aligned P2 block inside scratch+0x680..0x700 (never crosses 4KiB!)
    // r12 = P2 slot addr, r11 = P0 slot addr (0x0200_0000 | (r12 & 0xFFF))
    a.mov_l_lit(12, 0x700);
    a.add_reg(10, 12);
    a.mov_l_lit(0, !0x7Fu32);
    a.and_reg(0, 12);
    a.mov_l_lit(0, 0xFFF);
    a.mov_reg(12, 11);
    a.and_reg(0, 11);
    a.mov_l_lit(0, 0x0200_0000);
    a.or_reg(0, 11); // r11 = P0 slot addr!
    a.mov_l_store_disp(11, 10, 3); // [0x0C] = SLOT_PC = P0 slot addr

    // Map UTLB[62]: VPN=0x0200_0000, ASID=0x55, V=1, D=1, SH=1, PR=3, SZ=4K, C=0
    a.mov_l_lit(1, 0xFF00_0000);
    a.mov_l_lit(0, 0x0000_0055);
    a.mov_l_store_disp(0, 1, 0); // PTEH
    a.mov_l_load_disp(1, 4, 0);
    a.mov_l_lit(2, !0x0000_0104u32);
    a.and_reg(2, 0);
    a.mov_imm(2, 1);
    a.or_reg(2, 0); // MMUCR.AT = 1, SV = 0
    a.mov_l_store_disp(0, 1, 4);

    a.mov_l_lit(0, 0x1FFF_F000);
    a.mov_reg(12, 2);
    a.and_reg(0, 2); // PPN
    a.mov_l_lit(1, 0xF600_3E00);
    a.mov_l_lit(0, 0x0200_0355);
    a.mov_l_store(0, 1);
    a.mov_l_lit(1, 0xF700_3E00);
    a.mov_l_lit(0, 0x0000_0176); // V=1, PR=3, SZ=4K, D=1, SH=1, C=0
    a.or_reg(2, 0);
    a.mov_l_store(0, 1);
    // Invalidate ITLB for 0x0200_0000
    a.mov_l_lit(1, 0xF200_0080);
    a.mov_l_lit(0, 0x0200_0055);
    a.mov_l_store(0, 1);

    // Slot layout at P2 r12 (mapped at P0 r11):
    //   +0: <op>
    //   +2: 0x0009 (nop — also serves as safe op2 if <op> is 0xF800!)
    //   +4: 0xC301 (TRAPA #1)
    //   +6: 0xC301 (TRAPA #1)
    a.mov_l_lit(0, 0x0009);
    a.mov_w_store_disp(0, 12, 1);
    a.mov_l_lit(0, 0xC301);
    a.mov_w_store_disp(0, 12, 2);
    a.mov_w_store_disp(0, 12, 3);

    a.bsr("usr_get_addr");
    a.nop();
    a.label("usr_anchor");
    a.mov_l_label(1, "usr_anchor");
    a.sub_reg(1, 8);
    a.mov_l_label(13, "usr_after");
    a.add_reg(8, 13);
    a.mov_l_store_disp(13, 10, 0); // RESUME_PC = usr_after
    a.mov_l_label(1, "usr_table");
    a.add_reg(1, 8);
    a.mov_l_lit(9, tests.len() as u32);

    a.label("usr_loop");
    a.mov_l_load_postinc(8, 0); // (dsp << 16) | op
    a.mov_w_store_disp(0, 12, 0); // write <op> at slot+0
    a.mov_l_lit(2, 0x0001_0000);
    a.tst_reg(2, 0);
    a.mov_l_lit(1, 0x0000_00F0); // USER SR: MD=0, RB=0, BL=0, IMASK=15
    a.bt("usr_no_dsp");
    a.mov_l_lit(2, 0x0000_1000);
    a.or_reg(2, 1);
    a.label("usr_no_dsp");

    // Clear exc word, reset RS/RE with SR.DSP=1, set R0..R7 = r11 + 0x40 (safe writable P0 scratch inside same page!)
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 10, 1);
    a.emit(0x406E); // RS = 0
    a.emit(0x407E); // RE = 0
    a.ldc_ssr(1);
    a.ldc_spc(11);
    a.mov_reg(11, 0);
    a.add_imm(0, 0x40);
    a.emit(0x401E); // GBR = P0+0x40
    for reg in 1..8u16 {
        a.mov_reg(0, reg);
    }
    a.rte();
    a.nop();

    a.label("usr_after");
    a.mov_l_lit(0, 0x4000_00F0);
    a.ldc_sr(0);
    a.mov_l_load_disp(10, 1, 0);
    a.mov_l_store(0, 14);
    a.add_imm(14, 4);

    a.dt(9);
    a.bf("usr_loop");

    // Invalidate ITLB entry before epilogue restores UTLB[62]
    a.mov_l_lit(1, 0xF200_0080);
    a.mov_l_lit(0, 0x0200_0055);
    a.mov_l_store(0, 1);

    emit_sweep_epilogue(&mut a);

    a.label("usr_get_addr");
    a.sts_pr(8);
    a.rts();
    a.nop();

    a.flush_lits_raw();
    if !a.pc_off().is_multiple_of(4) {
        a.nop();
    }
    a.label("usr_table");
    let mut names = Vec::with_capacity(tests.len());
    for (name, op, dsp) in tests {
        let word = ((dsp as u32) << 16) | (op as u32);
        a.emit((word >> 16) as u16);
        a.emit(word as u16);
        names.push(name);
    }
    (a.finish(0), names)
}

/// Sweep 4: Register self-aliasing, fault-atomicity, unaligned LL/SC & cache ops,
/// `BSRF`/`BRAF` aliasing, and `0x011B`/`BRA+0; SLEEP` (with safe TMU0 wakeup).
pub(crate) fn build_sweep_edges() -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new_auto_flush();
    let mut names = Vec::new();
    let rec = |a: &mut Asm, names: &mut Vec<String>, label: &str, reg: u16| {
        a.mov_l_store(reg, 14);
        a.add_imm(14, 4);
        names.push(label.to_string());
    };

    emit_sweep_prologue(&mut a);

    // r11 = P2 scratch+0x240 (4B aligned)
    a.mov_l_lit(11, 0x240);
    a.add_reg(10, 11);

    // 1. MOV.{B,W,L} @Rm+, Rm (post-inc load into SAME register!)
    a.mov_l_lit(0, 0x1234_5678);
    a.mov_l_store(0, 11);
    a.mov_reg(11, 1);
    a.emit(0x6114); // mov.b @r1+, r1
    rec(&mut a, &mut names, "MOVB_POSTINC_SAME", 1);

    a.mov_reg(11, 1);
    a.emit(0x6115); // mov.w @r1+, r1
    rec(&mut a, &mut names, "MOVW_POSTINC_SAME", 1);

    a.mov_reg(11, 1);
    a.emit(0x6116); // mov.l @r1+, r1
    rec(&mut a, &mut names, "MOVL_POSTINC_SAME", 1);

    // 2. MOV.{B,W,L} Rn, @-Rn (pre-dec store of SAME register! Check stored delta = stored - orig_r1)
    a.mov_reg(11, 1);
    a.add_imm(1, 16); // r1 = r11 + 16
    a.mov_reg(1, 2);
    a.emit(0x2116); // mov.l r1, @-r1
    a.mov_l_load(1, 0); // stored value
    a.sub_reg(2, 0); // 0 if pre-dec stored, -4 (0xFFFF_FFFC) if post-dec stored!
    rec(&mut a, &mut names, "MOVL_PREDEC_SAME_DELTA", 0);
    a.sub_reg(2, 1); // r1 - orig_r1 (expect -4)
    rec(&mut a, &mut names, "MOVL_PREDEC_SAME_RN", 1);

    // 3. MOVUA.L @R0+, R0 (0x40E9)
    a.mov_l_lit(0, 0xAABB_CCDD);
    a.mov_l_store(0, 11);
    a.mov_reg(11, 0);
    a.emit(0x40E9); // movua.l @r0+, r0
    rec(&mut a, &mut names, "MOVUA_POSTINC_R0", 0);

    // 4. MAC.W @R1+, @R1+ and MAC.L @R1+, @R1+ (same register n == m!)
    a.mov_l_lit(0, 0x0002_0003); // two i16s: 2, 3
    a.mov_l_store(0, 11);
    a.mov_l_lit(0, 0x0004_0005);
    a.mov_l_store_disp(0, 11, 1);
    a.clrmac();
    a.clrs();
    a.mov_reg(11, 1);
    a.emit(0x411F); // mac.w @r1+, @r1+
    a.sub_reg(11, 1); // r1 delta (2 or 4?)
    rec(&mut a, &mut names, "MACW_SAME_RN_DELTA", 1);
    a.emit(0x001A); // sts macl, r0
    rec(&mut a, &mut names, "MACW_SAME_MACL", 0);

    a.mov_l_lit(0, 3);
    a.mov_l_store_disp(0, 11, 0);
    a.mov_l_lit(0, 7);
    a.mov_l_store_disp(0, 11, 1);
    a.clrmac();
    a.clrs();
    a.mov_reg(11, 1);
    a.emit(0x011F); // mac.l @r1+, @r1+
    a.sub_reg(11, 1); // r1 delta (4 or 8?)
    rec(&mut a, &mut names, "MACL_SAME_RN_DELTA", 1);
    a.emit(0x001A); // sts macl, r0
    rec(&mut a, &mut names, "MACL_SAME_MACL", 0);

    // 5. Fault atomicity: MOV.L @R1+, R2 / LDC.L @R1+, GBR / STS.L PR, @-R1 on odd addr
    // Must leave R1 unmodified when Address Error fires!
    a.bsr("edge_get_addr");
    a.nop();
    a.label("edge_anchor");
    a.mov_l_label(1, "edge_anchor");
    a.sub_reg(1, 8); // r8 = code_base

    // Helper: set RESUME_PC to label, SLOT_PC = 0, clear [0x04]
    let emit_fault_atomicity =
        |a: &mut Asm, names: &mut Vec<String>, name: &str, op: u16, lbl_after: &str| {
            a.mov_l_label(0, lbl_after);
            a.add_reg(8, 0);
            a.mov_l_store_disp(0, 10, 0); // RESUME_PC
            a.mov_imm(0, 0);
            a.mov_l_store_disp(0, 10, 1); // exc = 0
            a.mov_l_store_disp(0, 10, 3); // SLOT_PC = 0
            a.mov_reg(11, 1);
            a.add_imm(1, 1); // odd address!
            a.mov_reg(1, 3); // saved orig R1
            a.emit(op);
            a.nop();
            a.label(lbl_after);
            a.sub_reg(3, 1); // R1 - orig_R1 (0 if unmodified!)
            a.mov_l_store(1, 14);
            a.add_imm(14, 4);
            names.push(format!("{name}_RN_DELTA"));
            a.mov_l_load_disp(10, 1, 0);
            a.mov_l_lit(2, 0xFFFF);
            a.and_reg(2, 0);
            a.mov_l_store(0, 14);
            a.add_imm(14, 4);
            names.push(format!("{name}_EXPEVT"));
        };

    emit_fault_atomicity(&mut a, &mut names, "UNAL_MOVL_POSTINC", 0x6216, "ed_a1");
    emit_fault_atomicity(&mut a, &mut names, "UNAL_LDCL_GBR", 0x4117, "ed_a2");
    emit_fault_atomicity(&mut a, &mut names, "UNAL_STSL_PR", 0x4122, "ed_a3");
    emit_fault_atomicity(&mut a, &mut names, "UNAL_MOVL_PREDEC", 0x2126, "ed_a4");
    // Unaligned MOVLI / MOVCO / MOVCA / OCBI / OCBP / OCBWB / ICBI / PREF
    emit_fault_atomicity(&mut a, &mut names, "UNAL_MOVLI", 0x0163, "ed_a5");
    // For MOVCO with ll_active=0 vs ll_active=1 on odd address!
    a.mov_l_load(11, 0); // clean
    a.emit(0x0B63); // movli.l @r11, r0 (ll_active = 1!)
    emit_fault_atomicity(&mut a, &mut names, "UNAL_MOVCO_LL1", 0x0173, "ed_a6");
    // ll_active = 0 on odd address: does MOVCO still trap 0x100 or succeed with T=0?!
    emit_fault_atomicity(&mut a, &mut names, "UNAL_MOVCO_LL0", 0x0173, "ed_a7");
    emit_fault_atomicity(&mut a, &mut names, "UNAL_MOVCA", 0x01C3, "ed_a8");
    emit_fault_atomicity(&mut a, &mut names, "UNAL_OCBI", 0x0193, "ed_a9");
    emit_fault_atomicity(&mut a, &mut names, "UNAL_OCBP", 0x01A3, "ed_a10");
    emit_fault_atomicity(&mut a, &mut names, "UNAL_OCBWB", 0x01B3, "ed_a11");
    emit_fault_atomicity(&mut a, &mut names, "UNAL_ICBI", 0x01E3, "ed_a12");
    emit_fault_atomicity(&mut a, &mut names, "UNAL_PREF", 0x0183, "ed_a13");

    // 6. DIV0S / DIV1 with n == m!
    a.div0u();
    a.mov_l_lit(1, 0x8000_0005);
    a.div0s(1, 1);
    a.stc_sr(0);
    a.mov_l_lit(2, 0x0303);
    a.and_reg(2, 0);
    rec(&mut a, &mut names, "DIV0S_SAME_SR", 0);
    a.div1(1, 1);
    rec(&mut a, &mut names, "DIV1_SAME_RN", 1);
    a.stc_sr(0);
    a.mov_l_lit(2, 0x0303);
    a.and_reg(2, 0);
    rec(&mut a, &mut names, "DIV1_SAME_SR", 0);

    // 7. BRAF / BSRF with R1 = 0 (target = pc + 4)
    a.mov_imm(1, 0);
    a.mov_imm(2, 0);
    a.emit(0x0123); // braf r1 -> jumps over delay slot to add #1, r2
    a.add_imm(2, 10);
    a.add_imm(2, 1);
    rec(&mut a, &mut names, "BRAF_R1_ZERO", 2);

    a.mov_imm(1, 0);
    a.mov_imm(2, 0);
    a.emit(0x0103); // bsrf r1
    a.add_imm(2, 20);
    a.add_imm(2, 2);
    rec(&mut a, &mut names, "BSRF_R1_ZERO", 2);

    // 8. Safe TMU0-armed test of `0x011B` (SLEEP with n=1) and `BRA +0; SLEEP (0x001B)`:
    // Configure TMU0 (~2ms underflow -> IRQ 0x400 prio 15), install IRQ handler at VBR+0x600
    // that clears TMU0.UNF, sets VBR[0x18]=1, and RTEs.
    // Save TMU0 TSTR, TCOR0, TCNT0, TCR0, IPRA, IMR4 at scratch+0x80..0x98
    a.mov_l_lit(3, 0x80);
    a.add_reg(10, 3);
    a.mov_l_lit(1, 0xA449_0004); // TSTR
    a.mov_b_load(1, 0);
    a.extu_b(0, 0);
    a.mov_l_store_disp(0, 3, 0);
    a.mov_l_lit(1, 0xA449_0008); // TMU0 base
    a.mov_l_load_disp(1, 0, 0);
    a.mov_l_store_disp(0, 3, 1); // TCOR0
    a.mov_l_load_disp(1, 1, 0);
    a.mov_l_store_disp(0, 3, 2); // TCNT0
    a.mov_w_load_disp(1, 4, 0); // TCR0 (+8)
    a.extu_w(0, 0);
    a.mov_l_store_disp(0, 3, 3);
    a.mov_l_lit(1, 0xA408_0000); // IPRA
    a.mov_w_load(1, 0);
    a.extu_w(0, 0);
    a.mov_l_store_disp(0, 3, 4);
    a.mov_l_lit(1, 0xA408_0090); // IMR4
    a.mov_b_load(1, 0);
    a.extu_b(0, 0);
    a.mov_l_store_disp(0, 3, 5);

    // Install VBR+0x600 IRQ handler that stops TMU0, clears UNF, records INTEVT in VBR[0x18],
    // masks interrupts (SSR = 0x4000_00F0), and jumps directly to RESUME_PC (VBR[0x00]) —
    // impossible to spin even if another priority-15 source were pending!
    let h600 = {
        let mut h = Asm::new_auto_flush();
        h.stc_vbr(0);
        h.mov_l_lit(1, 0xFF00_0028); // INTEVT
        h.mov_l_load(1, 2);
        h.mov_l_store_disp(2, 0, 6); // [0x18] = INTEVT that woke us
        h.mov_l_lit(1, 0xA449_0004); // TSTR
        h.mov_b_load(1, 2);
        h.mov_l_lit(3, 0xFE);
        h.and_reg(3, 2);
        h.mov_b_store(2, 1); // stop TMU0
        h.mov_l_lit(1, 0xA449_0010); // TCR0
        h.mov_imm(2, 0);
        h.mov_w_store(2, 1); // clear UNF & UNIE
        h.mov_l_load_disp(0, 0, 2); // RESUME_PC
        h.ldc_spc(2);
        h.mov_l_lit(2, 0x4000_00F0); // mask all IRQs on return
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

    // Helper: arm TMU0 for ~3ms (Pphi/4 = 3.6864MHz -> 12000 ticks), unmask TMU0 at prio 15, lower IMASK=14
    let arm_tmu0 = |a: &mut Asm| {
        a.mov_l_lit(1, 0xA449_0004);
        a.mov_b_load(1, 0);
        a.mov_l_lit(2, 0xFE);
        a.and_reg(2, 0);
        a.mov_b_store(0, 1); // stop TMU0
        a.mov_l_lit(1, 0xA449_0008);
        a.mov_l_lit(0, 12000);
        a.mov_l_store_disp(0, 1, 0); // TCOR0
        a.mov_l_store_disp(0, 1, 1); // TCNT0
        a.mov_imm(0, 0x20); // UNIE=1, TPSC=0 (Pphi/4)
        a.mov_w_store_disp(0, 1, 4); // TCR0
        a.mov_l_lit(1, 0xA408_0000); // IPRA
        a.mov_w_load(1, 0);
        a.mov_l_lit(2, 0xF000);
        a.or_reg(2, 0);
        a.mov_w_store(0, 1);
        a.mov_l_lit(1, 0xA408_00D0); // IMCR4: clear bit 4 (unmask TMU0)
        a.mov_imm(0, 0x10);
        a.mov_b_store(0, 1);
        a.mov_imm(0, 0);
        a.mov_l_store_disp(0, 10, 1); // exc = 0
        a.mov_l_store_disp(0, 10, 6); // irq_intevt = 0
        // Start TMU0
        a.mov_l_lit(1, 0xA449_0004);
        a.mov_b_load(1, 0);
        a.mov_imm(2, 1);
        a.or_reg(2, 0);
        a.mov_b_store(0, 1);
        // Allow only priority-15 interrupts (IMASK=14)
        a.mov_l_lit(0, 0x4000_00E0);
        a.ldc_sr(0);
    };

    // Test 8a: 0x011B (SLEEP with n=1)
    a.mov_l_label(0, "ed_s1");
    a.add_reg(8, 0);
    a.mov_l_store_disp(0, 10, 0);
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 10, 3);
    arm_tmu0(&mut a);
    a.emit(0x011B);
    a.nop();
    a.label("ed_s1");
    a.mov_l_lit(0, 0x4000_00F0);
    a.ldc_sr(0);
    a.mov_l_load_disp(10, 1, 0);
    a.mov_l_lit(2, 0xFFFF);
    a.and_reg(2, 0);
    rec(&mut a, &mut names, "SLEEP_011B_EXPEVT", 0);
    a.mov_l_load_disp(10, 6, 0);
    rec(&mut a, &mut names, "SLEEP_011B_SLEPT", 0);

    // Test 8b: BRA +0; SLEEP (0x001B in delay slot!)
    a.mov_l_label(0, "ed_s2");
    a.add_reg(8, 0);
    a.mov_l_store_disp(0, 10, 0);
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 10, 3);
    arm_tmu0(&mut a);
    a.emit(0xA000); // bra +0
    a.sleep();
    a.nop();
    a.label("ed_s2");
    a.mov_l_lit(0, 0x4000_00F0);
    a.ldc_sr(0);
    a.mov_l_load_disp(10, 1, 0);
    a.mov_l_lit(2, 0xFFFF);
    a.and_reg(2, 0);
    rec(&mut a, &mut names, "SLOT_SLEEP_EXPEVT", 0);
    a.mov_l_load_disp(10, 6, 0);
    rec(&mut a, &mut names, "SLOT_SLEEP_SLEPT", 0);

    // Restore TMU0, IPRA, IMR4 cleanly
    a.mov_l_lit(3, 0x80);
    a.add_reg(10, 3);
    a.mov_l_lit(1, 0xA449_0004);
    a.mov_b_load(1, 0);
    a.mov_l_lit(2, 0xFE);
    a.and_reg(2, 0);
    a.mov_b_store(0, 1); // stop TMU0 first
    a.mov_l_lit(1, 0xA449_0008);
    a.mov_l_load_disp(3, 1, 0);
    a.mov_l_store_disp(0, 1, 0);
    a.mov_l_load_disp(3, 2, 0);
    a.mov_l_store_disp(0, 1, 1);
    a.mov_l_load_disp(3, 3, 0);
    a.mov_w_store_disp(0, 1, 4);
    a.mov_l_lit(1, 0xA408_0000);
    a.mov_l_load_disp(3, 4, 0);
    a.mov_w_store(0, 1);
    a.mov_l_lit(1, 0xA408_00D0); // clear all bits in IMR4 then set saved bits
    a.mov_imm(0, 0x70);
    a.mov_b_store(0, 1);
    a.mov_l_lit(1, 0xA408_0090);
    a.mov_l_load_disp(3, 5, 0);
    a.mov_b_store(0, 1);
    a.mov_l_lit(1, 0xA449_0004);
    a.mov_l_load_disp(3, 0, 0);
    a.mov_b_store(0, 1);

    emit_sweep_epilogue(&mut a);

    a.label("edge_get_addr");
    a.sts_pr(8);
    a.rts();
    a.nop();

    (a.finish(0), names)
}

/// Probes the exact semantics of the undocumented/newly-discovered SH7305 opcodes
/// found by `sweep-decode-*`, `sweep-slot`, and `sweep-user`.
pub(crate) fn build_probe_mystery_ops() -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new_auto_flush();
    let mut names = Vec::new();
    let rec = |a: &mut Asm, names: &mut Vec<String>, label: &str, reg: u16| {
        a.mov_l_store(reg, 14);
        a.add_imm(14, 4);
        names.push(label.to_string());
    };

    emit_sweep_prologue(&mut a);

    // r11 = P2 scratch+0x240, r8 = runtime code_base
    a.mov_l_lit(11, 0x240);
    a.add_reg(10, 11);
    a.bsr("mys_get_addr");
    a.nop();
    a.label("mys_anchor");
    a.mov_l_label(1, "mys_anchor");
    a.sub_reg(1, 8); // r8 = code_base
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 10, 3); // SLOT_PC = 0

    let set_resume = |a: &mut Asm, lbl: &str| {
        a.mov_l_label(0, lbl);
        a.add_reg(8, 0);
        a.mov_l_store_disp(0, 10, 0);
    };

    // --- 1. 0x0088, 0x0098, 0x00C8 (CLRDMXY / SETDMX / SETDMY) ---
    for &(label, init_sr, op) in &[
        ("OP0088_FROM_1CF0", 0x4000_1CF0u32, 0x0088u16),
        ("OP0088_FROM_10F0", 0x4000_10F0, 0x0088),
        ("OP0098_FROM_10F0", 0x4000_10F0, 0x0098),
        ("OP0098_FROM_18F0", 0x4000_18F0, 0x0098), // DMY=1 -> does SETDMX clear DMY or keep DMY?
        ("OP00C8_FROM_10F0", 0x4000_10F0, 0x00C8),
        ("OP00C8_FROM_14F0", 0x4000_14F0, 0x00C8), // DMX=1 -> does SETDMY clear DMX or keep DMX?
    ] {
        let lbl = a.uid("m1");
        set_resume(&mut a, &lbl);
        a.mov_l_lit(0, init_sr);
        a.ldc_sr(0);
        a.emit(op);
        a.label(&lbl);
        a.stc_sr(0);
        rec(&mut a, &mut names, label, 0);
    }
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);

    // --- 2. 0x413A and 0x4136 (LDS/LDS.L SGR?) ---
    a.emit(0x033A); // stc sgr, r3
    a.mov_l_push(3, 15);
    set_resume(&mut a, "m2_a");
    a.mov_l_lit(1, 0xDEAD_BEEF);
    a.emit(0x413A);
    a.label("m2_a");
    a.emit(0x003A); // stc sgr, r0
    rec(&mut a, &mut names, "OP413A_SGR", 0);

    set_resume(&mut a, "m2_b");
    a.mov_l_lit(0, 0xCAFE_BABE);
    a.mov_l_store(0, 11);
    a.mov_reg(11, 1);
    a.emit(0x4136);
    a.label("m2_b");
    a.emit(0x003A); // stc sgr, r0
    rec(&mut a, &mut names, "OP4136_SGR", 0);
    a.sub_reg(11, 1);
    rec(&mut a, &mut names, "OP4136_RN_DELTA", 1);
    set_resume(&mut a, "m2_c");
    a.mov_l_load_postinc(15, 3);
    a.emit(0x433A); // restore SGR if writable
    a.label("m2_c");

    // --- 3. 0x4134 and 0x8A05 (with SR.DSP=1) ---
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.mov_l_lit(0, 0x1111_2222);
    a.emit(0x405E); // ldc r0, mod
    a.mov_l_lit(0, 0x3333_4444);
    a.emit(0x406E); // ldc r0, rs
    a.mov_l_lit(0, 0x5555_6666);
    a.emit(0x407E); // ldc r0, re
    a.mov_imm(0, 0);
    a.emit(0x406A); // lds r0, dsr
    set_resume(&mut a, "m3_a");
    a.mov_l_lit(1, 0x0000_0007);
    a.emit(0x4134);
    a.label("m3_a");
    a.stc_sr(0);
    rec(&mut a, &mut names, "OP4134_SR", 0);
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.emit(0x0052); // stc mod
    rec(&mut a, &mut names, "OP4134_MOD", 0);
    a.emit(0x0062); // stc rs
    rec(&mut a, &mut names, "OP4134_RS", 0);
    a.emit(0x0072); // stc re
    rec(&mut a, &mut names, "OP4134_RE", 0);
    a.emit(0x006A); // sts dsr
    rec(&mut a, &mut names, "OP4134_DSR", 0);
    rec(&mut a, &mut names, "OP4134_R1", 1);

    set_resume(&mut a, "m3_b");
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.emit(0x8A05);
    a.label("m3_b");
    a.stc_sr(0);
    rec(&mut a, &mut names, "OP8A05_SR", 0);
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.emit(0x0052);
    rec(&mut a, &mut names, "OP8A05_MOD", 0);
    a.emit(0x0062);
    rec(&mut a, &mut names, "OP8A05_RS", 0);
    a.emit(0x0072);
    rec(&mut a, &mut names, "OP8A05_RE", 0);

    // Also test 0x8A05 when RS == RE vs RS != RE!
    a.mov_l_lit(0, 0x3333_4444);
    a.emit(0x407E); // RE = RS
    set_resume(&mut a, "m3_c");
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.emit(0x8A05);
    a.label("m3_c");
    a.stc_sr(0);
    rec(&mut a, &mut names, "OP8A05_EQ_SR", 0);
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.mov_imm(0, 0);
    a.emit(0x406E);
    a.emit(0x407E);

    // --- 4. 0x0143 (what does it do to R0, R1, SR, @R1?) ---
    a.mov_l_lit(0, 0x1122_3344);
    a.mov_l_store(0, 11);
    a.mov_reg(11, 1);
    a.mov_l_lit(0, 0x5566_7788);
    set_resume(&mut a, "m4_a");
    a.mov_l_lit(2, 0x4000_10F0);
    a.ldc_sr(2);
    a.emit(0x0143);
    a.label("m4_a");
    rec(&mut a, &mut names, "OP0143_R0", 0);
    a.sub_reg(11, 1);
    rec(&mut a, &mut names, "OP0143_R1_DELTA", 1);
    a.stc_sr(0);
    rec(&mut a, &mut names, "OP0143_SR", 0);
    a.mov_l_load(11, 0);
    rec(&mut a, &mut names, "OP0143_MEM", 0);

    // --- 5. BRA +4; 0xF800; PADD X0, Y0, A0 (0xB107) in delay slot! ---
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.mov_l_lit(0, 0x0010_0000);
    a.emit(0x408A); // lds r0, x0
    a.mov_l_lit(0, 0x0020_0000);
    a.emit(0x40AA); // lds r0, y0
    a.mov_l_lit(0, 0x0001_0000);
    a.emit(0x407A); // lds r0, a0
    set_resume(&mut a, "m5_a");
    a.mov_imm(2, 0);
    a.emit(0xA002); // bra +4 (target = pc + 8!)
    a.emit(0xF800); // delay slot word 1
    a.emit(0xB107); // delay slot word 2 (PADD X0, Y0, A0)
    a.add_imm(2, 1); // +6
    a.add_imm(2, 10); // +8 (BRA +4 target!)
    a.label("m5_a");
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.emit(0x007A); // sts a0, r0
    rec(&mut a, &mut names, "SLOT_DSP32_A0", 0);
    rec(&mut a, &mut names, "SLOT_DSP32_R2", 2);

    // --- 6. User mode STC SR / LDC SR exact bit behavior! ---
    // Map UTLB[62] for P0 execution at r12 (128B aligned inside scratch+0x680..0x700)
    a.mov_l_lit(12, 0x700);
    a.add_reg(10, 12);
    a.mov_l_lit(0, !0x7Fu32);
    a.and_reg(0, 12);
    a.mov_l_lit(0, 0xFFF);
    a.mov_reg(12, 9);
    a.and_reg(0, 9);
    a.mov_l_lit(0, 0x0200_0000);
    a.or_reg(0, 9); // r9 = P0 slot addr
    a.mov_l_store_disp(9, 10, 3); // SLOT_PC

    a.mov_l_lit(1, 0xFF00_0000);
    a.mov_l_lit(0, 0x0000_0055);
    a.mov_l_store_disp(0, 1, 0);
    a.mov_l_load_disp(1, 4, 0);
    a.mov_l_lit(2, !0x0000_0104u32);
    a.and_reg(2, 0);
    a.mov_imm(2, 1);
    a.or_reg(2, 0);
    a.mov_l_store_disp(0, 1, 4);

    a.mov_l_lit(0, 0x1FFF_F000);
    a.mov_reg(12, 2);
    a.and_reg(0, 2);
    a.mov_l_lit(1, 0xF600_3E00);
    a.mov_l_lit(0, 0x0200_0355);
    a.mov_l_store(0, 1);
    a.mov_l_lit(1, 0xF700_3E00);
    a.mov_l_lit(0, 0x0000_0176);
    a.or_reg(2, 0);
    a.mov_l_store(0, 1);
    a.mov_l_lit(1, 0xF200_0080);
    a.mov_l_lit(0, 0x0200_0055);
    a.mov_l_store(0, 1);

    // r8 = code_base already set above!

    // Helper: run 2-word user snippet [op0, TRAPA #1] with initial user_sr, r1, and record (r0, exc_word, final_SSR)
    // 6a: User STC SR, R0 with user_sr = 0x0000_1FF3 (DSP=1,DMY=1,DMX=1,M=1,Q=1,IMASK=F,S=1,T=1)
    a.mov_l_lit(0, 0x0002_C301); // stc sr, r0 ; trapa #1
    a.mov_l_store(0, 12);
    a.mov_l_label(0, "mys_u1");
    a.add_reg(8, 0);
    a.mov_l_store_disp(0, 10, 0);
    a.mov_l_lit(0, 0x0000_1FF3);
    a.ldc_ssr(0);
    a.ldc_spc(9);
    a.mov_l_lit(0, 0xAAAA_BBBB);
    a.rte();
    a.nop();
    a.label("mys_u1");
    rec(&mut a, &mut names, "USR_STC_SR_R0", 0);
    a.mov_l_load_disp(10, 1, 0);
    rec(&mut a, &mut names, "USR_STC_SR_EXC", 0);

    // 6b: User LDC R1, SR with R1 = 0xFFFF_FFFF from user_sr = 0x0000_00F0
    a.mov_l_lit(0, 0x410E_C301); // ldc r1, sr ; trapa #1
    a.mov_l_store(0, 12);
    a.mov_l_label(0, "mys_u2");
    a.add_reg(8, 0);
    a.mov_l_store_disp(0, 10, 0);
    a.mov_l_lit(0, 0x0000_00F0);
    a.ldc_ssr(0);
    a.ldc_spc(9);
    a.mov_l_lit(1, 0xFFFF_FFFF);
    a.rte();
    a.nop();
    a.label("mys_u2");
    a.mov_l_load_disp(10, 5, 0); // SSR recorded at TRAPA #1!
    rec(&mut a, &mut names, "USR_LDC_SR_FFFF_SSR", 0);
    a.mov_l_load_disp(10, 1, 0);
    rec(&mut a, &mut names, "USR_LDC_SR_FFFF_EXC", 0);

    // 6c: User LDC R1, SR with R1 = 0x0000_0000 from user_sr = 0x0FFF_1FF3
    a.mov_l_label(0, "mys_u3");
    a.add_reg(8, 0);
    a.mov_l_store_disp(0, 10, 0);
    a.mov_l_lit(0, 0x0FFF_1FF3);
    a.ldc_ssr(0);
    a.ldc_spc(9);
    a.mov_imm(1, 0);
    a.rte();
    a.nop();
    a.label("mys_u3");
    a.mov_l_load_disp(10, 5, 0);
    rec(&mut a, &mut names, "USR_LDC_SR_0000_SSR", 0);

    // 6d: User mode tests for 0x0088, 0x0098, 0x00C8, 0x0143, 0x4136, 0x413A, 0x4134, 0x8A05 (with DSP=1)
    for &(label, op) in &[
        ("USR_0088", 0x0088u16),
        ("USR_0098", 0x0098),
        ("USR_00C8", 0x00C8),
        ("USR_0143", 0x0143),
        ("USR_4136", 0x4136),
        ("USR_413A", 0x413A),
        ("USR_4134", 0x4134),
        ("USR_8A05", 0x8A05),
    ] {
        let lbl = a.uid("mys_ux");
        a.mov_l_lit(0, ((op as u32) << 16) | 0xC301);
        a.mov_l_store(0, 12);
        a.mov_l_label(0, &lbl);
        a.add_reg(8, 0);
        a.mov_l_store_disp(0, 10, 0);
        a.mov_l_lit(0, 0x0000_10F0); // user mode, DSP=1
        a.ldc_ssr(0);
        a.ldc_spc(9);
        a.mov_reg(9, 1);
        a.add_imm(1, 0x40); // safe P0 addr
        a.rte();
        a.nop();
        a.label(&lbl);
        a.mov_l_load_disp(10, 1, 0);
        rec(&mut a, &mut names, label, 0);
    }

    // Invalidate ITLB entry before epilogue
    a.mov_l_lit(1, 0xF200_0080);
    a.mov_l_lit(0, 0x0200_0055);
    a.mov_l_store(0, 1);

    emit_sweep_epilogue(&mut a);

    a.label("mys_get_addr");
    a.sts_pr(8);
    a.rts();
    a.nop();

    (a.finish(0), names)
}

/// Follow-up probe pinning down exact silicon semantics of:
/// 1. User-mode `STC SR`/`LDC SR` exact read/write bitmasks for `DSP=0` vs `DSP=1`
/// 2. `0x4n34` & `0x8Aii` vs `0x4n14` & `0x82ii` (effect on `RE` bit 0, `SR.RF`, and repeat looping!)
/// 3. `0x0143` effect on dirty P1 O-Cache, I-Cache, and unmapped P0 (TLB miss?)
/// 4. Delay-slot legality of `0x0088/98/C8`, `0x0143`, `0x4136/3A`, `0x4134`, `0x8A05`
pub(crate) fn build_probe_mystery_ops2() -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new_auto_flush();
    let mut names = Vec::new();
    let rec = |a: &mut Asm, names: &mut Vec<String>, label: &str, reg: u16| {
        a.mov_l_store(reg, 14);
        a.add_imm(14, 4);
        names.push(label.to_string());
    };

    emit_sweep_prologue(&mut a);

    a.mov_l_lit(11, 0x240);
    a.add_reg(10, 11);
    a.bsr("m2_get_addr");
    a.nop();
    a.label("m2_anchor");
    a.mov_l_label(1, "m2_anchor");
    a.sub_reg(1, 8); // r8 = code_base
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 10, 3); // SLOT_PC = 0

    let set_resume = |a: &mut Asm, lbl: &str| {
        a.mov_l_label(0, lbl);
        a.add_reg(8, 0);
        a.mov_l_store_disp(0, 10, 0);
    };

    // --- 1. Compare 0x4114 vs 0x4134 and 0x8205 vs 0x8A05 on RE bit 0 & actual repeat loop! ---
    // Start with RS=0x3333_4444, RE=0x5555_6667 (odd!) -> does SETRC (0x4114 / 0x8205) clear RE bit 0?
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.mov_l_lit(0, 0x3333_4444);
    a.emit(0x406E); // RS
    a.mov_l_lit(0, 0x5555_6667);
    a.emit(0x407E); // RE (bit 0 = 1!)
    a.mov_imm(1, 5);
    a.emit(0x4114); // SETRC R1
    a.stc_sr(2);
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.emit(0x0072); // stc re, r0
    rec(&mut a, &mut names, "SETRC_RN_SR", 2);
    rec(&mut a, &mut names, "SETRC_RN_RE_FROM_ODD", 0);

    a.mov_l_lit(0, 0x5555_6667);
    a.emit(0x407E);
    a.emit(0x8205); // SETRC #5
    a.stc_sr(2);
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.emit(0x0072);
    rec(&mut a, &mut names, "SETRC_IMM_SR", 2);
    rec(&mut a, &mut names, "SETRC_IMM_RE_FROM_ODD", 0);

    // Check whether `0x8A03` actually loops in a real repeat loop (LDRS + LDRE + 0x8A03 + 2 nops + body)!
    // Put a 2-instruction body (add #1, r2; add #1, r2) with LDRS/LDRE/0x8A03 (count=3)
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.mov_imm(2, 0);
    set_resume(&mut a, "m2_lp1");
    a.emit(0x8C03); // LDRS +6 (after 2 nops)
    a.emit(0x8E03); // LDRE +6 (body len = 2)
    a.emit(0x8A03); // mystery 8A with imm=3!
    a.nop();
    a.nop();
    a.add_imm(2, 1);
    a.add_imm(2, 1);
    a.label("m2_lp1");
    a.stc_sr(3);
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    rec(&mut a, &mut names, "OP8A03_LOOP_R2", 2);
    rec(&mut a, &mut names, "OP8A03_LOOP_SR", 3);

    // Same with 0x4134 (R1 = 3)!
    a.mov_imm(1, 3);
    a.mov_imm(2, 0);
    set_resume(&mut a, "m2_lp2");
    a.emit(0x8C03);
    a.emit(0x8E03);
    a.emit(0x4134); // mystery 4134 with R1=3!
    a.nop();
    a.nop();
    a.add_imm(2, 1);
    a.add_imm(2, 1);
    a.label("m2_lp2");
    a.stc_sr(3);
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    rec(&mut a, &mut names, "OP4134_LOOP_R2", 2);
    rec(&mut a, &mut names, "OP4134_LOOP_SR", 3);

    // Also test 0x8A00 (imm=0) and 0x4134 with R1=0: does RE still get |= 1?
    set_resume(&mut a, "m2_8a00");
    a.mov_l_lit(0, 0x5555_6666);
    a.emit(0x407E);
    a.emit(0x8A00);
    a.label("m2_8a00");
    a.stc_sr(2);
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.emit(0x0072);
    rec(&mut a, &mut names, "OP8A00_SR", 2);
    rec(&mut a, &mut names, "OP8A00_RE", 0);

    // Test 0x8A03 with 1-instruction body (RS == RE) and 3-instruction body!
    a.mov_imm(2, 0);
    set_resume(&mut a, "m2_lp3");
    a.emit(0x8C03); // RS = body[0]
    a.emit(0x8E02); // RE = body[0] (1-insn body!)
    a.emit(0x8A03);
    a.nop();
    a.nop();
    a.add_imm(2, 1);
    a.label("m2_lp3");
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    rec(&mut a, &mut names, "OP8A03_1INSN_R2", 2);

    a.mov_imm(0, 0);
    a.emit(0x406E);
    a.emit(0x407E);

    // --- 2. 0x0143 cache & MMU behavior ---
    // 2a: Dirty P0 copy-back / P1 O-Cache line: does 0x0143 invalidate/writeback?
    // First test on unmapped P0 0x0201_0000 with MMU AT=1: does 0x0143 TLB-miss or act as pure NOP?
    a.mov_l_lit(1, 0xFF00_0000);
    a.mov_l_load_disp(1, 4, 0);
    a.mov_l_lit(2, !0x0000_0104u32);
    a.and_reg(2, 0);
    a.mov_imm(2, 1);
    a.or_reg(2, 0);
    a.mov_l_store_disp(0, 1, 4); // MMUCR.AT = 1
    set_resume(&mut a, "m2_0143_p0");
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 10, 1);
    a.mov_l_lit(1, 0x0201_0000); // unmapped P0!
    a.emit(0x0143);
    a.label("m2_0143_p0");
    a.mov_l_load_disp(10, 1, 0);
    rec(&mut a, &mut names, "OP0143_UNMAPPED_EXC", 0);

    // 2b: Test 0x0143 on P1 read-cached line after P2 overwrite (does it invalidate O-Cache like OCBI?)
    // r3 = P1 scratch+0x240 (32B aligned), r5 = P2 scratch+0x240
    a.mov_l_lit(3, 0x240);
    a.add_reg(6, 3); // P1 (r6 is P1 scratch_buf!)
    a.mov_l_lit(0, !0x1Fu32);
    a.and_reg(0, 3);
    a.mov_l_lit(0, 0x2000_0000);
    a.mov_reg(3, 5);
    a.or_reg(0, 5); // r5 = P2
    a.ocbp(3);
    a.synco();
    a.mov_l_lit(0, 0x1111_2222);
    a.mov_l_store(0, 5); // P2 = 0x1111_2222
    a.mov_l_load(3, 0); // P1 read -> warm O-cache
    a.mov_l_lit(0, 0x3333_4444);
    a.mov_l_store(0, 5); // P2 overwrite behind O-cache
    set_resume(&mut a, "m2_0143_oc");
    a.mov_reg(3, 1);
    a.emit(0x0143); // does 0x0143 invalidate O-cache?
    a.label("m2_0143_oc");
    a.synco();
    a.mov_l_load(3, 0); // 0x1111_2222 if NOT invalidated, 0x3333_4444 if invalidated!
    rec(&mut a, &mut names, "OP0143_OCACHE_AFTER", 0);
    a.ocbp(3);

    // 2c: Test 0x0143 on I-Cache line after P2 code overwrite!
    a.mov_reg(3, 1);
    a.add_imm(1, 32);
    a.mov_reg(5, 2);
    a.add_imm(2, 32);
    a.ocbp(1);
    a.icbi(1);
    a.synco();
    a.mov_l_lit(0, 0xE011_000B); // mov #0x11, r0; rts
    a.mov_l_store(0, 2);
    a.mov_l_lit(0, 0x0009_0009);
    a.mov_l_store_disp(0, 2, 1);
    a.synco();
    a.jsr(1);
    a.nop();
    a.mov_l_lit(0, 0xE022_000B); // overwrite via P2
    a.mov_l_store(0, 2);
    a.synco();
    set_resume(&mut a, "m2_0143_ic");
    a.emit(0x0143); // does 0x0143 invalidate I-Cache?
    a.label("m2_0143_ic");
    a.synco();
    a.jsr(1);
    a.nop();
    rec(&mut a, &mut names, "OP0143_ICACHE_AFTER", 0);
    a.icbi(1);

    // --- 3. User mode STC SR / LDC SR exact bitmasks for DSP=0 vs DSP=1 ---
    a.mov_l_lit(12, 0x700);
    a.add_reg(10, 12);
    a.mov_l_lit(0, !0x7Fu32);
    a.and_reg(0, 12);
    a.mov_l_lit(0, 0xFFF);
    a.mov_reg(12, 9);
    a.and_reg(0, 9);
    a.mov_l_lit(0, 0x0200_0000);
    a.or_reg(0, 9); // r9 = P0 slot addr
    a.mov_l_store_disp(9, 10, 3); // SLOT_PC

    a.mov_l_lit(1, 0xFF00_0000);
    a.mov_l_lit(0, 0x0000_0055);
    a.mov_l_store_disp(0, 1, 0);
    a.mov_l_lit(0, 0x1FFF_F000);
    a.mov_reg(12, 2);
    a.and_reg(0, 2);
    a.mov_l_lit(1, 0xF600_3E00);
    a.mov_l_lit(0, 0x0200_0355);
    a.mov_l_store(0, 1);
    a.mov_l_lit(1, 0xF700_3E00);
    a.mov_l_lit(0, 0x0000_0176);
    a.or_reg(2, 0);
    a.mov_l_store(0, 1);
    a.mov_l_lit(1, 0xF200_0080);
    a.mov_l_lit(0, 0x0200_0055);
    a.mov_l_store(0, 1);

    // 3a: User STC SR, R0 with DSP=0 (user_sr = 0x0000_03F3)
    a.mov_l_lit(0, 0x0002_C301);
    a.mov_l_store(0, 12);
    set_resume(&mut a, "m2_u1");
    a.mov_l_lit(0, 0x0000_03F3);
    a.ldc_ssr(0);
    a.ldc_spc(9);
    a.mov_l_lit(0, 0xAAAA_BBBB);
    a.rte();
    a.nop();
    a.label("m2_u1");
    rec(&mut a, &mut names, "USR_D0_STC_SR_R0", 0);
    a.mov_l_load_disp(10, 1, 0);
    rec(&mut a, &mut names, "USR_D0_STC_SR_EXC", 0);

    // 3b: User LDC R1, SR with DSP=1 (user_sr = 0x0000_10F0), R1 = 0xFFFF_FFFF!
    a.mov_l_lit(0, 0x410E_C301);
    a.mov_l_store(0, 12);
    set_resume(&mut a, "m2_u2");
    a.mov_l_lit(0, 0x0000_10F0);
    a.ldc_ssr(0);
    a.ldc_spc(9);
    a.mov_l_lit(1, 0xFFFF_FFFF);
    a.rte();
    a.nop();
    a.label("m2_u2");
    a.mov_l_load_disp(10, 5, 0); // SSR at TRAPA!
    rec(&mut a, &mut names, "USR_D1_LDC_SR_FFFF_SSR", 0);
    a.mov_l_load_disp(10, 1, 0);
    rec(&mut a, &mut names, "USR_D1_LDC_SR_FFFF_EXC", 0);

    // 3c: User LDC.L @R1+, SR with DSP=0 vs DSP=1
    a.mov_l_lit(0, 0x4107_C301);
    a.mov_l_store(0, 12);
    a.mov_l_lit(0, 0xFFFF_FFFF);
    a.mov_l_store_disp(0, 12, 8); // slot+0x20
    set_resume(&mut a, "m2_u3");
    a.mov_l_lit(0, 0x0000_00F0); // DSP=0
    a.ldc_ssr(0);
    a.ldc_spc(9);
    a.mov_reg(9, 1);
    a.add_imm(1, 0x20);
    a.rte();
    a.nop();
    a.label("m2_u3");
    a.mov_l_load_disp(10, 1, 0);
    rec(&mut a, &mut names, "USR_D0_LDCL_SR_EXC", 0);

    set_resume(&mut a, "m2_u4");
    a.mov_l_lit(0, 0x0000_10F0); // DSP=1
    a.ldc_ssr(0);
    a.ldc_spc(9);
    a.mov_reg(9, 1);
    a.add_imm(1, 0x20);
    a.rte();
    a.nop();
    a.label("m2_u4");
    a.mov_l_load_disp(10, 5, 0);
    rec(&mut a, &mut names, "USR_D1_LDCL_SR_FFFF_SSR", 0);

    // 3d: User STC.L SR, @-R1 with DSP=0 vs DSP=1
    a.mov_l_lit(0, 0x4103_C301);
    a.mov_l_store(0, 12);
    set_resume(&mut a, "m2_u5");
    a.mov_l_lit(0, 0x0000_03F3); // DSP=0
    a.ldc_ssr(0);
    a.ldc_spc(9);
    a.mov_reg(9, 1);
    a.add_imm(1, 0x28);
    a.rte();
    a.nop();
    a.label("m2_u5");
    a.mov_l_load_disp(10, 1, 0);
    rec(&mut a, &mut names, "USR_D0_STCL_SR_EXC", 0);

    // --- 4. Delay-slot legality of newly discovered ops (with SR.DSP=1) ---
    a.mov_l_lit(0, 0x4000_10F0);
    a.ldc_sr(0);
    a.mov_l_lit(0, 0x4000_10F0);
    a.mov_l_store_disp(0, 10, 2); // CLEAN_SR with DSP=1
    for &(label, op) in &[
        ("SLOT_0088", 0x0088u16),
        ("SLOT_0098", 0x0098),
        ("SLOT_00C8", 0x00C8),
        ("SLOT_0143", 0x0143),
        ("SLOT_4136", 0x4136),
        ("SLOT_413A", 0x413A),
        ("SLOT_4134", 0x4134),
        ("SLOT_8A05", 0x8A05),
    ] {
        let lbl = a.uid("m2_sl");
        set_resume(&mut a, &lbl);
        a.mov_imm(0, 0);
        a.mov_l_store_disp(0, 10, 1);
        a.mov_l_store_disp(0, 10, 3);
        a.mov_reg(11, 1);
        a.emit(0xA000); // bra +0
        a.emit(op);
        a.nop();
        a.label(&lbl);
        a.mov_l_lit(0, 0x4000_10F0);
        a.ldc_sr(0);
        a.mov_l_load_disp(10, 1, 0);
        a.mov_l_lit(2, 0xFFFF);
        a.and_reg(2, 0);
        rec(&mut a, &mut names, label, 0);
    }

    // Invalidate ITLB entry before epilogue
    a.mov_l_lit(1, 0xF200_0080);
    a.mov_l_lit(0, 0x0200_0055);
    a.mov_l_store(0, 1);

    emit_sweep_epilogue(&mut a);

    a.label("m2_get_addr");
    a.sts_pr(8);
    a.rts();
    a.nop();

    (a.finish(0), names)
}
