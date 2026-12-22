//! Differential CPU and SH4AL-DSP ISA fuzzers (live silicon vs emulator).

use std::process;

use crate::asm::Asm;
use crate::protocol::*;
use crate::usb_client::UsbRpcClient;

use super::{Rng, exec_in_emu};

struct CpuFuzzCase {
    init_r: [u32; 4],
    init_mach: u32,
    init_macl: u32,
    init_sr_flags: u32, // subset of M/Q/S/T (0x0303)
    ua_off: u32,        // 0..4 unaligned offset for MOVUA.L
    init_mem: [u32; 8], // 32 bytes of scratch RAM
    ops: Vec<u16>,
}

fn gen_cpu_fuzz_case(rng: &mut Rng) -> CpuFuzzCase {
    let init_r = [
        rng.next_edge_u32(),
        rng.next_edge_u32(),
        rng.next_edge_u32(),
        rng.next_edge_u32(),
    ];
    let init_mach = rng.next_edge_u32();
    let init_macl = rng.next_edge_u32();
    let mut init_sr_flags = 0u32;
    if rng.next_usize(2) == 1 {
        init_sr_flags |= 1 << 0; // T
    }
    if rng.next_usize(2) == 1 {
        init_sr_flags |= 1 << 1; // S (MAC saturation)
    }
    if rng.next_usize(2) == 1 {
        init_sr_flags |= 1 << 8; // Q
    }
    if rng.next_usize(2) == 1 {
        init_sr_flags |= 1 << 9; // M
    }
    let ua_off = rng.next_u32() & 3;
    let mut init_mem = [0u32; 8];
    for slot in &mut init_mem {
        *slot = rng.next_edge_u32();
    }

    let mut ops = Vec::with_capacity(12);
    let mut mac_count = 0usize;
    let mut ua_count = 0usize;
    for _ in 0..12 {
        let rn = rng.next_usize(4) as u16;
        let rm = rng.next_usize(4) as u16;
        let imm8 = (rng.next_u32() & 0xFF) as u16;
        let op = match rng.next_usize(62) {
            0 => 0x300C | (rn << 8) | (rm << 4),  // add rm, rn
            1 => 0x300E | (rn << 8) | (rm << 4),  // addc rm, rn
            2 => 0x300F | (rn << 8) | (rm << 4),  // addv rm, rn
            3 => 0x7000 | (rn << 8) | imm8,       // add #imm, rn
            4 => 0x3008 | (rn << 8) | (rm << 4),  // sub rm, rn
            5 => 0x300A | (rn << 8) | (rm << 4),  // subc rm, rn
            6 => 0x300B | (rn << 8) | (rm << 4),  // subv rm, rn
            7 => 0x600B | (rn << 8) | (rm << 4),  // neg rm, rn
            8 => 0x600A | (rn << 8) | (rm << 4),  // negc rm, rn
            9 => 0x3000 | (rn << 8) | (rm << 4),  // cmp/eq rm, rn
            10 => 0x8800 | imm8,                  // cmp/eq #imm, r0
            11 => 0x3002 | (rn << 8) | (rm << 4), // cmp/hs rm, rn
            12 => 0x3003 | (rn << 8) | (rm << 4), // cmp/ge rm, rn
            13 => 0x3006 | (rn << 8) | (rm << 4), // cmp/hi rm, rn
            14 => 0x3007 | (rn << 8) | (rm << 4), // cmp/gt rm, rn
            15 => 0x4011 | (rn << 8),             // cmp/pz rn
            16 => 0x4015 | (rn << 8),             // cmp/pl rn
            17 => 0x200C | (rn << 8) | (rm << 4), // cmp/str rm, rn
            18 => 0x2009 | (rn << 8) | (rm << 4), // and rm, rn
            19 => 0x200B | (rn << 8) | (rm << 4), // or rm, rn
            20 => 0x200A | (rn << 8) | (rm << 4), // xor rm, rn
            21 => 0x6007 | (rn << 8) | (rm << 4), // not rm, rn
            22 => 0x2008 | (rn << 8) | (rm << 4), // tst rm, rn
            23 => 0xC900 | imm8,                  // and #imm, r0
            24 => 0xCB00 | imm8,                  // or #imm, r0
            25 => 0xCA00 | imm8,                  // xor #imm, r0
            26 => 0xC800 | imm8,                  // tst #imm, r0
            27 => 0x4000 | (rn << 8),             // shll rn
            28 => 0x4001 | (rn << 8),             // shlr rn
            29 => 0x4020 | (rn << 8),             // shal rn
            30 => 0x4021 | (rn << 8),             // shar rn
            31 => 0x4008 | (rn << 8),             // shll2 rn
            32 => 0x4009 | (rn << 8),             // shlr2 rn
            33 => 0x4018 | (rn << 8),             // shll8 rn
            34 => 0x4019 | (rn << 8),             // shlr8 rn
            35 => 0x4028 | (rn << 8),             // shll16 rn
            36 => 0x4029 | (rn << 8),             // shlr16 rn
            37 => 0x4004 | (rn << 8),             // rotl rn
            38 => 0x4005 | (rn << 8),             // rotr rn
            39 => 0x4024 | (rn << 8),             // rotcl rn
            40 => 0x4025 | (rn << 8),             // rotcr rn
            41 => 0x400C | (rn << 8) | (rm << 4), // shad rm, rn
            42 => 0x400D | (rn << 8) | (rm << 4), // shld rm, rn
            43 => 0x600E | (rn << 8) | (rm << 4), // exts.b rm, rn
            44 => 0x600F | (rn << 8) | (rm << 4), // exts.w rm, rn
            45 => 0x600C | (rn << 8) | (rm << 4), // extu.b rm, rn
            46 => 0x600D | (rn << 8) | (rm << 4), // extu.w rm, rn
            47 => 0x6008 | (rn << 8) | (rm << 4), // swap.b rm, rn
            48 => 0x6009 | (rn << 8) | (rm << 4), // swap.w rm, rn
            49 => 0x200D | (rn << 8) | (rm << 4), // xtrct rm, rn
            50 => 0x200F | (rn << 8) | (rm << 4), // muls.w rm, rn
            51 => 0x200E | (rn << 8) | (rm << 4), // mulu.w rm, rn
            52 => 0x0007 | (rn << 8) | (rm << 4), // mul.l rm, rn
            53 => 0x300D | (rn << 8) | (rm << 4), // dmuls.l rm, rn
            54 => 0x3005 | (rn << 8) | (rm << 4), // dmulu.l rm, rn
            55 => 0x2007 | (rn << 8) | (rm << 4), // div0s rm, rn
            56 => 0x3004 | (rn << 8) | (rm << 4), // div1 rm, rn
            57 => 0x0029 | (rn << 8),             // movt rn
            58 => 0x4010 | (rn << 8),             // dt rn
            59 => {
                // MAC.W @r11+, @r12+ (2B stride) or MAC.L @r5+, @r7+ (4B stride) — keep alignments separate!
                if mac_count < 3 {
                    mac_count += 1;
                    if rng.next_usize(2) == 0 {
                        0x4CBFu16
                    } else {
                        0x075Fu16
                    }
                } else {
                    0x0019 // div0u
                }
            }
            60 => {
                // MOVUA.L @r9, r0 or @r9+, r0 (unaligned!)
                if ua_count < 3 {
                    ua_count += 1;
                    if rng.next_usize(2) == 0 {
                        0x49A9
                    } else {
                        0x49E9
                    }
                } else {
                    0x0028 // clrmac
                }
            }
            _ => {
                // TAS.B @r5, CLRS/SETS, CLRT/SETT, MOVLI/MOVCO
                match rng.next_usize(7) {
                    0 => 0x451B, // tas.b @r5
                    1 => 0x0048, // clrs
                    2 => 0x0058, // sets
                    3 => 0x0008, // clrt
                    4 => 0x0018, // sett
                    5 => 0x0563, // movli.l @r5, r0
                    _ => 0x0573, // movco.l r0, @r5
                }
            }
        };
        ops.push(op);
    }

    CpuFuzzCase {
        init_r,
        init_mach,
        init_macl,
        init_sr_flags,
        ua_off,
        init_mem,
        ops,
    }
}

