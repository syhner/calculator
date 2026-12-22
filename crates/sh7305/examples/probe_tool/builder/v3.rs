//! Probe v3 sections (11..15): live IRQs & SLEEP, CMT5 dividers, QACR0/DMAC0, live UTLB, subtle CPU edge cases.

use crate::asm::Asm;
use crate::g1a::G1A_CODE_VADDR;

use super::{
    OFF_DMA_BUF, OFF_EXC_OUT, OFF_SCRATCH, OFF_VBR_BASE, emit_exc_prep, emit_pretouch_code_pages,
    emit_record, emit_wait_r64,
};

pub(super) fn emit_sections(a: &mut Asm, names: &mut Vec<String>) {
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
        let mut h = Asm::new_auto_flush();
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
        h.mov_w_store_disp_r0(2, 8); // TCR0 (base+0x10) = 0 -> clears UNF & UNIE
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
        h.mov_b_store_disp_r0(2, 12); // ETMU0 TCR = 0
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
        let mut bytes = h.finish(G1A_CODE_VADDR);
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

    emit_pretouch_code_pages(a);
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
    emit_irq_clear(a);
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
    emit_wait_r64(a, 1); // underflows while IMASK=14 -> must stay blocked!
    a.mov_l_load_disp(9, 1, 0);
    emit_record(a, names, "IRQ_TMU0_BLOCKED_HITS", 0); // expect 0
    // Drop IMASK from 14 -> 13 (0xD0): pending TMU0 prio 14 MUST fire immediately!
    a.stc_sr(0);
    a.mov_l_lit(1, !0x0000_00F0u32);
    a.and_reg(1, 0);
    a.or_imm_r0(0xD0);
    a.ldc_sr(0);
    a.nop();
    a.nop();
    a.mov_l_load_disp(9, 0, 0);
    emit_record(a, names, "IRQ_TMU0_INTEVT", 0); // expect 0x400
    a.mov_l_load_disp(9, 1, 0);
    emit_record(a, names, "IRQ_TMU0_HITS", 0); // expect 1

    // 11.2: SLEEP wakeup with SR.BL=1 (IRQ wakes SLEEP, defers vectoring until BL=0!)
    emit_irq_clear(a);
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
    emit_record(a, names, "IRQ_SLEEP_BL1_BEFORE", 0); // expect 0
    // Clear SR.BL = 0 -> deferred IRQ MUST vector immediately!
    a.stc_sr(0);
    a.mov_l_lit(1, !0x1000_0000u32);
    a.and_reg(1, 0);
    a.ldc_sr(0);
    a.nop();
    a.nop();
    a.mov_l_load_disp(9, 1, 0);
    emit_record(a, names, "IRQ_SLEEP_BL1_AFTER", 0); // expect 1
    a.mov_l_load_disp(9, 0, 0);
    emit_record(a, names, "IRQ_SLEEP_BL1_INTEVT", 0); // expect 0x400
    // Stop TMU0 cleanly
    a.mov_l_lit(4, 0xA449_0004);
    a.mov_b_load(4, 0);
    a.and_imm_r0(0xFE);
    a.mov_b_store(0, 4);

    // 11.3: RTC Periodic IRQ (PES=1 -> 1/256s, INTEVT=0xAA0)
    emit_irq_clear(a);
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
    emit_wait_r64(a, 2); // 1/64s = 4 periodic ticks -> guaranteed fire!
    a.mov_l_load_disp(9, 0, 0);
    emit_record(a, names, "IRQ_RTC_PRI_INTEVT", 0); // expect 0xAA0
    a.mov_l_load_disp(9, 1, 0);
    emit_record(a, names, "IRQ_RTC_PRI_HITS", 0); // expect 1

    // 11.4: ETMU0 Underflow IRQ (INTEVT=0x9E0)
    emit_irq_clear(a);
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
    emit_wait_r64(a, 2);
    a.mov_imm(0, 0);
    a.mov_b_store(0, 5); // ensure stopped
    a.mov_b_store(0, 4);
    a.mov_l_load_disp(9, 0, 0);
    emit_record(a, names, "IRQ_ETMU0_INTEVT", 0); // expect 0x9E0
    a.mov_l_load_disp(9, 1, 0);
    emit_record(a, names, "IRQ_ETMU0_HITS", 0); // expect 1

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
        emit_record(a, names, label, 1);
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
    emit_wait_r64(a, 2);
    a.mov_l_lit(6, 0xA415_0030);
    a.mov_l_load(6, 0);
    a.mov_l_lit(1, !(1u32 << 14));
    a.and_reg(1, 0);
    a.mov_l_store(0, 6); // ungate CMT so we can read CMCNT5 cleanly
    a.mov_imm(0, 0);
    a.mov_w_store(0, 4);
    a.mov_l_load_disp(5, 1, 1);
    emit_record(a, names, "MSTPCR0_STOP_CMT5_DELTA", 1);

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
    emit_wait_r64(a, 2);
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
    emit_record(a, names, "MSTPCR0_STOP_TMU0_DELTA", 0);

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
    emit_record(a, names, "CCN_QACR0_READBACK", 0);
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
    emit_record(a, names, "DMAC0_DME0_CHCR", 0);
    a.mov_l_load(8, 0);
    emit_record(a, names, "DMAC0_DME0_DST0", 0);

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
    emit_dmac_wait(a);
    a.mov_l_load(5, 0);
    a.sub_reg(6, 0);
    emit_record(a, names, "DMAC0_FILL_SAR_DELTA", 0); // expect 0
    a.mov_l_load(8, 0);
    emit_record(a, names, "DMAC0_FILL_DST0", 0);
    a.mov_l_load_disp(8, 3, 0);
    emit_record(a, names, "DMAC0_FILL_DST3", 0);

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
    emit_dmac_wait(a);
    a.mov_l_load(5, 0);
    a.sub_reg(6, 0); // expect -4 (0xFFFF_FFFC)
    emit_record(a, names, "DMAC0_DEC_SAR_DELTA", 0);
    a.mov_l_load(8, 0);
    emit_record(a, names, "DMAC0_DEC_DST0", 0);
    a.mov_l_load_disp(8, 3, 0);
    emit_record(a, names, "DMAC0_DEC_DST3", 0);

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
    emit_dmac_wait(a);
    a.mov_l_load_disp(5, 3, 0);
    emit_record(a, names, "DMAC0_BURST16_CHCR", 0);
    a.mov_l_load(8, 0);
    emit_record(a, names, "DMAC0_BURST16_DST0", 0);
    a.mov_l_load_disp(8, 3, 0);
    emit_record(a, names, "DMAC0_BURST16_DST3", 0);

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
    emit_dmac_wait(a);
    a.mov_l_load_disp(5, 3, 0);
    emit_record(a, names, "DMAC0_BURST32_CHCR", 0);
    a.mov_l_load(8, 0);
    emit_record(a, names, "DMAC0_BURST32_DST0", 0);
    a.mov_l_load_disp(8, 7, 0);
    emit_record(a, names, "DMAC0_BURST32_DST7", 0);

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

    emit_pretouch_code_pages(a);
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
    emit_record(a, names, "UTLB_FOUND_FREE_LT64", 2); // non-zero means found!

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
    emit_record(a, names, "UTLB_LDTLB_READ", 0);

    // 14.3: Write to clean (D=0) page -> must raise Initial Page Write (EXPEVT = 0x080)
    emit_exc_prep(a, "utlb_ipw_resume");
    a.mov_l_lit(0, 0x5566_7788);
    a.mov_l_store(0, 7);
    a.label("utlb_ipw_resume");
    a.mov_l_load_disp(9, 0, 0);
    emit_record(a, names, "UTLB_INIT_WRITE_EXPEVT", 0); // expect 0x080
    a.mov_l_load_disp(9, 2, 0);
    a.cmp_eq(7, 0);
    a.movt(0);
    emit_record(a, names, "UTLB_INIT_WRITE_TEA_OK", 0); // expect 1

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
    emit_record(a, names, "UTLB_DIRTY_WRITE_VAL", 0); // expect 0x5566_7788

    // 14.5: Purge entry via associative write (V=0), read again -> must raise TLB Miss (EXPEVT=0x040)
    a.mov_l_lit(4, 0xF600_0080);
    a.mov_l_lit(0, 0x0071_0000); // V=0, D=0
    a.or_reg(6, 0);
    a.mov_l_store(0, 4);
    for _ in 0..4 {
        a.nop();
    }
    emit_exc_prep(a, "utlb_miss_resume");
    a.mov_l_load(7, 0);
    a.label("utlb_miss_resume");
    a.mov_l_load_disp(9, 0, 0);
    emit_record(a, names, "UTLB_PURGE_MISS_EXPEVT", 0); // expect 0x040

    // ---- Section 15: Subtle SH-4A / SH4AL-DSP CPU Edge Cases ----
    // 15.1: Implemented SR bitmask (MD=1, RB=0, BL=0, all other bits written 1 -> read back!)
    a.stc_sr(6);
    a.mov_l_lit(0, 0x4FFF_FFF3);
    a.ldc_sr(0);
    a.stc_sr(1);
    a.ldc_sr(6); // restore SR immediately
    emit_record(a, names, "CPU_SR_VALID_MASK", 1);

    // 15.2: MOV.L r6, @-r6 (same register n==m: does hardware write old_r6 or old_r6-4?)
    a.mov_l_lit(6, OFF_SCRATCH + 16);
    a.add_reg(14, 6);
    a.mov_l_lit(0, 0x2000_0000);
    a.or_reg(0, 6); // r6 = p2_scratch + 16
    a.mov_reg(6, 7); // r7 = old_r6
    a.mov_l_push(6, 6); // MOV.L r6, @-r6
    a.mov_l_load(6, 0); // value written to [old_r6 - 4]
    a.sub_reg(7, 0); // 0 if original r6 written, 0xFFFF_FFFC if r6-4 written!
    emit_record(a, names, "CPU_MOVL_PUSH_SELF_DIFF", 0);

    // 15.3: MOV.L @r6+, r6 (same register n==m: loaded value must win!)
    a.mov_l_lit(0, 0x1357_9BDF);
    a.mov_l_store(0, 6);
    a.mov_l_load_postinc(6, 6); // MOV.L @r6+, r6
    emit_record(a, names, "CPU_MOVL_POP_SELF_VAL", 6);

    // 15.4: Unaligned MOV.L r0, @-r7 -> r7 must NOT be modified on address error!
    a.mov_l_lit(6, OFF_SCRATCH);
    a.add_reg(14, 6);
    a.mov_l_lit(0, 0x2000_0000);
    a.or_reg(0, 6); // r6 = p2_scratch (4B aligned)
    a.mov_reg(6, 7);
    a.add_imm(7, 5); // r7 = p2_scratch + 5 (unaligned!)
    emit_exc_prep(a, "unalign_push_resume");
    a.mov_l_push(0, 7); // faults with EXPEVT=0x100
    a.label("unalign_push_resume");
    a.mov_reg(7, 0);
    a.sub_reg(6, 0); // expect 5 (not 1!)
    emit_record(a, names, "CPU_UNALIGN_PUSH_R7_OFF", 0);

    // 15.5: Unaligned MOV.L @r7+, r0 -> r7 must NOT be modified on address error!
    a.mov_reg(6, 7);
    a.add_imm(7, 1); // r7 = p2_scratch + 1
    emit_exc_prep(a, "unalign_pop_resume");
    a.mov_l_load_postinc(7, 0); // faults with EXPEVT=0x0E0
    a.label("unalign_pop_resume");
    a.mov_reg(7, 0);
    a.sub_reg(6, 0); // expect 1 (not 5!)
    emit_record(a, names, "CPU_UNALIGN_POP_R7_OFF", 0);

    // 15.6: MOVLI.L -> TRAPA #0x42 -> MOVCO.L (exception/RTE must clear LL reservation!)
    a.mov_l_lit(0, 0x2244_6688);
    a.mov_l_store(0, 6);
    a.movli_l(6);
    emit_exc_prep(a, "llsc_trapa_resume");
    a.trapa(0x42);
    a.label("llsc_trapa_resume");
    a.mov_l_lit(0, 0x9999_9999);
    a.movco_l(6);
    a.movt(1);
    emit_record(a, names, "CPU_LLSC_TRAPA_T", 1); // expect 0
    a.mov_l_load(6, 0);
    emit_record(a, names, "CPU_LLSC_TRAPA_MEM", 0); // expect 0x2244_6688

    // 15.7: Probe whether STS TBR, r0 (0x004A) and 0xF000 execute or trap as illegal (0x180)
    emit_exc_prep(a, "sts_tbr_resume");
    a.emit(0x004A); // STS TBR, r0
    a.label("sts_tbr_resume");
    a.mov_l_load_disp(9, 0, 0);
    emit_record(a, names, "CPU_STS_TBR_EXPEVT", 0);

    emit_exc_prep(a, "op_f000_resume");
    a.emit(0xF000); // FPU / DSP opcode
    a.label("op_f000_resume");
    a.mov_l_load_disp(9, 0, 0);
    emit_record(a, names, "CPU_OP_F000_EXPEVT", 0);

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
}
