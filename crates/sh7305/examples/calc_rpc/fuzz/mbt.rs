//! Silicon-backed stateful MBT fuzzers (DMAC, O-Cache+MMU, CPU control-flow).

use std::process;

use crate::asm::Asm;
use crate::protocol::*;
use crate::usb_client::UsbRpcClient;

use super::{Rng, exec_in_emu};

// ---------------------------------------------------------------------------
// Silicon-Backed Stateful MBT Fuzzers (DMAC, O-Cache+MMU, CPU Control-Flow)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum SilDmacOp {
    SetGated(bool),
    WriteDmaor {
        dme: bool,
    },
    ConfigArm {
        from_xram: bool,
        src_off: u16,
        dst_off: u16,
        count: u8,
        ts: u8, // 0=1B, 1=2B, 2=4B, 3=16B, 4=32B
        sm: u8, // 0=fixed, 1=inc, 2=dec
        dm: u8, // 0=fixed, 1=inc, 2=dec
        de: bool,
    },
    ReadChcr,
    ClearChcr,
}

#[derive(Clone, Debug)]
struct SilDmacCase {
    ops: Vec<SilDmacOp>,
}

fn gen_sil_dmac_case(rng: &mut Rng) -> SilDmacCase {
    let mut ops = Vec::with_capacity(8);
    // Start with an explicit DMAOR choice so sequences explore both DME=0->1 and immediate firing
    ops.push(SilDmacOp::WriteDmaor {
        dme: rng.next_usize(2) == 1,
    });
    for _ in 0..7 {
        let op = match rng.next_usize(10) {
            0 => SilDmacOp::SetGated(rng.next_usize(3) == 0),
            1..=2 => SilDmacOp::WriteDmaor {
                dme: rng.next_usize(3) != 0,
            },
            3..=6 => {
                let ts = rng.next_usize(5) as u8;
                let align: u16 = match ts {
                    0 => 1,
                    1 => 2,
                    2 => 4,
                    3 => 16,
                    _ => 32,
                };
                // Keep src in 0x140..0x1C0 (safe for 32B dec×2 inside 0x100..0x200)
                // and dst in 0x240..0x2C0 (inside 0x200..0x300)
                let src_off = 0x140 + ((rng.next_usize(4) as u16) * align).min(0x40);
                let dst_off = 0x240 + ((rng.next_usize(4) as u16) * align).min(0x40);
                let count = if ts >= 3 {
                    1 + (rng.next_usize(2) as u8)
                } else {
                    1 + (rng.next_usize(4) as u8)
                };
                SilDmacOp::ConfigArm {
                    from_xram: rng.next_usize(3) == 0,
                    src_off,
                    dst_off,
                    count,
                    ts,
                    sm: rng.next_usize(3) as u8,
                    dm: rng.next_usize(3) as u8,
                    de: rng.next_usize(4) != 0,
                }
            }
            7..=8 => SilDmacOp::ReadChcr,
            _ => SilDmacOp::ClearChcr,
        };
        ops.push(op);
    }
    SilDmacCase { ops }
}