fn build_cpu_fuzz_batch(cases: &[CpuFuzzCase]) -> Vec<u8> {
    let mut a = Asm::new();
    a.sts_l_pr_push(15);
    a.mov_l_push(8, 15);
    a.mov_l_push(9, 15);
    a.mov_l_push(10, 15);
    a.mov_l_push(11, 15);
    a.mov_l_push(12, 15);
    // r8 = saved original SR (base with M/Q/S/T cleared in r10)
    a.stc_sr(8);
    a.mov_l_lit(0, !0x0000_0303u32);
    a.mov_reg(8, 10);
    a.and_reg(0, 10);

    for c in cases {
        // Initialize 32 bytes of scratch RAM at r6
        for (wi, &val) in c.init_mem.iter().enumerate() {
            a.mov_l_lit(0, val);
            a.mov_l_store_disp(0, 6, wi as u16);
        }
        // Set r5 = r6, r7 = r6 + 16 (4B aligned), r11 = r6, r12 = r6 + 16 (2B aligned), r9 = r6 + ua_off
        a.mov_reg(6, 5);
        a.mov_reg(6, 7);
        a.add_imm(7, 16);
        a.mov_reg(6, 11);
        a.mov_reg(7, 12);
        a.mov_reg(6, 9);
        if c.ua_off != 0 {
            a.add_imm(9, c.ua_off as i8);
        }
        // Load MACH, MACL
        a.mov_l_lit(0, c.init_mach);
        a.emit(0x400A); // lds r0, mach
        a.mov_l_lit(0, c.init_macl);
        a.emit(0x401A); // lds r0, macl
        // Set SR = r10 | init_sr_flags
        a.mov_l_lit(0, c.init_sr_flags);
        a.or_reg(10, 0);
        a.ldc_sr(0);
        // Load r0..r3
        for reg in 0..4u16 {
            a.mov_l_lit(reg, c.init_r[reg as usize]);
        }
        // Execute the 12 randomized instructions!
        for &op in &c.ops {
            a.emit(op);
        }
        // Store 8 output words: r0, r1, r2, r3, mach, macl, sr&0x0303, scratch[0]
        a.mov_l_store_disp(0, 4, 0);
        a.mov_l_store_disp(1, 4, 1);
        a.mov_l_store_disp(2, 4, 2);
        a.mov_l_store_disp(3, 4, 3);
        a.emit(0x000A); // sts mach, r0
        a.mov_l_store_disp(0, 4, 4);
        a.emit(0x001A); // sts macl, r0
        a.mov_l_store_disp(0, 4, 5);
        a.stc_sr(0);
        a.mov_l_lit(1, 0x0000_0303);
        a.and_reg(1, 0);
        a.mov_l_store_disp(0, 4, 6);
        a.mov_l_load(6, 0);
        a.mov_l_store_disp(0, 4, 7);
        a.add_imm(4, 32);
        a.flush_lits();
    }

    // Restore SR and callee-saved regs
    a.ldc_sr(8);
    a.mov_l_load_postinc(15, 12);
    a.mov_l_load_postinc(15, 11);
    a.mov_l_load_postinc(15, 10);
    a.mov_l_load_postinc(15, 9);
    a.mov_l_load_postinc(15, 8);
    a.lds_l_pr_pop(15);
    a.mov_imm(0, 0);
    a.rts();
    a.nop();
    a.finish(0)
}

