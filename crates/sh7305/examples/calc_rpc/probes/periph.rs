//! Live hardware probe suites for CMT, GPIO, WDT, SCIF, LCD, Cache, and DMAC peripherals.

use crate::asm::Asm;

use super::{emit_probe_rec, emit_wait_r64_probe};

pub(crate) fn build_probe_cmt_gpio_wdt_scif() -> (Vec<u8>, Vec<String>) {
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
    a.flush_lits();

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
    a.flush_lits();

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
    a.flush_lits();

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

/// Safe P2 O-Cache / I-Cache / CCR / `0xF400` array silicon probe.
pub(crate) fn build_probe_cache() -> (Vec<u8>, Vec<String>) {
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
    a.flush_lits();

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
        a.and_imm_r0(1);
        a.cmp_eq_imm(0);
        a.bt(&l_next);
        // Matched valid way! r0 = meta & 3, r14 = raw meta
        a.mov_reg(10, 14);
        a.mov_reg(10, 0);
        a.and_imm_r0(3);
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
    a.flush_lits();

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
    a.and_imm_r0(3);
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
    a.flush_lits();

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
    a.flush_lits();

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
    a.flush_lits();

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
pub(crate) fn build_probe_wdt_scif_lcd() -> (Vec<u8>, Vec<String>) {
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
        a.flush_lits();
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
    a.flush_lits();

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
    a.flush_lits();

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
    a.flush_lits();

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
    a.flush_lits();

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
    a.flush_lits();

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

/// Probes SH7305 DMAC (0xFE00_8000), SDHI clock-gating (0xA4CF), ADC conversion (0xA461),
/// and PMU (0xA44C) live against physical silicon. Restores all modified registers cleanly.
pub(crate) fn build_probe_dmac_periph() -> (Vec<u8>, Vec<String>) {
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
    a.flush_lits();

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
    a.flush_lits();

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
    a.flush_lits();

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
    a.flush_lits();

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