fn build_sil_dmac_batch(cases: &[SilDmacCase]) -> Vec<u8> {
    let mut a = Asm::new();
    a.sts_l_pr_push(15);
    for r in 8..=14 {
        a.mov_l_push(r, 15);
    }

    // r14 = P2 out_buf, r10 = P2 scratch_buf, r9 = phys(scratch_buf)
    a.mov_l_lit(0, 0x2000_0000);
    a.mov_reg(4, 14);
    a.or_reg(0, 14);
    a.mov_reg(6, 10);
    a.or_reg(0, 10);
    a.mov_l_lit(0, 0x1FFF_FFFF);
    a.mov_reg(10, 9);
    a.and_reg(0, 9);

    // Save MSTPCR0 (r8) and un-gate DMAC (clear bit 21)
    a.mov_l_lit(1, 0xA415_0030);
    a.mov_l_load(1, 8);
    a.mov_l_lit(0, !0x0020_0000u32);
    a.and_reg(8, 0);
    a.mov_l_store(0, 1);

    // Save DMAOR + CH0 regs at scratch+0x00..0x14, and XRAM[0..0x100] at scratch+0x400..0x500
    a.mov_l_lit(1, 0xFE00_8060);
    a.mov_w_load(1, 0);
    a.extu_w(0, 0);
    a.mov_l_store_disp(0, 10, 0);
    a.mov_l_lit(1, 0xFE00_8020);
    for i in 0..4u16 {
        a.mov_l_load_disp(1, i, 0);
        a.mov_l_store_disp(0, 10, 1 + i);
    }
    a.mov_l_lit(2, 0xE500_7000);
    a.mov_l_lit(3, 0x400);
    a.add_reg(10, 3);
    a.mov_imm(5, 64);
    a.label("save_xram");
    a.mov_l_load_postinc(2, 0);
    a.mov_l_store(0, 3);
    a.add_imm(3, 4);
    a.dt(5);
    a.bf("save_xram");
    a.flush_lits();

    // Seed XRAM[0x00..0x100] with deterministic pattern
    a.mov_l_lit(2, 0xE500_7000);
    a.mov_l_lit(3, 0xA500_0001);
    a.mov_l_lit(5, 0x0102_0304);
    a.mov_imm(11, 64);
    a.label("seed_xram");
    a.mov_l_store(3, 2);
    a.add_reg(5, 3);
    a.add_imm(2, 4);
    a.dt(11);
    a.bf("seed_xram");
    a.flush_lits();

    // r11 = CH0 base (0xFE00_8020), r12 = DMAOR (0xFE00_8060), r13 = MSTPCR0 (0xA415_0030)
    a.mov_l_lit(11, 0xFE00_8020);
    a.mov_l_lit(12, 0xFE00_8060);
    a.mov_l_lit(13, 0xA415_0030);
    a.flush_lits();

    for case in cases {
        // Reset DMAC state cleanly before each case (ungate + read-back barrier, read CHCR0 & DMAOR so TE/AE clear, zero CHCR0 & DMAOR)
        a.mov_l_lit(0, !0x0020_0000u32);
        a.and_reg(8, 0);
        a.mov_l_store(0, 13);
        a.mov_l_load(13, 0); // SH-4A MSTPCR0 read-back barrier before touching DMAC
        a.mov_l_load_disp(11, 3, 0);
        a.mov_w_load(12, 0);
        a.mov_imm(0, 0);
        a.mov_l_store_disp(0, 11, 3);
        a.mov_w_store(0, 12);

        // Seed src (scratch+0x100..0x200) and zero dst (scratch+0x200..0x300)
        a.mov_l_lit(2, 0x100);
        a.add_reg(10, 2);
        a.mov_l_lit(3, 0x1122_3344);
        a.mov_l_lit(5, 0x0305_0709);
        a.mov_imm(7, 64);
        let lp_src = a.uid("dmac_src");
        a.label(&lp_src);
        a.mov_l_store(3, 2);
        a.add_reg(5, 3);
        a.add_imm(2, 4);
        a.dt(7);
        a.bf(&lp_src);

        a.mov_l_lit(2, 0x200);
        a.add_reg(10, 2);
        a.mov_imm(0, 0);
        a.mov_imm(7, 64);
        let lp_dst = a.uid("dmac_dst");
        a.label(&lp_dst);
        a.mov_l_store(0, 2);
        a.add_imm(2, 4);
        a.dt(7);
        a.bf(&lp_dst);
        a.flush_lits();

        for op in &case.ops {
            match *op {
                SilDmacOp::SetGated(g) => {
                    if g {
                        a.mov_l_lit(0, 0x0020_0000);
                        a.or_reg(8, 0);
                    } else {
                        a.mov_l_lit(0, !0x0020_0000u32);
                        a.and_reg(8, 0);
                    }
                    a.mov_l_store(0, 13);
                    a.mov_l_load(13, 0); // SH-4A MSTPCR0 read-back barrier
                }
                SilDmacOp::WriteDmaor { dme } => {
                    a.mov_imm(0, if dme { 1 } else { 0 });
                    a.mov_w_store(0, 12);
                    if dme {
                        a.mov_imm(0, 48);
                        let w = a.uid("dw");
                        a.label(&w);
                        a.dt(0);
                        a.bf(&w);
                    }
                }
                SilDmacOp::ConfigArm {
                    from_xram,
                    src_off,
                    dst_off,
                    count,
                    ts,
                    sm,
                    dm,
                    de,
                } => {
                    if from_xram {
                        a.mov_l_lit(0, 0xE500_7000 + ((src_off - 0x100) as u32));
                    } else {
                        a.mov_l_lit(0, src_off as u32);
                        a.add_reg(9, 0);
                    }
                    a.mov_l_store_disp(0, 11, 0); // SAR0
                    a.mov_l_lit(0, dst_off as u32);
                    a.add_reg(9, 0);
                    a.mov_l_store_disp(0, 11, 1); // DAR0
                    a.mov_imm(0, count as i8);
                    a.mov_l_store_disp(0, 11, 2); // TCR0
                    let chcr = ((dm as u32) << 14)
                        | ((sm as u32) << 12)
                        | (4 << 8)
                        | ((((ts >> 2) & 1) as u32) << 20)
                        | (((ts & 3) as u32) << 3)
                        | if de { 1 } else { 0 };
                    a.mov_l_lit(0, chcr);
                    a.mov_l_store_disp(0, 11, 3); // CHCR0
                    if de {
                        a.mov_imm(0, 48);
                        let w = a.uid("dw");
                        a.label(&w);
                        a.dt(0);
                        a.bf(&w);
                    }
                }
                SilDmacOp::ReadChcr => {
                    a.mov_l_load_disp(11, 3, 0);
                }
                SilDmacOp::ClearChcr => {
                    a.mov_imm(0, 0);
                    a.mov_l_store_disp(0, 11, 3);
                }
            }
            a.flush_lits();
        }

        // Record 8 words: [CHCR0 & 3, TCR0, SAR0_rel, DAR0_rel, dst_hash, dst[0x240], dst[0x260], dst[0x280]]
        // Un-gate first only AFTER reading live CHCR0/TCR0? Actually record live gated/ungated CHCR0 & TCR0 first!
        a.mov_l_load_disp(11, 3, 0);
        a.mov_imm(5, 3);
        a.and_reg(5, 0);
        a.mov_l_store_disp(0, 14, 0);

        a.mov_l_load_disp(11, 2, 0);
        a.mov_l_store_disp(0, 14, 1);

        // Compute FNV-1a-like hash over all 64 words of dst (scratch+0x200..0x300)
        a.mov_l_lit(2, 0x200);
        a.add_reg(10, 2);
        a.mov_l_lit(3, 0x811C_9DC5);
        a.mov_imm(7, 64);
        let lp_h = a.uid("dh");
        a.label(&lp_h);
        a.mov_l_load_postinc(2, 0);
        a.emit(0x230A); // xor r0, r3
        a.add_imm(3, 17);
        a.emit(0x4304); // rotl r3 (rotate, not shift, so all 64 words contribute!)
        a.dt(7);
        a.bf(&lp_h);
        a.mov_l_store_disp(3, 14, 2);

        // Also store DMAOR & dst words at 0x240, 0x250, 0x260, 0x270
        a.mov_w_load(12, 0);
        a.extu_w(0, 0);
        a.mov_l_store_disp(0, 14, 3);
        a.mov_l_lit(2, 0x240);
        a.add_reg(10, 2);
        for w in 0..4u16 {
            a.mov_l_load_disp(2, w * 4, 0);
            a.mov_l_store_disp(0, 14, 4 + w);
        }
        a.add_imm(14, 32);
        a.flush_lits();
    }

    // Restore XRAM, DMAC CH0, DMAOR, MSTPCR0 cleanly
    a.mov_l_lit(0, !0x0020_0000u32);
    a.and_reg(8, 0);
    a.mov_l_store(0, 13);
    a.mov_l_load_disp(11, 3, 0);
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 11, 3);
    for i in 0..4u16 {
        a.mov_l_load_disp(10, 1 + i, 0);
        a.mov_l_store_disp(0, 11, i);
    }
    a.mov_l_load_disp(10, 0, 0);
    a.mov_w_store(0, 12);
    a.mov_l_store(8, 13);

    a.mov_l_lit(2, 0xE500_7000);
    a.mov_l_lit(3, 0x400);
    a.add_reg(10, 3);
    a.mov_imm(5, 64);
    a.label("rest_xram");
    a.mov_l_load_postinc(3, 0);
    a.mov_l_store(0, 2);
    a.add_imm(2, 4);
    a.dt(5);
    a.bf("rest_xram");

    for r in (8..=14).rev() {
        a.mov_l_load_postinc(15, r);
    }
    a.lds_l_pr_pop(15);
    a.mov_imm(0, 0);
    a.rts();
    a.nop();
    a.finish(0)
}