pub(crate) fn run_fuzz_cpu(batches: usize, seed: u64, emu_only: bool) {
    const CASES_PER_BATCH: usize = 40;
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
    let mut total_ops = 0usize;
    let mut total_diffs = 0usize;
    const WORD_NAMES: [&str; 8] = ["R0", "R1", "R2", "R3", "MACH", "MACL", "SR_MQST", "MEM0"];

    for b in 0..batches {
        let cases: Vec<CpuFuzzCase> = (0..CASES_PER_BATCH)
            .map(|_| gen_cpu_fuzz_case(&mut rng))
            .collect();
        let code = build_cpu_fuzz_batch(&cases);
        assert!(
            code.len() as u32 <= MAX_PAYLOAD - 16,
            "fuzz batch code {} exceeds MAX_PAYLOAD",
            code.len()
        );
        let out_len = (CASES_PER_BATCH * 8 * 4) as u32;
        let (emu_out, emu_fault) = exec_in_emu(EXEC_FLAG_CATCH_EXC, out_len, &code);
        assert!(
            emu_fault.is_none(),
            "CPU fuzz batch {b} faulted in emulator: {emu_fault:X?}"
        );

        total_cases += cases.len();
        total_ops += cases.len() * 12;

        if let Some(c) = &mut client {
            let resp = c
                .exec(EXEC_FLAG_CATCH_EXC, out_len, &code)
                .unwrap_or_else(|e| panic!("USB EXEC batch {b} failed: {e}"));
            if resp.status == STATUS_EXEC_EXCEPTION {
                let expevt = u32::from_be_bytes(resp.payload[0..4].try_into().unwrap());
                let tea = u32::from_be_bytes(resp.payload[4..8].try_into().unwrap());
                let spc = u32::from_be_bytes(resp.payload[8..12].try_into().unwrap());
                panic!(
                    "CPU fuzz batch {b} caught SILICON EXCEPTION: EXPEVT=0x{expevt:X} TEA=0x{tea:08X} SPC=0x{spc:08X}"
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
                let mut case_diff = false;
                for w in 0..8 {
                    if real_out[base + w] != emu_out[base + w] {
                        case_diff = true;
                        break;
                    }
                }
                if case_diff {
                    total_diffs += 1;
                    if total_diffs <= 10 {
                        println!(
                            "DIFF batch={b} case={ci} init R=[{:08X},{:08X},{:08X},{:08X}] MACH={:08X} MACL={:08X} SR={:04X} ua={}",
                            case.init_r[0],
                            case.init_r[1],
                            case.init_r[2],
                            case.init_r[3],
                            case.init_mach,
                            case.init_macl,
                            case.init_sr_flags,
                            case.ua_off
                        );
                        for (oi, &op) in case.ops.iter().enumerate() {
                            println!(
                                "    [{oi:02}] 0x{op:04X}  {}",
                                sh7305::disasm::disassemble(op, 0)
                            );
                        }
                        for w in 0..8 {
                            let r = real_out[base + w];
                            let e = emu_out[base + w];
                            if r != e {
                                println!("    {:<8} REAL=0x{r:08X}  EMU=0x{e:08X}", WORD_NAMES[w]);
                            }
                        }
                    }
                }
            }
        }
    }

    if emu_only {
        println!(
            "CPU fuzz (EMU ONLY): {total_cases} cases ({total_ops} insns) across {batches} batches OK (0 faults)"
        );
    } else {
        println!(
            "=== CPU Differential Fuzz: {total_cases} cases ({total_ops} insns, seed={seed}) -> {total_diffs} cases differed ==="
        );
    }
}

struct DspFuzzCase {
    init_a0: u32,
    init_a0g: u8,
    init_a1: u32,
    init_a1g: u8,
    init_x0: u32,
    init_x1: u32,
    init_y0: u32,
    init_y1: u32,
    init_m0: u32,
    init_m1: u32,
    init_dsr: u32,
    sat: bool,
    /// List of `(op1, Option<op2>)`: 16-bit MOVS/MOVXY or 32-bit `0xF8xx + op2`.
    ops: Vec<(u16, Option<u16>)>,
}

fn gen_dsp_fuzz_case(rng: &mut Rng) -> DspFuzzCase {
    let edge_dsp = |rng: &mut Rng| -> u32 {
        if rng.next_usize(4) == 0 {
            // Small upper-16 shift/fractional edge values
            const DSP_EDGES: &[u32] = &[
                0x0000_0000,
                0x0001_0000,
                0xFFFF_0000,
                0x7FFF_0000,
                0x8000_0000,
                0x7FFF_FFFF,
                0x8000_0000,
                0x0003_0000,
                0xFFFD_0000,
                0x0010_0000,
                0xFFF0_0000,
                0x4000_0000,
                0xC000_0000,
            ];
            DSP_EDGES[rng.next_usize(DSP_EDGES.len())]
        } else {
            rng.next_edge_u32()
        }
    };
    let init_a0 = edge_dsp(rng);
    let init_a0g = if rng.next_usize(3) == 0 {
        rng.next_u32() as u8
    } else if (init_a0 as i32) < 0 {
        0xFF
    } else {
        0x00
    };
    let init_a1 = edge_dsp(rng);
    let init_a1g = if rng.next_usize(3) == 0 {
        rng.next_u32() as u8
    } else if (init_a1 as i32) < 0 {
        0xFF
    } else {
        0x00
    };
    let init_x0 = edge_dsp(rng);
    let init_x1 = edge_dsp(rng);
    let init_y0 = edge_dsp(rng);
    let init_y1 = edge_dsp(rng);
    let init_m0 = edge_dsp(rng);
    let init_m1 = edge_dsp(rng);
    // DSR: valid CS (bits 3..1 = 0..=5), DC (bit 0)
    let cs = (rng.next_usize(6) as u32) << 1;
    let dc = rng.next_u32() & 1;
    let init_dsr = cs | dc;
    let sat = rng.next_usize(2) == 1;

    // Valid Dz destinations for ALU: A1(5), A0(7), X0(8), X1(9), Y0(A), Y1(B), M0(C), M1(E)
    const ALU_DZ: &[u16] = &[0x5, 0x7, 0x8, 0x9, 0xA, 0xB, 0xC, 0xE];
    let mut ops = Vec::with_capacity(6);
    for _ in 0..6 {
        let xx = (rng.next_usize(4) as u16) << 6;
        let yy = (rng.next_usize(4) as u16) << 4;
        let dz = ALU_DZ[rng.next_usize(ALU_DZ.len())];
        let cond = ((rng.next_usize(3) + 1) as u16) << 8; // 1=uncond, 2=DCT, 3=DCF
        let item = match rng.next_usize(31) {
            0 => (0xF800, Some(0xB000 | xx | yy | dz)), // PADDC
            1 => (0xF800, Some(0xB000 | cond | xx | yy | dz)), // PADD (uncond/DCT/DCF)
            2 => (0xF800, Some(0xA000 | xx | yy | dz)), // PSUBC
            3 => (0xF800, Some(0xA000 | cond | xx | yy | dz)), // PSUB Sx, Sy, Dz
            4 => (0xF800, Some(0x8400 | cond | xx | yy | dz)), // PSUB Sy, Sx, Dz
            5 => (0xF800, Some(0x9400 | cond | xx | yy | dz)), // PAND
            6 => (0xF800, Some(0xA400 | cond | xx | yy | dz)), // PXOR
            7 => (0xF800, Some(0xB400 | cond | xx | yy | dz)), // POR
            8 => (0xF800, Some(0x8C00 | cond | dz)),    // PCLR
            9 => (0xF800, Some(0x8800 | xx | dz)),      // PABS Sx, Dz
            10 => (0xF800, Some(0xA800 | yy | dz)),     // PABS Sy, Dz
            11 => (0xF800, Some(0x8800 | cond | xx | dz)), // PDEC Sx, Dz
            12 => (0xF800, Some(0xA800 | cond | yy | dz)), // PDEC Sy, Dz
            13 => (0xF800, Some(0x9800 | cond | xx | dz)), // PINC Sx, Dz
            14 => (0xF800, Some(0xB800 | cond | yy | dz)), // PINC Sy, Dz
            15 => (0xF800, Some(0x9000 | cond | xx | yy | dz)), // PSHA Sx, Sy, Dz
            16 => (0xF800, Some(0x9C00 | cond | xx | dz)), // PDMSB Sx, Dz
            17 => (0xF800, Some(0xBC00 | cond | yy | dz)), // PDMSB Sy, Dz
            18 => (0xF800, Some(0xC800 | cond | xx | dz)), // PNEG Sx, Dz
            19 => (0xF800, Some(0xD800 | cond | xx | dz)), // PCOPY Sx, Dz
            20 => (0xF800, Some(0x8000 | cond | xx | yy | dz)), // PSHL Sx, Sy, Dz
            21 => {
                // PSHL #imm / PSHA #imm (limit imm to -16..=16)
                let sh = ((rng.next_usize(33) as i32) - 16) as u16 & 0x7F;
                let arith = if rng.next_usize(2) == 0 {
                    0x0000
                } else {
                    0x1000
                };
                (0xF800, Some(arith | (sh << 4) | dz))
            }
            22 => {
                // PMULS (0x4xxx) / PSUB+PMULS (0x6xxx) / PADD+PMULS (0x7xxx) with full 2-bit Dg (M0/M1/A0/A1)
                let ee = (rng.next_usize(4) as u16) << 10;
                let ff = (rng.next_usize(4) as u16) << 8;
                let dg = (rng.next_usize(4) as u16) << 2;
                let du = rng.next_usize(4) as u16;
                let op2 = match rng.next_usize(3) {
                    0 => 0x4000 | ee | ff | dg, // pure PMULS: bits 7..4,1..0 = 0
                    1 => 0x6000 | ee | ff | xx | yy | dg | du,
                    _ => 0x7000 | ee | ff | xx | yy | dg | du,
                };
                (0xF800, Some(op2))
            }
            23 => (0xF800, Some(0x8400 | xx | yy)), // PCMP Sx, Sy (dz=0)
            24 => (0xF800, Some(0x9800 | xx | dz)), // PRND Sx, Dz
            25 => (0xF800, Some(0xB800 | yy | dz)), // PRND Sy, Dz
            26 => (0xF800, Some(0x9C00 | cond | xx | 0x0010 | dz)), // PSWAP Sx, Dz (yy=1)
            27 => (0xF800, Some(0xBC00 | cond | 0x0040 | yy | dz)), // PSWAP Sy, Dz (xx=1)
            28 => (0xF800, Some(0xE800 | cond | yy | dz)), // PNEG Sy, Dz
            29 => (0xF800, Some(0xF800 | cond | yy | dz)), // PCOPY Sy, Dz
            _ => {
                // MOVS.W / MOVS.L load/store via @r2 (r2 = scratch_buf, 4B aligned)
                let ds = ALU_DZ[rng.next_usize(ALU_DZ.len())];
                let is_long = (rng.next_usize(2) as u16) << 1;
                let is_store = rng.next_usize(2) as u16;
                // AA=2 (r2), MM=1 (@r2) -> 0xF604 | (ds<<4) | is_long | is_store
                (0xF604 | (ds << 4) | is_long | is_store, None)
            }
        };
        ops.push(item);
    }

    DspFuzzCase {
        init_a0,
        init_a0g,
        init_a1,
        init_a1g,
        init_x0,
        init_x1,
        init_y0,
        init_y1,
        init_m0,
        init_m1,
        init_dsr,
        sat,
        ops,
    }
}

fn build_dsp_fuzz_batch(cases: &[DspFuzzCase]) -> Vec<u8> {
    let mut a = Asm::new();
    a.sts_l_pr_push(15);
    a.mov_l_push(8, 15);
    a.mov_l_push(9, 15);
    a.mov_l_push(10, 15);
    a.mov_l_push(14, 15);

    a.stc_sr(8); // saved original SR
    a.mov_l_lit(0, !0x0000_0002u32); // clear S bit in base
    a.mov_reg(8, 9);
    a.and_reg(0, 9);
    a.mov_l_lit(0, 0x0000_1000); // DSP=1
    a.or_reg(0, 9); // r9 = base SR with DSP=1, S=0
    a.mov_reg(4, 14); // r14 = out_ptr
    a.mov_reg(6, 2); // r2 = scratch_buf (for MOVS load/store)

    for c in cases {
        // Set SR = r9 | (sat ? 2 : 0)
        a.mov_reg(9, 0);
        if c.sat {
            a.mov_imm(1, 2);
            a.or_reg(1, 0);
        }
        a.ldc_sr(0);

        // Initialize scratch word for MOVS
        a.mov_l_lit(0, c.init_x0 ^ c.init_y0);
        a.mov_l_store(0, 2);

        // Load A0(7), A0G(F), A1(5), A1G(D), X0(8), X1(9), Y0(A), Y1(B), M0(C), M1(E), DSR
        a.mov_l_lit(0, c.init_a0);
        a.emit(0x407A); // lds r0, a0
        a.mov_l_lit(0, c.init_a0g as u32);
        a.mov_l_store(0, 2);
        a.emit(0xF6F6); // movs.l @r2, a0g (ds=0xF)
        a.mov_l_lit(0, c.init_a1);
        a.mov_l_store(0, 2);
        a.emit(0xF656); // movs.l @r2, a1 (ds=0x5)
        a.mov_l_lit(0, c.init_a1g as u32);
        a.mov_l_store(0, 2);
        a.emit(0xF6D6); // movs.l @r2, a1g (ds=0xD)
        a.mov_l_lit(0, c.init_x0);
        a.emit(0x408A); // x0
        a.mov_l_lit(0, c.init_x1);
        a.emit(0x409A); // x1
        a.mov_l_lit(0, c.init_y0);
        a.emit(0x40AA); // y0
        a.mov_l_lit(0, c.init_y1);
        a.emit(0x40BA); // y1
        a.mov_l_lit(0, c.init_m0);
        a.mov_l_store(0, 2);
        a.emit(0xF6C6); // movs.l @r2, m0 (ds=0xC)
        a.mov_l_lit(0, c.init_m1);
        a.mov_l_store(0, 2);
        a.emit(0xF6E6); // movs.l @r2, m1 (ds=0xE)
        a.mov_l_lit(0, c.init_dsr);
        a.emit(0x406A); // lds r0, dsr

        // Execute randomized DSP sequence!
        for &(op1, op2) in &c.ops {
            a.emit(op1);
            if let Some(o2) = op2 {
                a.emit(o2);
            }
        }

        // Dump 11 words: A0, A0G, A1, A1G, X0, X1, Y0, Y1, M0, M1, DSR
        a.emit(0x007A); // sts a0, r0
        a.mov_l_store_disp(0, 14, 0);
        a.emit(0xF6F7); // movs.l a0g, @r2 (ds=0xF)
        a.mov_l_load(2, 0);
        a.mov_l_store_disp(0, 14, 1);
        a.emit(0xF657); // movs.l a1, @r2 (ds=0x5)
        a.mov_l_load(2, 0);
        a.mov_l_store_disp(0, 14, 2);
        a.emit(0xF6D7); // movs.l a1g, @r2 (ds=0xD)
        a.mov_l_load(2, 0);
        a.mov_l_store_disp(0, 14, 3);
        a.emit(0x008A); // x0
        a.mov_l_store_disp(0, 14, 4);
        a.emit(0x009A); // x1
        a.mov_l_store_disp(0, 14, 5);
        a.emit(0x00AA); // y0
        a.mov_l_store_disp(0, 14, 6);
        a.emit(0x00BA); // y1
        a.mov_l_store_disp(0, 14, 7);
        a.emit(0xF6C7); // m0 (ds=0xC)
        a.mov_l_load(2, 0);
        a.mov_l_store_disp(0, 14, 8);
        a.emit(0xF6E7); // m1 (ds=0xE)
        a.mov_l_load(2, 0);
        a.mov_l_store_disp(0, 14, 9);
        a.emit(0x006A); // dsr
        a.mov_l_store_disp(0, 14, 10);
        a.add_imm(14, 44);
        a.flush_lits();
    }

    a.ldc_sr(8);
    a.mov_l_load_postinc(15, 14);
    a.mov_l_load_postinc(15, 10);
    a.mov_l_load_postinc(15, 9);
    a.mov_l_load_postinc(15, 8);
    a.lds_l_pr_pop(15);
    a.mov_imm(0, 0);
    a.rts();
    a.nop();
    a.finish(0)
}

pub(crate) fn run_fuzz_dsp(batches: usize, seed: u64, emu_only: bool) {
    const CASES_PER_BATCH: usize = 24;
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
    let mut total_ops = 0usize;
    let mut total_diffs = 0usize;
    const WORD_NAMES: [&str; 11] = [
        "A0", "A0G", "A1", "A1G", "X0", "X1", "Y0", "Y1", "M0", "M1", "DSR",
    ];

    for b in 0..batches {
        let cases: Vec<DspFuzzCase> = (0..CASES_PER_BATCH)
            .map(|_| gen_dsp_fuzz_case(&mut rng))
            .collect();
        let code = build_dsp_fuzz_batch(&cases);
        assert!(
            code.len() as u32 <= MAX_PAYLOAD - 16,
            "DSP fuzz batch code {} exceeds MAX_PAYLOAD",
            code.len()
        );
        let out_len = (CASES_PER_BATCH * 11 * 4) as u32;
        let (emu_out, emu_fault) = exec_in_emu(EXEC_FLAG_CATCH_EXC, out_len, &code);
        assert!(
            emu_fault.is_none(),
            "DSP fuzz batch {b} faulted in emulator: {emu_fault:X?}"
        );

        total_cases += cases.len();
        total_ops += cases.len() * 6;

        if let Some(c) = &mut client {
            let resp = c
                .exec(EXEC_FLAG_CATCH_EXC, out_len, &code)
                .unwrap_or_else(|e| panic!("USB EXEC DSP batch {b} failed: {e}"));
            if resp.status == STATUS_EXEC_EXCEPTION {
                let expevt = u32::from_be_bytes(resp.payload[0..4].try_into().unwrap());
                let tea = u32::from_be_bytes(resp.payload[4..8].try_into().unwrap());
                let spc = u32::from_be_bytes(resp.payload[8..12].try_into().unwrap());
                panic!(
                    "DSP fuzz batch {b} caught SILICON EXCEPTION: EXPEVT=0x{expevt:X} TEA=0x{tea:08X} SPC=0x{spc:08X}"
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
                let base = ci * 11;
                let mut case_diff = false;
                for w in 0..11 {
                    if real_out[base + w] != emu_out[base + w] {
                        case_diff = true;
                        break;
                    }
                }
                if case_diff {
                    total_diffs += 1;
                    if total_diffs <= 12 {
                        println!(
                            "DIFF batch={b} case={ci} sat={} DSR={:02X} A0={:02X}:{:08X} A1={:02X}:{:08X} X=[{:08X},{:08X}] Y=[{:08X},{:08X}] M=[{:08X},{:08X}]",
                            case.sat as u8,
                            case.init_dsr,
                            case.init_a0g,
                            case.init_a0,
                            case.init_a1g,
                            case.init_a1,
                            case.init_x0,
                            case.init_x1,
                            case.init_y0,
                            case.init_y1,
                            case.init_m0,
                            case.init_m1
                        );
                        for (oi, &(op1, op2)) in case.ops.iter().enumerate() {
                            if let Some(o2) = op2 {
                                println!("    [{oi:02}] 0x{op1:04X}_{o2:04X}");
                            } else {
                                println!(
                                    "    [{oi:02}] 0x{op1:04X}  {}",
                                    sh7305::disasm::disassemble(op1, 0)
                                );
                            }
                        }
                        for w in 0..11 {
                            let r = real_out[base + w];
                            let e = emu_out[base + w];
                            if r != e {
                                println!("    {:<4} REAL=0x{r:08X}  EMU=0x{e:08X}", WORD_NAMES[w]);
                            }
                        }
                    }
                }
            }
        }
    }

    if emu_only {
        println!(
            "DSP fuzz (EMU ONLY): {total_cases} cases ({total_ops} ops) across {batches} batches OK (0 faults)"
        );
    } else {
        println!(
            "=== DSP Differential Fuzz: {total_cases} cases ({total_ops} ops, seed={seed}) -> {total_diffs} cases differed ==="
        );
    }
}
