//! Probe v2 sections (6..10): timers, DMAC0 & Store Queue, exceptions/MMU, CPU edge cases, LCD wrap.

use crate::asm::Asm;
use crate::g1a::G1A_CODE_VADDR;

use super::{
    OFF_DMA_BUF, OFF_EXC_OUT, OFF_SCRATCH, OFF_SQ_TRAMP, OFF_VBR_BASE, emit_exc_prep,
    emit_pretouch_code_pages, emit_record, emit_wait_r64,
};

pub(super) fn emit_sections(a: &mut Asm, names: &mut Vec<String>) {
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
        emit_record(a, names, label, 0);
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
    emit_wait_r64(a, 1); // 1/128s = ~28,800 ticks -> guaranteed underflow!
    a.mov_l_lit(4, 0xA449_0004);
    a.mov_imm(0, -2);
    a.and_reg(11, 0);
    a.mov_b_store(0, 4); // stop TMU0
    a.mov_l_lit(4, 0xA449_0010);
    a.mov_w_load(4, 1);
    a.extu_w(1, 1);
    emit_record(a, names, "TMU0_UNF_TCR", 1); // expect 0x0100
    a.mov_l_lit(5, 0xA449_0008);
    a.mov_l_load_disp(5, 1, 2); // reloaded TCNT0 (expect ~0x1233_E000..0x1234_5678 -> top 16 bits = 0x1233 or 0x1234!)
    a.shlr16(2);
    emit_record(a, names, "TMU0_UNF_TCNT_HI16", 2);
    // Writing 0x0100 to TCR0 should NOT clear UNF; writing 0x0000 MUST clear UNF
    a.mov_l_lit(0, 0x0100);
    a.mov_w_store(0, 4);
    a.mov_w_load(4, 1);
    a.extu_w(1, 1);
    emit_record(a, names, "TMU0_UNF_KEEP_ON_W1", 1);
    a.mov_imm(0, 0);
    a.mov_w_store(0, 4);
    a.mov_w_load(4, 1);
    a.extu_w(1, 1);
    emit_record(a, names, "TMU0_UNF_CLR_ON_W0", 1);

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
    emit_record(a, names, "ETMU0_INIT_TSTR", 0);
    a.mov_l_push(0, 15); // save TSTR
    a.mov_l_load_disp(5, 1, 0);
    emit_record(a, names, "ETMU0_INIT_TCOR", 0);
    a.mov_l_push(0, 15); // save TCOR
    a.mov_l_load_disp(5, 2, 0);
    a.mov_l_push(0, 15); // save TCNT
    a.mov_l_lit(4, 0xA44D_003C);
    a.mov_b_load(4, 0);
    a.extu_b(0, 0);
    emit_record(a, names, "ETMU0_INIT_TCR", 0);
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
    emit_record(a, names, "ETMU0_RATE_125MS", 0);

    // ETMU0 underflow test: TCOR = 0x0005_0000, TCNT = 32, wait 2 R64CNT ticks (~512 ticks @ 32kHz)
    a.mov_l_lit(0, 0x0005_0000);
    a.mov_l_store_disp(0, 5, 1); // TCOR
    a.mov_imm(0, 32);
    a.mov_l_store_disp(0, 5, 2); // TCNT
    a.mov_imm(0, 0);
    a.mov_b_store(0, 4); // TCR = 0
    a.mov_imm(0, 1);
    a.mov_b_store(0, 5); // TSTR = 1
    emit_wait_r64(a, 2);
    a.mov_b_load(5, 1);
    a.extu_b(1, 1);
    emit_record(a, names, "ETMU0_UNF_TSTR", 1); // does TSTR stay 1 or auto-clear?
    a.mov_imm(0, 0);
    a.mov_b_store(0, 5); // stop ETMU0
    a.mov_b_load(4, 1);
    a.extu_b(1, 1);
    emit_record(a, names, "ETMU0_UNF_TCR", 1); // expect bit 1 (0x02) = UNF
    a.mov_l_load_disp(5, 2, 2); // TCNT after underflow -> high 16 bits (0x0004/0x0005 if reloaded, 0 if stopped!)
    a.shlr16(2);
    emit_record(a, names, "ETMU0_UNF_TCNT_HI16", 2);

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
    emit_record(a, names, "CMT5_RATE_CLK5_62MS", 1);

    // CMT5 compare match: CMCOR5 = 50, CMCNT5 = 0, wait 2 R64CNT ticks
    a.mov_imm(0, 5);
    a.mov_w_store(0, 5); // CMCSR5 = 5 (clears CMF)
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 5, 1); // CMCNT5 = 0
    a.mov_imm(0, 50);
    a.mov_l_store_disp(0, 5, 2); // CMCOR5 = 50
    a.mov_imm(0, 0x20);
    a.mov_w_store(0, 4); // start ch5
    emit_wait_r64(a, 2);
    a.mov_w_load(4, 1);
    a.extu_w(1, 1);
    emit_record(a, names, "CMT5_MATCH_CMSTR", 1);
    a.mov_imm(0, 0);
    a.mov_w_store(0, 4); // stop ch5
    a.mov_w_load(5, 1);
    a.extu_w(1, 1);
    emit_record(a, names, "CMT5_MATCH_CMCSR", 1);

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
    emit_record(a, names, "DMAC_INIT_DMAOR", 0);
    a.mov_l_push(0, 15); // save DMAOR

    a.mov_l_lit(5, 0xFE00_8020); // DMAC0 base (SAR0, DAR0, TCR0, CHCR0)
    a.mov_l_load(5, 0);
    a.mov_l_push(0, 15);
    a.mov_l_load_disp(5, 1, 0);
    a.mov_l_push(0, 15);
    a.mov_l_load_disp(5, 2, 0);
    a.mov_l_push(0, 15);
    a.mov_l_load_disp(5, 3, 0);
    emit_record(a, names, "DMAC0_INIT_CHCR", 0);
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
    emit_record(a, names, "DMAC0_RAM_CHCR", 0);
    a.mov_l_load_disp(5, 2, 0);
    emit_record(a, names, "DMAC0_RAM_TCR", 0);
    a.mov_l_load(5, 0);
    a.sub_reg(6, 0); // SAR0 - src_phys (expect 16)
    emit_record(a, names, "DMAC0_RAM_SAR_DELTA", 0);
    a.mov_l_load_disp(5, 1, 0);
    a.sub_reg(7, 0); // DAR0 - dst_phys (expect 16)
    emit_record(a, names, "DMAC0_RAM_DAR_DELTA", 0);
    a.mov_l_load(8, 0);
    emit_record(a, names, "DMAC0_RAM_DST0", 0);
    a.mov_l_load_disp(8, 3, 0);
    emit_record(a, names, "DMAC0_RAM_DST3", 0);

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
    emit_record(a, names, "DMAC0_XRAM_DIFF0", 0);
    a.mov_l_load_disp(8, 1, 0);
    a.mov_l_load_disp(6, 1, 1);
    a.sub_reg(1, 0);
    emit_record(a, names, "DMAC0_XRAM_DIFF1", 0);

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
        let mut t = Asm::new_auto_flush();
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
        let mut bytes = t.finish(G1A_CODE_VADDR);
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
    emit_record(a, names, "SQ0_PREF_W0", 0);
    a.mov_l_load_disp(8, 7, 0);
    emit_record(a, names, "SQ0_PREF_W7", 0);
    a.mov_l_load_disp(8, 8, 0);
    emit_record(a, names, "SQ1_PREF_W0", 0);
    a.mov_l_load_disp(8, 15, 0);
    emit_record(a, names, "SQ1_PREF_W7", 0);

    // ---- Section 8: SH-4A Exceptions & MMU Faults (Temporary P2 Uncached VBR) ----
    let exc_handler_bytes = {
        let mut h = Asm::new_auto_flush();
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
        let mut bytes = h.finish(G1A_CODE_VADDR);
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

    emit_pretouch_code_pages(a);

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

    // 8.1: TRAPA #0x42 (verify EXPEVT=0x160, TRA=0x108, SPC-fault=2, R3_BANK0 preserved)
    a.mov_l_lit(3, 0xCAFE_BABE);
    emit_exc_prep(a, "exc_trapa_resume");
    a.label("exc_trapa_fault");
    a.trapa(0x42);
    a.label("exc_trapa_resume");
    a.mov_l_load_disp(9, 0, 0);
    emit_record(a, names, "EXC_TRAPA_EXPEVT", 0);
    a.mov_l_load_disp(9, 1, 0);
    emit_record(a, names, "EXC_TRAPA_TRA", 0);
    a.mov_l_load_disp(9, 3, 0);
    a.mov_l_label(1, "exc_trapa_fault");
    a.sub_reg(1, 0);
    emit_record(a, names, "EXC_TRAPA_SPC_OFF", 0);
    emit_record(a, names, "EXC_TRAPA_BANK0_R3", 3);

    // 8.2: Unaligned 32-bit read (EXPEVT=0x0E0, TEA=p2_scratch+1, SPC-fault=0)
    a.mov_l_lit(6, OFF_SCRATCH);
    a.add_reg(14, 6);
    a.mov_l_lit(0, 0x2000_0000);
    a.or_reg(0, 6); // r6 = p2_scratch (4B aligned)
    a.mov_reg(6, 7);
    a.add_imm(7, 1); // r7 = p2_scratch + 1 (unaligned!)
    emit_exc_prep(a, "exc_raddr_resume");
    a.label("exc_raddr_fault");
    a.mov_l_load(7, 0);
    a.label("exc_raddr_resume");
    a.mov_l_load_disp(9, 0, 0);
    emit_record(a, names, "EXC_RADDR_EXPEVT", 0);
    a.mov_l_load_disp(9, 2, 0);
    a.sub_reg(6, 0);
    emit_record(a, names, "EXC_RADDR_TEA_OFF", 0);
    a.mov_l_load_disp(9, 3, 0);
    a.mov_l_label(1, "exc_raddr_fault");
    a.sub_reg(1, 0);
    emit_record(a, names, "EXC_RADDR_SPC_OFF", 0);

    // 8.3: Unaligned 16-bit write (EXPEVT=0x100, TEA=p2_scratch+1, SPC-fault=0)
    emit_exc_prep(a, "exc_waddr_resume");
    a.label("exc_waddr_fault");
    a.mov_w_store(0, 7);
    a.label("exc_waddr_resume");
    a.mov_l_load_disp(9, 0, 0);
    emit_record(a, names, "EXC_WADDR_EXPEVT", 0);
    a.mov_l_load_disp(9, 2, 0);
    a.sub_reg(6, 0);
    emit_record(a, names, "EXC_WADDR_TEA_OFF", 0);
    a.mov_l_load_disp(9, 3, 0);
    a.mov_l_label(1, "exc_waddr_fault");
    a.sub_reg(1, 0);
    emit_record(a, names, "EXC_WADDR_SPC_OFF", 0);

    // 8.4: General illegal instruction 0x0000 (EXPEVT=0x180, SPC-fault=0)
    emit_exc_prep(a, "exc_ill_resume");
    a.label("exc_ill_fault");
    a.emit(0x0000);
    a.label("exc_ill_resume");
    a.mov_l_load_disp(9, 0, 0);
    emit_record(a, names, "EXC_ILL_EXPEVT", 0);
    a.mov_l_load_disp(9, 3, 0);
    a.mov_l_label(1, "exc_ill_fault");
    a.sub_reg(1, 0);
    emit_record(a, names, "EXC_ILL_SPC_OFF", 0);

    // 8.5: Slot-illegal instruction (BRA + RTS in delay slot -> EXPEVT=0x1A0, SPC-bra=0)
    emit_exc_prep(a, "exc_slot_resume");
    a.label("exc_slot_bra");
    a.bra("exc_slot_resume");
    a.rts(); // illegal in delay slot!
    a.label("exc_slot_resume");
    a.mov_l_load_disp(9, 0, 0);
    emit_record(a, names, "EXC_SLOT_EXPEVT", 0);
    a.mov_l_load_disp(9, 3, 0);
    a.mov_l_label(1, "exc_slot_bra");
    a.sub_reg(1, 0);
    emit_record(a, names, "EXC_SLOT_SPC_OFF", 0);

    // 8.6: Delay-slot unaligned read (BRA + MOV.L @(unaligned), r0 -> EXPEVT=0x0E0, SPC-bra=0)
    emit_exc_prep(a, "exc_daddr_resume");
    a.label("exc_daddr_bra");
    a.bra("exc_daddr_resume");
    a.mov_l_load(7, 0); // address error in delay slot!
    a.label("exc_daddr_resume");
    a.mov_l_load_disp(9, 0, 0);
    emit_record(a, names, "EXC_DADDR_EXPEVT", 0);
    a.mov_l_load_disp(9, 3, 0);
    a.mov_l_label(1, "exc_daddr_bra");
    a.sub_reg(1, 0);
    emit_record(a, names, "EXC_DADDR_SPC_OFF", 0);

    // 8.7: Unmapped P0 TLB read miss (0x0070_0000 -> VBR+0x400, EXPEVT=0x040, TEA=0x0070_0000, PTEH VPN)
    a.mov_l_lit(4, 0xFF00_0000);
    a.mov_l_load(4, 0);
    a.mov_l_push(0, 15); // save PTEH
    a.mov_l_lit(7, 0x0070_0000);
    emit_exc_prep(a, "exc_tlb_resume");
    a.label("exc_tlb_fault");
    a.mov_l_load(7, 0);
    a.label("exc_tlb_resume");
    a.mov_l_load_postinc(15, 0);
    a.mov_l_lit(4, 0xFF00_0000);
    a.mov_l_store(0, 4); // restore PTEH
    a.mov_l_load_disp(9, 0, 0);
    emit_record(a, names, "EXC_TLB_EXPEVT", 0);
    a.mov_l_load_disp(9, 2, 0);
    emit_record(a, names, "EXC_TLB_TEA", 0);
    a.mov_l_load_disp(9, 6, 0);
    a.mov_l_lit(1, 0xFFFF_FC00);
    a.and_reg(1, 0);
    emit_record(a, names, "EXC_TLB_PTEH_VPN", 0);
    a.mov_l_load_disp(9, 7, 0);
    emit_record(a, names, "EXC_TOTAL_HITS", 0); // expect 7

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
    emit_record(a, names, "CPU_TAS_ZERO", 0); // expect 0x0000_8001

    a.mov_imm(0, 1);
    a.mov_b_store(0, 6);
    a.tas_b(6);
    a.movt(1);
    a.mov_b_load(6, 0);
    a.extu_b(0, 0);
    a.shll8(0);
    a.or_reg(1, 0);
    emit_record(a, names, "CPU_TAS_NONZERO", 0); // expect 0x0000_8100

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
    emit_record(a, names, "CPU_MACW_SATPOS_H", 0);
    a.sts_macl(0);
    emit_record(a, names, "CPU_MACW_SATPOS_L", 0);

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
    emit_record(a, names, "CPU_MACW_SATNEG_H", 0);
    a.sts_macl(0);
    emit_record(a, names, "CPU_MACW_SATNEG_L", 0);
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
    emit_record(a, names, "CPU_MACL_NOSAT_H", 0);
    a.sts_macl(0);
    emit_record(a, names, "CPU_MACL_NOSAT_L", 0);
    // Saturated positive 48-bit clamp (expect MACH=0x0000_7FFF, MACL=0xFFFF_FFFF)
    a.sets();
    a.clrmac();
    a.mov_reg(6, 1);
    a.mov_reg(6, 2);
    a.add_imm(2, 4);
    a.mac_l(2, 1);
    a.sts_mach(0);
    emit_record(a, names, "CPU_MACL_SATPOS_H", 0);
    a.sts_macl(0);
    emit_record(a, names, "CPU_MACL_SATPOS_L", 0);
    // Saturated negative 48-bit clamp (0x4000_0000 * -0x4000_0000 -> MACH=0xFFFF_8000, MACL=0x0000_0000)
    a.clrmac();
    a.mov_reg(6, 1);
    a.mov_reg(6, 2);
    a.add_imm(2, 8);
    a.mac_l(2, 1);
    a.sts_mach(0);
    emit_record(a, names, "CPU_MACL_SATNEG_H", 0);
    a.sts_macl(0);
    emit_record(a, names, "CPU_MACL_SATNEG_L", 0);
    a.clrs();

    // 9.4: MUL.L / MULS.W / MULU.W / SWAP / ROT / SHAR
    a.mov_l_lit(1, 0x1234_5678);
    a.mov_l_lit(2, 0x9ABC_DEF1);
    a.mul_l(2, 1);
    a.sts_macl(0);
    emit_record(a, names, "CPU_MULL", 0);
    a.muls_w(2, 1);
    a.sts_macl(0);
    emit_record(a, names, "CPU_MULSW", 0);
    a.mulu_w(2, 1);
    a.sts_macl(0);
    emit_record(a, names, "CPU_MULUW", 0);
    a.swap_b(1, 0);
    emit_record(a, names, "CPU_SWAPB", 0);
    a.swap_w(1, 0);
    emit_record(a, names, "CPU_SWAPW", 0);
    a.mov_l_lit(1, 0x8000_0003);
    a.rotl(1);
    a.movt(2);
    emit_record(a, names, "CPU_ROTL_VAL", 1);
    emit_record(a, names, "CPU_ROTL_T", 2);
    a.mov_l_lit(1, 0x8000_0003);
    a.rotr(1);
    a.movt(2);
    emit_record(a, names, "CPU_ROTR_VAL", 1);
    a.sett();
    a.mov_l_lit(1, 0x0000_0002);
    a.rotcr(1);
    a.movt(2);
    emit_record(a, names, "CPU_ROTCR_VAL", 1);
    emit_record(a, names, "CPU_ROTCR_T", 2);
    a.mov_l_lit(1, 0x8000_0003);
    a.shar(1);
    a.movt(2);
    emit_record(a, names, "CPU_SHAR_VAL", 1);
    emit_record(a, names, "CPU_SHAR_T", 2);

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
    emit_record(a, names, "CPU_GBR_BYTEOPS", 0);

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
        emit_record(a, names, &format!("{label}_QRAW"), 2);
        emit_record(a, names, &format!("{label}_RRAW"), 1);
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
    emit_record(a, names, "LCD_REG_READ_0123", 3);
    a.mov_imm(3, 0);
    for reg in [4i8, 5, 6, 8] {
        a.shll8(3);
        a.mov_imm(0, reg);
        a.mov_b_store(0, 6);
        a.mov_b_load(7, 0);
        a.extu_b(0, 0);
        a.or_reg(0, 3);
    }
    emit_record(a, names, "LCD_REG_READ_4568", 3);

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
    emit_lcd_set(a, 1, 0, 0);
    a.mov_imm(0, 0x77);
    a.mov_b_store(0, 7);
    a.mov_imm(0, 0x88u8 as i8);
    a.mov_b_store(0, 7);
    // Write 6 bytes starting at row 0, col 15
    emit_lcd_set(a, 1, 0, 15);
    for b in [0xA1u8, 0xB2, 0xC3, 0xD4, 0xE5, 0xF6] {
        a.mov_imm(0, b as i8);
        a.mov_b_store(0, 7);
    }
    // Read back row 0 col 15, and row 0 col 0..2
    emit_lcd_set(a, 1, 0, 15);
    a.mov_b_load(7, 3);
    a.extu_b(3, 3);
    emit_lcd_set(a, 1, 0, 0);
    for _ in 0..2 {
        a.shll8(3);
        a.mov_b_load(7, 0);
        a.extu_b(0, 0);
        a.or_reg(0, 3);
    }
    emit_record(a, names, "LCD_COL_WRAP_15_0_1", 3);

    // Test row-increment wrap (R1=3): write 4 bytes at row 62, col 0 -> rows 62, 63, 0, 1
    emit_lcd_set(a, 3, 62, 0);
    for b in [0x11u8, 0x22, 0x33, 0x44] {
        a.mov_imm(0, b as i8);
        a.mov_b_store(0, 7);
    }
    emit_lcd_set(a, 3, 62, 0);
    a.mov_imm(3, 0);
    for _ in 0..4 {
        a.shll8(3);
        a.mov_b_load(7, 0);
        a.extu_b(0, 0);
        a.or_reg(0, 3);
    }
    emit_record(a, names, "LCD_ROW_INC_WRAP", 3);

    // Test row-decrement wrap (R1=2): write 4 bytes at row 1, col 1 -> rows 1, 0, 63, 62
    emit_lcd_set(a, 2, 1, 1);
    for b in [0x55u8, 0x66, 0x77, 0x88] {
        a.mov_imm(0, b as i8);
        a.mov_b_store(0, 7);
    }
    emit_lcd_set(a, 2, 1, 1);
    a.mov_imm(3, 0);
    for _ in 0..4 {
        a.shll8(3);
        a.mov_b_load(7, 0);
        a.extu_b(0, 0);
        a.or_reg(0, 3);
    }
    emit_record(a, names, "LCD_ROW_DEC_WRAP", 3);

    // Restore standard Casio OS LCD R1=1 (col inc)
    a.mov_imm(0, 1);
    a.mov_b_store(0, 6);
    a.mov_imm(0, 1);
    a.mov_b_store(0, 7);
}