pub(crate) fn run_fuzz_dmac(batches: usize, seed: u64, emu_only: bool) {
    const CASES_PER_BATCH: usize = 8;
    let mut rng = Rng::new(seed);
    let mut client = if emu_only {
        None
    } else {
        Some(UsbRpcClient::open().unwrap_or_else(|e| {
            eprintln!("USB Error: {e}");
            process::exit(1);
        }))
    };

    let mut total_cases = 0usize;
    let mut total_diffs = 0usize;
    const WORD_NAMES: [&str; 8] = [
        "CHCR_TEDE",
        "TCR0",
        "DST_HASH",
        "DMAOR",
        "DST_240",
        "DST_250",
        "DST_260",
        "DST_270",
    ];

    for b in 0..batches {
        let cases: Vec<SilDmacCase> = (0..CASES_PER_BATCH)
            .map(|_| gen_sil_dmac_case(&mut rng))
            .collect();
        let code = build_sil_dmac_batch(&cases);
        assert!(
            code.len() as u32 <= MAX_PAYLOAD - 16,
            "DMAC batch code {} > MAX_PAYLOAD",
            code.len()
        );
        let out_len = (CASES_PER_BATCH * 8 * 4) as u32;
        let (emu_out, emu_fault) =
            exec_in_emu(EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED, out_len, &code);
        assert!(
            emu_fault.is_none(),
            "DMAC fuzz batch {b} faulted in emulator: {emu_fault:X?}"
        );
        total_cases += cases.len();

        if let Some(c) = &mut client {
            let resp = c
                .exec(EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED, out_len, &code)
                .unwrap_or_else(|e| panic!("USB EXEC DMAC batch {b} failed: {e}"));
            if resp.status == STATUS_EXEC_EXCEPTION {
                let expevt = u32::from_be_bytes(resp.payload[0..4].try_into().unwrap());
                let tea = u32::from_be_bytes(resp.payload[4..8].try_into().unwrap());
                let spc = u32::from_be_bytes(resp.payload[8..12].try_into().unwrap());
                panic!(
                    "DMAC fuzz batch {b} SILICON EXCEPTION: EXPEVT=0x{expevt:X} TEA=0x{tea:08X} SPC=0x{spc:08X}"
                );
            }
            assert_eq!(resp.status, STATUS_OK);
            let real_out: Vec<u32> = resp
                .payload
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&ch| u32::from_be_bytes(ch))
                .collect();

            for (ci, case) in cases.iter().enumerate() {
                let base = ci * 8;
                if (0..8).any(|w| real_out[base + w] != emu_out[base + w]) {
                    total_diffs += 1;
                    if total_diffs <= 10 {
                        println!("DMAC DIFF batch={b} case={ci} ops={:?}", case.ops);
                        for w in 0..8 {
                            if real_out[base + w] != emu_out[base + w] {
                                println!(
                                    "    {:<10} real=0x{:08X}  emu=0x{:08X}",
                                    WORD_NAMES[w],
                                    real_out[base + w],
                                    emu_out[base + w]
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    println!(
        "DMAC stateful fuzz summary: {batches} batches, {total_cases} cases, {total_diffs} diffs"
    );
}

// ---- Silicon-Backed O-Cache + MMU (P0 Copy-Back / Write-Through, P1, P2) Fuzzer ----

#[derive(Clone, Copy, Debug)]
enum SilCacheSpace {
    P0,
    P1,
    P2,
}

#[derive(Clone, Debug)]
enum SilCacheOp {
    Write32 {
        space: SilCacheSpace,
        line: u8,
        word: u8,
        val: u32,
    },
    Write8 {
        space: SilCacheSpace,
        line: u8,
        byte: u8,
        val: u8,
    },
    Read32 {
        space: SilCacheSpace,
        line: u8,
        word: u8,
    },
    Ocbi {
        space: SilCacheSpace,
        line: u8,
    },
    Ocbp {
        space: SilCacheSpace,
        line: u8,
    },
    Ocbwb {
        space: SilCacheSpace,
        line: u8,
    },
}

#[derive(Clone, Debug)]
struct SilCacheCase {
    p0_wt: bool, // PTEL.WT for UTLB[62] mapping
    ops: Vec<SilCacheOp>,
}

fn gen_sil_cache_case(rng: &mut Rng) -> SilCacheCase {
    let p0_wt = rng.next_usize(2) == 1;
    let mut ops = Vec::with_capacity(12);
    for _ in 0..12 {
        let space = match rng.next_usize(3) {
            0 => SilCacheSpace::P0,
            1 => SilCacheSpace::P1,
            _ => SilCacheSpace::P2,
        };
        let line = rng.next_usize(4) as u8;
        let op = match rng.next_usize(10) {
            0..=2 => SilCacheOp::Write32 {
                space,
                line,
                word: rng.next_usize(4) as u8,
                val: rng.next_u32(),
            },
            3..=4 => SilCacheOp::Write8 {
                space,
                line,
                byte: rng.next_usize(16) as u8,
                val: rng.next_u32() as u8,
            },
            5..=6 => SilCacheOp::Read32 {
                space,
                line,
                word: rng.next_usize(4) as u8,
            },
            7 => SilCacheOp::Ocbi { space, line },
            8 => SilCacheOp::Ocbp { space, line },
            _ => SilCacheOp::Ocbwb { space, line },
        };
        ops.push(op);
    }
    SilCacheCase { p0_wt, ops }
}

fn build_sil_cache_batch(cases: &[SilCacheCase]) -> Vec<u8> {
    let mut a = Asm::new();
    a.sts_l_pr_push(15);
    for r in 8..=14 {
        a.mov_l_push(r, 15);
    }

    // r14 = P2 out_buf, r10 = P2 scratch_buf, r11 = CCN base (0xFF00_0000)
    a.mov_l_lit(0, 0x2000_0000);
    a.mov_reg(4, 14);
    a.or_reg(0, 14);
    a.mov_reg(6, 10);
    a.or_reg(0, 10);
    a.mov_l_lit(11, 0xFF00_0000);

    // Save PTEH, PTEL, MMUCR, UTLB[62] addr/data at scratch+0x00..0x14
    a.mov_l_load_disp(11, 0, 0);
    a.mov_l_store_disp(0, 10, 0); // PTEH
    a.mov_l_load_disp(11, 1, 0);
    a.mov_l_store_disp(0, 10, 1); // PTEL
    a.mov_l_load_disp(11, 4, 0);
    a.mov_l_store_disp(0, 10, 2); // MMUCR
    a.mov_l_lit(1, 0xF600_3E00);
    a.mov_l_load(1, 0);
    a.mov_l_store_disp(0, 10, 3); // UTLB[62] addr
    a.mov_l_lit(1, 0xF700_3E00);
    a.mov_l_load(1, 0);
    a.mov_l_store_disp(0, 10, 4); // UTLB[62] data

    // Choose a 128B-aligned block inside scratch+0x200..0x700 that does NOT cross a 4KiB page boundary:
    // r8 = P2 block base (128B aligned), r9 = P1 block base, r12 = P0 vaddr (0x0200_0000 | (r8 & 0xFFF))
    a.mov_l_lit(8, 0x300);
    a.add_reg(10, 8);
    a.mov_l_lit(0, !0x7Fu32);
    a.and_reg(0, 8); // r8 = 128B-aligned P2 addr (never crosses 4KiB!)
    a.mov_l_lit(0, !0x2000_0000u32);
    a.mov_reg(8, 9);
    a.and_reg(0, 9); // r9 = P1 addr (0x88xx_xxxx)
    a.mov_l_lit(0, 0x0000_0FFF);
    a.mov_reg(8, 12);
    a.and_reg(0, 12);
    a.mov_l_lit(0, 0x0200_0000);
    a.or_reg(0, 12); // r12 = P0 vaddr

    // r13 = PPN = r8 & 0x1FFF_F000
    a.mov_l_lit(0, 0x1FFF_F000);
    a.mov_reg(8, 13);
    a.and_reg(0, 13);

    // Enable MMU (AT=1, SV=0), ASID=0x55
    a.mov_l_lit(0, 0x0000_0055);
    a.mov_l_store_disp(0, 11, 0); // PTEH
    a.mov_l_load_disp(11, 4, 0);
    a.mov_l_lit(1, !0x0000_0104u32);
    a.and_reg(1, 0);
    a.mov_imm(1, 1);
    a.or_reg(1, 0);
    a.mov_l_store_disp(0, 11, 4); // MMUCR.AT = 1
    // Write UTLB[62] addr: VPN=0x0200_0000, V=1, D=1, ASID=0x55
    a.mov_l_lit(1, 0xF600_3E00);
    a.mov_l_lit(0, 0x0200_0355);
    a.mov_l_store(0, 1);
    a.flush_lits();

    for case in cases {
        // Set UTLB[62] data: PPN | V=1(0x100) | SZ=1 4K(0x10) | PR=3(0x60) | C=1(0x08) | D=1(0x04) | SH=1(0x02) | WT
        let ptel_flags: u32 = if case.p0_wt { 0x017F } else { 0x017E };
        a.mov_l_lit(1, 0xF700_3E00);
        a.mov_l_lit(0, ptel_flags);
        a.or_reg(13, 0);
        a.mov_l_store(0, 1);

        // Invalidate all 4 lines in O-cache and seed RAM cleanly via P2
        for l in 0..4u32 {
            a.mov_reg(9, 1);
            if l > 0 {
                a.add_imm(1, (l * 32) as i8);
            }
            a.emit(0x0193); // ocbi @r1
        }
        a.mov_reg(8, 2);
        a.mov_l_lit(3, 0x1020_3040);
        a.mov_l_lit(5, 0x0103_0507);
        a.mov_imm(7, 32);
        let lp_seed = a.uid("cs");
        a.label(&lp_seed);
        a.mov_l_store(3, 2);
        a.add_reg(5, 3);
        a.add_imm(2, 4);
        a.dt(7);
        a.bf(&lp_seed);

        // r7 = rolling read digest
        a.mov_l_lit(7, 0x5A5A_A5A5);
        a.flush_lits();

        for op in &case.ops {
            let space_reg = |sp: SilCacheSpace| -> u16 {
                match sp {
                    SilCacheSpace::P0 => 12,
                    SilCacheSpace::P1 => 9,
                    SilCacheSpace::P2 => 8,
                }
            };
            match *op {
                SilCacheOp::Write32 {
                    space,
                    line,
                    word,
                    val,
                } => {
                    let off = (line as i8) * 32 + (word as i8) * 4;
                    a.mov_reg(space_reg(space), 1);
                    if off != 0 {
                        a.add_imm(1, off);
                    }
                    a.mov_l_lit(0, val);
                    a.mov_l_store(0, 1);
                }
                SilCacheOp::Write8 {
                    space,
                    line,
                    byte,
                    val,
                } => {
                    let off = (line as i8) * 32 + (byte as i8);
                    a.mov_reg(space_reg(space), 1);
                    if off != 0 {
                        a.add_imm(1, off);
                    }
                    a.mov_imm(0, val as i8);
                    a.mov_b_store(0, 1);
                }
                SilCacheOp::Read32 { space, line, word } => {
                    let off = (line as i8) * 32 + (word as i8) * 4;
                    a.mov_reg(space_reg(space), 1);
                    if off != 0 {
                        a.add_imm(1, off);
                    }
                    a.mov_l_load(1, 0);
                    a.emit(0x270A); // xor r0, r7
                    a.add_imm(7, 13);
                    a.shll(7);
                }
                SilCacheOp::Ocbi { space, line } => {
                    let off = (line as i8) * 32;
                    a.mov_reg(space_reg(space), 1);
                    if off != 0 {
                        a.add_imm(1, off);
                    }
                    a.emit(0x0193); // ocbi @r1
                }
                SilCacheOp::Ocbp { space, line } => {
                    let off = (line as i8) * 32;
                    a.mov_reg(space_reg(space), 1);
                    if off != 0 {
                        a.add_imm(1, off);
                    }
                    a.ocbp(1);
                }
                SilCacheOp::Ocbwb { space, line } => {
                    let off = (line as i8) * 32;
                    a.mov_reg(space_reg(space), 1);
                    if off != 0 {
                        a.add_imm(1, off);
                    }
                    a.emit(0x01B3); // ocbwb @r1
                }
            }
            a.flush_lits();
        }

        // Record 6 words:
        // [0] = rolling read digest (r7)
        // [1] = P2 RAM hash BEFORE OCBP (checks copy-back vs write-through!)
        // [2..6] = P2 RAM first word of each of the 4 lines AFTER OCBP (checks dirty writeback!)
        a.mov_l_store_disp(7, 14, 0);

        a.mov_reg(8, 2);
        a.mov_l_lit(3, 0x811C_9DC5);
        a.mov_imm(5, 32);
        let lp_pre = a.uid("cpre");
        a.label(&lp_pre);
        a.mov_l_load_postinc(2, 0);
        a.emit(0x230A); // xor r0, r3
        a.add_imm(3, 7);
        a.shll(3);
        a.dt(5);
        a.bf(&lp_pre);
        a.mov_l_store_disp(3, 14, 1);

        // OCBP all 4 lines via P1, then hash/record post-flush P2 RAM
        for l in 0..4u32 {
            a.mov_reg(9, 1);
            if l > 0 {
                a.add_imm(1, (l * 32) as i8);
            }
            a.ocbp(1);
        }
        for l in 0..4u16 {
            a.mov_l_load_disp(8, l * 8, 0);
            a.mov_l_store_disp(0, 14, 2 + l);
        }
        a.add_imm(14, 24);
        a.flush_lits();
    }

    // Restore UTLB[62], PTEH, PTEL, MMUCR cleanly
    a.mov_l_lit(1, 0xF600_3E00);
    a.mov_l_load_disp(10, 3, 0);
    a.mov_l_store(0, 1);
    a.mov_l_lit(1, 0xF700_3E00);
    a.mov_l_load_disp(10, 4, 0);
    a.mov_l_store(0, 1);
    a.mov_l_load_disp(10, 0, 0);
    a.mov_l_store_disp(0, 11, 0);
    a.mov_l_load_disp(10, 1, 0);
    a.mov_l_store_disp(0, 11, 1);
    a.mov_l_load_disp(10, 2, 0);
    a.mov_l_store_disp(0, 11, 4);

    for r in (8..=14).rev() {
        a.mov_l_load_postinc(15, r);
    }
    a.lds_l_pr_pop(15);
    a.mov_imm(0, 0);
    a.rts();
    a.nop();
    a.finish(0)
}

pub(crate) fn run_fuzz_cache(batches: usize, seed: u64, emu_only: bool) {
    const CASES_PER_BATCH: usize = 8;
    let mut rng = Rng::new(seed);
    let mut client = if emu_only {
        None
    } else {
        Some(UsbRpcClient::open().unwrap_or_else(|e| {
            eprintln!("USB Error: {e}");
            process::exit(1);
        }))
    };

    let mut total_cases = 0usize;
    let mut total_diffs = 0usize;
    const WORD_NAMES: [&str; 6] = [
        "READ_HASH",
        "PRE_P2_HASH",
        "POST_L0",
        "POST_L1",
        "POST_L2",
        "POST_L3",
    ];

    for b in 0..batches {
        let cases: Vec<SilCacheCase> = (0..CASES_PER_BATCH)
            .map(|_| gen_sil_cache_case(&mut rng))
            .collect();
        let code = build_sil_cache_batch(&cases);
        assert!(
            code.len() as u32 <= MAX_PAYLOAD - 16,
            "Cache batch code {} > MAX_PAYLOAD",
            code.len()
        );
        let out_len = (CASES_PER_BATCH * 6 * 4) as u32;
        let (emu_out, emu_fault) =
            exec_in_emu(EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED, out_len, &code);
        assert!(
            emu_fault.is_none(),
            "Cache fuzz batch {b} faulted in emulator: {emu_fault:X?}"
        );
        total_cases += cases.len();

        if let Some(c) = &mut client {
            let resp = c
                .exec(EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED, out_len, &code)
                .unwrap_or_else(|e| panic!("USB EXEC Cache batch {b} failed: {e}"));
            if resp.status == STATUS_EXEC_EXCEPTION {
                let expevt = u32::from_be_bytes(resp.payload[0..4].try_into().unwrap());
                let tea = u32::from_be_bytes(resp.payload[4..8].try_into().unwrap());
                let spc = u32::from_be_bytes(resp.payload[8..12].try_into().unwrap());
                panic!(
                    "Cache fuzz batch {b} SILICON EXCEPTION: EXPEVT=0x{expevt:X} TEA=0x{tea:08X} SPC=0x{spc:08X}"
                );
            }
            assert_eq!(resp.status, STATUS_OK);
            let real_out: Vec<u32> = resp
                .payload
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&ch| u32::from_be_bytes(ch))
                .collect();

            for (ci, case) in cases.iter().enumerate() {
                let base = ci * 6;
                if (0..6).any(|w| real_out[base + w] != emu_out[base + w]) {
                    total_diffs += 1;
                    if total_diffs <= 10 {
                        println!(
                            "CACHE DIFF batch={b} case={ci} p0_wt={} ops={:?}",
                            case.p0_wt, case.ops
                        );
                        for w in 0..6 {
                            if real_out[base + w] != emu_out[base + w] {
                                println!(
                                    "    {:<12} real=0x{:08X}  emu=0x{:08X}",
                                    WORD_NAMES[w],
                                    real_out[base + w],
                                    emu_out[base + w]
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    println!(
        "Cache stateful fuzz summary: {batches} batches, {total_cases} cases, {total_diffs} diffs"
    );
}

// ---- Silicon-Backed CPU Control-Flow / Repeat-Loop / MOVLI-MOVCO / Exception Fuzzer ----

#[derive(Clone, Debug)]
enum SilCtrlCase {
    /// Repeat loop with `count`, `pad_nops` (0..=3 after SETRC), `body_len` (1..=3).
    RepeatLoop {
        count: u8,
        pad_nops: u8,
        body_len: u8,
    },
    /// MOVLI.L followed by an intervening action (0=nop, 1=read same, 2=write other, 3=write same, 4=synco, 5=trapa, 6=bra), then MOVCO.L.
    MovliMovco { mid_kind: u8 },
    /// Delayed branch (0=BRA, 1=BSR, 2=BT/S, 3=BF/S, 4=JMP, 5=JSR) + slot op (normal or slot-illegal or unaligned fault).
    DelaySlotExc { branch_kind: u8, slot_kind: u8 },
    /// RTE delay slot (reading SR via STC SR, R2) + flipping RB.
    RteDelaySlot { flip_rb: bool, slot_fault: bool },
}

fn gen_sil_ctrl_case(rng: &mut Rng) -> SilCtrlCase {
    match rng.next_usize(4) {
        0 => SilCtrlCase::RepeatLoop {
            count: rng.next_usize(6) as u8,
            pad_nops: rng.next_usize(4) as u8,
            body_len: 1 + (rng.next_usize(3) as u8),
        },
        1 => SilCtrlCase::MovliMovco {
            mid_kind: rng.next_usize(7) as u8,
        },
        2 => SilCtrlCase::DelaySlotExc {
            branch_kind: rng.next_usize(6) as u8,
            slot_kind: rng.next_usize(7) as u8,
        },
        _ => SilCtrlCase::RteDelaySlot {
            flip_rb: rng.next_usize(2) == 1,
            slot_fault: rng.next_usize(2) == 1,
        },
    }
}

fn build_sil_ctrl_batch(cases: &[SilCtrlCase]) -> Vec<u8> {
    // Tiny P2 exception handler copied to scratch+0x100 (VBR_CTRL + 0x100):
    // Reads VBR -> r0, stores [EXPEVT, SPC, TRA, SSR] at VBR+0x04..0x14, loads RESUME_PC (VBR+0x00) & CLEAN_SR (VBR+0x14), RTE!
    let exc_handler = {
        let mut h = Asm::new();
        h.stc_vbr(0);
        h.mov_l_lit(1, 0xFF00_0024); // EXPEVT
        h.mov_l_load(1, 2);
        h.mov_l_store_disp(2, 0, 1); // [0x04] = EXPEVT
        h.stc_spc(2);
        h.mov_l_store_disp(2, 0, 2); // [0x08] = SPC
        h.mov_l_lit(1, 0xFF00_0020); // TRA
        h.mov_l_load(1, 2);
        h.mov_l_store_disp(2, 0, 3); // [0x0C] = TRA
        h.stc_ssr(2);
        h.mov_l_store_disp(2, 0, 4); // [0x10] = SSR
        h.mov_l_load_disp(0, 0, 2); // [0x00] = RESUME_PC
        h.ldc_spc(2);
        h.mov_l_load_disp(0, 5, 2); // [0x14] = CLEAN_SR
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
    a.sts_l_pr_push(15);
    for r in 8..=14 {
        a.mov_l_push(r, 15);
    }

    // r14 = P2 out_buf, r10 = P2 scratch_buf (also VBR_CTRL!), r12 = saved VBR, r13 = saved SR
    a.mov_l_lit(0, 0x2000_0000);
    a.mov_reg(4, 14);
    a.or_reg(0, 14);
    a.mov_reg(6, 10);
    a.or_reg(0, 10);
    a.stc_vbr(12);
    a.stc_sr(13);

    // r8 = CLEAN_SR (MD=1, RB=0, BL=0, IMASK=15, DSP=0)
    a.mov_l_lit(8, 0x4000_00F0);
    a.mov_l_store_disp(8, 10, 5); // [0x14] = CLEAN_SR
    a.ldc_sr(8);

    // Copy exc_handler to VBR_CTRL + 0x100
    a.mov_l_lit(1, 0x100);
    a.add_reg(10, 1);
    for &ch in exc_handler.as_chunks::<4>().0 {
        a.mov_l_lit(0, u32::from_be_bytes(ch));
        a.mov_l_store(0, 1);
        a.add_imm(1, 4);
        a.flush_lits();
    }
    // Put RTE; NOP at VBR_CTRL + 0x600 just in case
    a.mov_l_lit(1, 0x600);
    a.add_reg(10, 1);
    a.mov_l_lit(0, 0x002B_0009);
    a.mov_l_store(0, 1);
    a.ldc_vbr(10);
    a.flush_lits();

    for case in cases {
        // Clear exception record [0x04..0x14]
        a.mov_imm(0, 0);
        for slot in 1..=4u16 {
            a.mov_l_store_disp(0, 10, slot);
        }

        match *case {
            SilCtrlCase::RepeatLoop {
                count,
                pad_nops,
                body_len,
            } => {
                // Enable SR.DSP=1 for SH4AL-DSP repeat loop instructions (LDRS/LDRE/SETRC)
                // and always set a safe RESUME_PC right after the loop in case anything traps!
                a.mov_l_lit(0, 0x4000_10F0); // MD=1, DSP=1, IMASK=15
                a.ldc_sr(0);
                a.mov_imm(2, 0);
                let total_bytes = (4 + pad_nops + body_len) * 2;
                a.mov_imm(0, total_bytes as i8);
                a.bsr("ctrl_set_resume_r0");
                a.nop();
                a.mov_imm(1, count as i8); // reload AFTER ctrl_set_resume_r0 (which clobbers r1!)
                let ldrs_disp = (1 + pad_nops) as u16;
                let ldre_disp = (pad_nops + body_len - 1) as u16;
                a.emit(0x8C00 | ldrs_disp); // LDRS
                a.emit(0x8E00 | ldre_disp); // LDRE
                a.emit(0x4114); // SETRC R1
                for _ in 0..pad_nops {
                    a.nop();
                }
                for _ in 0..body_len {
                    a.add_imm(2, 1);
                }
                // Record [r2 (total adds), SR.RC|RF (sr & 0x0FFF_000C), EXPEVT, 0]
                a.mov_l_store_disp(2, 14, 0);
                a.stc_sr(0);
                a.mov_l_lit(1, 0x0FFF_000C);
                a.and_reg(1, 0);
                a.mov_l_store_disp(0, 14, 1);
                a.mov_l_load_disp(10, 1, 0);
                a.mov_l_store_disp(0, 14, 2);
                a.mov_imm(0, 0);
                a.mov_l_store_disp(0, 14, 3);
                // Clean SR (clear DSP and any leftover RF/RC if pad_nops < 2 left it armed)
                a.ldc_sr(8);
            }
            SilCtrlCase::MovliMovco { mid_kind } => {
                // Target word at scratch+0x200 (P2), other word at scratch+0x204 (P2)
                a.mov_l_lit(2, 0x200);
                a.add_reg(10, 2);
                a.mov_l_lit(0, 0x1111_2222);
                a.mov_l_store(0, 2);
                a.mov_l_lit(3, 0x204);
                a.add_reg(10, 3);
                a.mov_l_lit(0, 0x3333_4444);
                a.mov_l_store(0, 3);

                // MOVLI.L @r2, r0 -> r0 = 0x1111_2222, ll_active = true
                a.emit(0x0263);
                a.add_imm(0, 1); // r0 = 0x1111_2223

                match mid_kind {
                    0 => {
                        a.nop();
                    }
                    1 => {
                        a.mov_l_load(2, 1);
                    } // read same word
                    2 => {
                        a.mov_l_store(0, 3);
                    } // write other word
                    3 => {
                        a.mov_l_lit(1, 0x5555_6666);
                        a.mov_l_store(1, 2);
                    } // write same word
                    4 => {
                        a.synco();
                    }
                    5 => {
                        // TRAPA #7 with resume right after TRAPA
                        let r_lbl = a.uid("ml_tr");
                        a.bsr("ctrl_set_resume_4");
                        a.nop();
                        a.emit(0xC307); // trapa #7
                        a.nop();
                        a.label(&r_lbl);
                    }
                    _ => {
                        let j_lbl = a.uid("ml_br");
                        a.bra(&j_lbl);
                        a.nop();
                        a.label(&j_lbl);
                    }
                }
                // MOVCO.L r0, @r2 -> T=1 if reservation survived
                a.emit(0x0273);
                a.emit(0x0129); // movt r1
                a.mov_l_load(2, 0); // final memory value at @r2
                a.mov_l_store_disp(1, 14, 0); // T bit
                a.mov_l_store_disp(0, 14, 1); // final @r2
                a.mov_l_load_disp(10, 1, 0);
                a.mov_l_store_disp(0, 14, 2); // EXPEVT
                a.mov_l_load_disp(10, 3, 0);
                a.mov_l_store_disp(0, 14, 3); // TRA
            }
            SilCtrlCase::DelaySlotExc {
                branch_kind,
                slot_kind,
            } => {
                // Set up a 4-instruction test block with resume_pc = PR + 8 via ctrl_set_resume_8:
                // r1 = resume_pc, r3 = 0x55, r5 = odd addr (VBR_CTRL + 1)
                a.mov_imm(3, 0x55);
                a.mov_l_lit(5, 0x0001);
                a.add_reg(10, 5);
                if branch_kind == 2 {
                    a.emit(0x0018); // sett
                } else if branch_kind == 3 {
                    a.emit(0x0008); // clrt
                }
                let after = a.uid("ds_after");
                a.bsr("ctrl_set_resume_8");
                a.nop();
                // Now VBR[0x00] = slot_start + 8, r1 = slot_start + 8!
                let branch_op: u16 = match branch_kind {
                    0 => 0xA002, // BRA +4 -> slot_start + 4 + 4 = slot_start + 8
                    1 => 0xB002, // BSR +4
                    2 => 0x8D02, // BT/S +4
                    3 => 0x8F02, // BF/S +4
                    4 => 0x412B, // JMP @r1
                    _ => 0x410B, // JSR @r1
                };
                let slot_op: u16 = match slot_kind {
                    0 => 0x7301, // ADD #1, r3 (valid!)
                    1 => 0x000B, // RTS (slot illegal -> 0x1A0)
                    2 => 0xC301, // TRAPA #1 (slot illegal -> 0x1A0)
                    3 => 0xC701, // MOVA (slot illegal -> 0x1A0)
                    4 => 0xA000, // BRA (slot illegal -> 0x1A0)
                    5 => 0x6252, // MOV.L @r5, r2 (odd address -> Address Error 0x0E0, SPC=branch_pc!)
                    _ => 0x0000, // illegal opcode 0x0000 in delay slot -> 0x1A0!
                };
                a.emit(branch_op);
                a.emit(slot_op);
                a.nop();
                a.nop();
                a.label(&after);

                // Record [EXPEVT, SPC_off (0 if no exc), r3, SSR_low16]
                a.mov_l_load_disp(10, 1, 0); // EXPEVT
                a.mov_l_store_disp(0, 14, 0);
                // If EXPEVT != 0, record SPC - (resume_pc - 8) else 0xFFFF_FFFF
                a.tst_reg(0, 0);
                let no_exc = a.uid("ds_ne");
                let done_exc = a.uid("ds_de");
                a.bt(&no_exc);
                a.mov_l_load_disp(10, 2, 0); // SPC
                a.mov_l_load_disp(10, 0, 1); // resume_pc
                a.add_imm(1, -8);
                a.sub_reg(1, 0);
                a.bra(&done_exc);
                a.nop();
                a.label(&no_exc);
                a.mov_imm(0, -1);
                a.label(&done_exc);
                a.mov_l_store_disp(0, 14, 1);
                a.mov_l_store_disp(3, 14, 2);
                a.mov_l_load_disp(10, 4, 0); // SSR
                a.mov_l_lit(1, 0x0000_00F3);
                a.and_reg(1, 0);
                a.mov_l_store_disp(0, 14, 3);
            }
            SilCtrlCase::RteDelaySlot {
                flip_rb,
                slot_fault,
            } => {
                // Test RTE executing in kernel mode:
                // - Start with RB=0, BL=0 (if slot_fault) or BL=1 (if !slot_fault), SSR = CLEAN_SR | (RB if flip_rb)
                // - In delay slot: either `STC SR, R2` (valid) or `MOV.L @r5, R2` (odd addr -> fault!)
                a.mov_l_lit(5, 0x0001);
                a.add_reg(10, 5); // r5 = odd addr
                a.mov_imm(2, 0);
                let target_ssr = 0x4000_00F0u32 | if flip_rb { 0x2000_0000 } else { 0 };
                a.mov_l_lit(0, target_ssr);
                a.ldc_ssr(0);
                if !slot_fault {
                    // Set BL=1 before RTE (normal kernel exception return)
                    a.mov_l_lit(0, 0x5000_00F0);
                    a.ldc_sr(0);
                }
                a.bsr("ctrl_set_resume_8");
                a.nop();
                a.ldc_spc(1); // exact slot_start + 8!
                a.rte();
                if slot_fault {
                    a.mov_l_load(5, 2); // unaligned MOV.L @r5, r2 -> faults in RTE delay slot!
                } else {
                    a.stc_sr(2); // reads pre-RTE SR (0x5000_00F0) into Bank 0 R2 BEFORE RB flips!
                }
                a.nop();
                a.nop();
                // Read current SR into unbanked r9, then restore CLEAN_SR (RB=0) so we can read Bank 0 R2 cleanly!
                a.stc_sr(9);
                a.ldc_sr(8);
                a.mov_l_store_disp(2, 14, 0); // Bank 0 R2
                a.mov_l_store_disp(9, 14, 1); // SR observed right after RTE
                a.mov_l_load_disp(10, 1, 0);
                a.mov_l_store_disp(0, 14, 2); // EXPEVT
                a.mov_l_load_disp(10, 4, 0);
                a.mov_l_store_disp(0, 14, 3); // SSR
            }
        }
        a.add_imm(14, 16);
        a.flush_lits();
    }

    // Restore VBR & SR cleanly
    a.ldc_vbr(12);
    a.ldc_sr(13);
    for r in (8..=14).rev() {
        a.mov_l_load_postinc(15, r);
    }
    a.lds_l_pr_pop(15);
    a.mov_imm(0, 0);
    a.rts();
    a.nop();

    // Helper: ctrl_set_resume_r0 -> stores PR+r0 into VBR[0x00], r1 = PR+r0
    a.label("ctrl_set_resume_r0");
    a.sts_pr(1);
    a.add_reg(0, 1);
    a.mov_l_store_disp(1, 10, 0);
    a.rts();
    a.nop();

    // Helper: ctrl_set_resume_4 -> stores PR+4 into VBR[0x00], r1 = PR+4
    a.label("ctrl_set_resume_4");
    a.sts_pr(1);
    a.add_imm(1, 4);
    a.mov_l_store_disp(1, 10, 0);
    a.rts();
    a.nop();

    // Helper: ctrl_set_resume_8 -> stores PR+8 into VBR[0x00], r1 = PR+8
    a.label("ctrl_set_resume_8");
    a.sts_pr(1);
    a.add_imm(1, 8);
    a.mov_l_store_disp(1, 10, 0);
    a.rts();
    a.nop();

    a.finish(0)
}

pub(crate) fn run_fuzz_ctrl(batches: usize, seed: u64, emu_only: bool) {
    const CASES_PER_BATCH: usize = 12;
    let mut rng = Rng::new(seed);
    let mut client = if emu_only {
        None
    } else {
        Some(UsbRpcClient::open().unwrap_or_else(|e| {
            eprintln!("USB Error: {e}");
            process::exit(1);
        }))
    };

    let mut total_cases = 0usize;
    let mut total_diffs = 0usize;

    for b in 0..batches {
        let cases: Vec<SilCtrlCase> = (0..CASES_PER_BATCH)
            .map(|_| gen_sil_ctrl_case(&mut rng))
            .collect();
        let code = build_sil_ctrl_batch(&cases);
        assert!(
            code.len() as u32 <= MAX_PAYLOAD - 16,
            "Ctrl batch code {} > MAX_PAYLOAD",
            code.len()
        );
        let out_len = (CASES_PER_BATCH * 4 * 4) as u32;
        let (emu_out, emu_fault) =
            exec_in_emu(EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED, out_len, &code);
        assert!(
            emu_fault.is_none(),
            "Ctrl fuzz batch {b} faulted in emulator: {emu_fault:X?}"
        );
        total_cases += cases.len();

        if let Some(c) = &mut client {
            let resp = c
                .exec(EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED, out_len, &code)
                .unwrap_or_else(|e| panic!("USB EXEC Ctrl batch {b} failed: {e}"));
            if resp.status == STATUS_EXEC_EXCEPTION {
                let expevt = u32::from_be_bytes(resp.payload[0..4].try_into().unwrap());
                let tea = u32::from_be_bytes(resp.payload[4..8].try_into().unwrap());
                let spc = u32::from_be_bytes(resp.payload[8..12].try_into().unwrap());
                panic!(
                    "Ctrl fuzz batch {b} SILICON EXCEPTION: EXPEVT=0x{expevt:X} TEA=0x{tea:08X} SPC=0x{spc:08X}"
                );
            }
            assert_eq!(resp.status, STATUS_OK);
            let real_out: Vec<u32> = resp
                .payload
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&ch| u32::from_be_bytes(ch))
                .collect();

            for (ci, case) in cases.iter().enumerate() {
                let base = ci * 4;
                if (0..4).any(|w| real_out[base + w] != emu_out[base + w]) {
                    total_diffs += 1;
                    if total_diffs <= 15 {
                        println!("CTRL DIFF batch={b} case={ci} case={case:?}");
                        for w in 0..4 {
                            if real_out[base + w] != emu_out[base + w] {
                                println!(
                                    "    W{w}  real=0x{:08X}  emu=0x{:08X}",
                                    real_out[base + w],
                                    emu_out[base + w]
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    println!(
        "Ctrl stateful fuzz summary: {batches} batches, {total_cases} cases, {total_diffs} diffs"
    );
}
