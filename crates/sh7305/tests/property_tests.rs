//! Property-based and model-based tests covering remaining SH7305 emulator surfaces:
//! 1. Random CPU + DSP instruction execution invariants, privilege/DSP traps, MOVS/XY round-trips,
//!    and disassembler totality + PC-relative target accuracy
//! 2. Savestate corruption/mutation fuzzing, atomicity on error, and post-import stepping safety
//! 3. RTC civil-calendar oracle, BCD round-trips, ADJ 30-second rounding, and alarm matching
//! 4. I-Cache + O-Cache + Bus coherence model (self-modifying code, ICBI, CCR.ICI, 0xF000 purge)
//! 5. CPG clock frequency bounds and divider monotonicity

use proptest::prelude::*;
use proptest_state_machine::{ReferenceStateMachine, StateMachineTest, prop_state_machine};

use sh7305::Machine;
use sh7305::bus::{Bus, RAM_SIZE};
use sh7305::cpg::{CRYSTAL_HZ, Cpg};
use sh7305::cpu::{SR_BL, SR_DSP, SR_MD, SR_RB, SR_RF_MASK};
use sh7305::disasm::disassemble;
use sh7305::dsp::{Dsp, SR_DMX, SR_DMY};
use sh7305::rtc::Rtc;

const SR_ALLOWED_MASK: u32 = 0x7FFF_1FF3 | SR_RF_MASK;
const MAX_CPU_HZ: u32 = 400_000_000;
const MAX_PPHI_HZ: u32 = 200_000_000;

// ============================================================================
// 1. CPU + DSP Random Execution Invariants & Disassembler Properties
// ============================================================================

fn write_ops_ram(m: &mut Machine, base: u32, ops: &[u16]) {
    for (i, &op) in ops.iter().enumerate() {
        m.bus
            .write16(base.wrapping_add((i as u32) * 2), op)
            .unwrap();
    }
}

fn arb_reg_val() -> impl Strategy<Value = u32> {
    prop_oneof![
        // Biased toward valid RAM / XRAM / YRAM / aligned addresses so memory ops execute meaningfully
        3 => (0u32..0x2000).prop_map(|off| 0xA802_0000 | (off & !3)),
        2 => (0u32..0x2000).prop_map(|off| 0x0802_0000 | (off & !3)),
        1 => (0u32..0x1000).prop_map(|off| 0xE500_7000 | (off & !1)),
        1 => (0u32..0x1000).prop_map(|off| 0xE501_7000 | (off & !1)),
        3 => any::<u32>(),
    ]
}

fn arb_sr_init() -> impl Strategy<Value = u32> {
    (
        any::<bool>(), // MD
        any::<bool>(), // RB
        any::<bool>(), // BL
        any::<bool>(), // DSP
        0u32..16,      // IMASK
        any::<bool>(), // T
        any::<bool>(), // S
        any::<bool>(), // Q
        any::<bool>(), // M
    )
        .prop_map(|(md, rb, bl, dsp, imask, t, s, q, m)| {
            (if md { SR_MD } else { 0 })
                | (if rb { SR_RB } else { 0 })
                | (if bl { SR_BL } else { 0 })
                | (if dsp { SR_DSP } else { 0 })
                | (imask << 4)
                | (if t { 1 } else { 0 })
                | (if s { 2 } else { 0 })
                | (if q { 1 << 8 } else { 0 })
                | (if m { 1 << 9 } else { 0 })
        })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn prop_cpu_random_opcode_streams_preserve_invariants(
        init_sr in arb_sr_init(),
        regs in prop::array::uniform16(arb_reg_val()),
        a0_raw in any::<i64>(),
        a1_raw in any::<i64>(),
        ops in prop::collection::vec(any::<u16>(), 4..40),
        steps in 1usize..32,
    ) {
        let mut m = Machine::new();
        // Place code in P0 RAM (0x0801_0000) so both kernel and user modes can fetch it,
        // and place NOP handler stubs at VBR+0x100 / +0x400 / +0x600.
        let code_base: u32 = 0x0801_0000;
        let vbr_base: u32 = 0xA801_4000;
        write_ops_ram(&mut m, 0xA801_0000, &ops);
        write_ops_ram(&mut m, vbr_base + 0x100, &[0x0009; 8]);
        write_ops_ram(&mut m, vbr_base + 0x400, &[0x0009; 8]);
        write_ops_ram(&mut m, vbr_base + 0x600, &[0x0009; 8]);

        m.cpu.vbr = vbr_base;
        m.cpu.set_sr(init_sr);
        m.bus.privileged = m.cpu.privileged();
        m.cpu.r = regs;
        m.cpu.dsp.a0 = Dsp::sext40(a0_raw);
        m.cpu.dsp.a1 = Dsp::sext40(a1_raw);
        m.cpu.pc = code_base;

        let mut prev_cycles = m.cpu.cycles;
        for _ in 0..steps {
            let c = m.step_instruction();
            prop_assert!(c >= 1, "step_instruction must consume >= 1 cycle");
            prop_assert!(m.cpu.cycles >= prev_cycles, "CPU cycle counter must be monotonic");
            prev_cycles = m.cpu.cycles;

            prop_assert_eq!(
                m.cpu.sr & !SR_ALLOWED_MASK,
                0,
                "SR reserved bits leaked: 0x{:08X}",
                m.cpu.sr
            );
            prop_assert_eq!(
                m.cpu.dsp.a0,
                Dsp::sext40(m.cpu.dsp.a0),
                "DSP A0 broke 40-bit canonical sign-extension"
            );
            prop_assert_eq!(
                m.cpu.dsp.a1,
                Dsp::sext40(m.cpu.dsp.a1),
                "DSP A1 broke 40-bit canonical sign-extension"
            );
            prop_assert_eq!(
                m.bus.privileged,
                m.cpu.privileged(),
                "Bus privilege flag drifted from CPU SR.MD"
            );
        }
    }

    #[test]
    fn prop_user_mode_privileged_ops_always_trap(
        op in prop_oneof![
            Just(0x001Bu16), // SLEEP
            Just(0x002Bu16), // RTE
            Just(0x0038u16), // LDTLB
            (0u16..16).prop_map(|n| (n << 8) | 0x0002), // STC SR, Rn
            (0u16..16).prop_map(|n| (n << 8) | 0x0022), // STC VBR, Rn
            (0u16..16).prop_map(|n| (n << 8) | 0x0032), // STC SSR, Rn
            (0u16..16).prop_map(|n| (n << 8) | 0x0042), // STC SPC, Rn
            (0u16..16, 0u16..8).prop_map(|(n, b)| (n << 8) | ((b + 8) << 4) | 0x0002), // STC Rk_BANK, Rn
            (0u16..16).prop_map(|n| 0x400E | (n << 8)), // LDC Rn, SR
            (0u16..16).prop_map(|n| 0x402E | (n << 8)), // LDC Rn, VBR
            (0u16..16).prop_map(|n| 0x403E | (n << 8)), // LDC Rn, SSR
            (0u16..16).prop_map(|n| 0x404E | (n << 8)), // LDC Rn, SPC
            (0u16..16, 0u16..8).prop_map(|(n, b)| 0x408E | (n << 8) | (b << 4)), // LDC Rn, Rk_BANK
        ],
        imask in 0u32..16,
        t_bit in any::<bool>(),
    ) {
        let mut m = Machine::new();
        let user_pc: u32 = 0x0801_0000;
        let vbr_base: u32 = 0xA801_2000;
        write_ops_ram(&mut m, 0xA801_0000, &[op, 0x0009]);
        write_ops_ram(&mut m, vbr_base + 0x100, &[0x0009]);

        let user_sr = (imask << 4) | if t_bit { 1 } else { 0 }; // MD=0, BL=0
        m.cpu.vbr = vbr_base;
        m.cpu.set_sr(user_sr);
        m.bus.privileged = false;
        m.cpu.pc = user_pc;

        m.step_instruction();

        prop_assert_eq!(m.cpu.pc, vbr_base + 0x100, "Privileged op 0x{:04X} must trap in user mode", op);
        prop_assert_eq!(m.bus.expevt, 0x180, "Privileged op 0x{:04X} must set EXPEVT=0x180", op);
        prop_assert_eq!(m.cpu.spc, user_pc);
        prop_assert_eq!(m.cpu.ssr, user_sr);
        prop_assert_eq!(m.cpu.sr & (SR_MD | SR_RB | SR_BL), SR_MD | SR_RB | SR_BL);
        prop_assert!(m.bus.privileged);
    }

    #[test]
    fn prop_dsp_opcodes_trap_when_sr_dsp_clear(
        op in 0xF000u16..=0xFFFF,
        op2 in any::<u16>(),
        a0_init in any::<i64>(),
        x0_init in any::<u32>(),
    ) {
        let mut m = Machine::new();
        let code_base: u32 = 0xA801_0000;
        let vbr_base: u32 = 0xA801_2000;
        write_ops_ram(&mut m, code_base, &[op, op2, 0x0009]);
        write_ops_ram(&mut m, vbr_base + 0x100, &[0x0009]);

        let a0_canon = Dsp::sext40(a0_init);
        m.cpu.vbr = vbr_base;
        m.cpu.set_sr(SR_MD); // MD=1, BL=0, DSP=0
        m.bus.privileged = true;
        m.cpu.pc = code_base;
        m.cpu.dsp.a0 = a0_canon;
        m.cpu.dsp.x0 = x0_init;

        m.step_instruction();

        prop_assert_eq!(m.cpu.pc, vbr_base + 0x100);
        prop_assert_eq!(m.bus.expevt, 0x180);
        prop_assert_eq!(m.cpu.spc, code_base);
        prop_assert_eq!(m.cpu.dsp.a0, a0_canon);
        prop_assert_eq!(m.cpu.dsp.x0, x0_init);
    }

    #[test]
    fn prop_dsp_movs_l_roundtrip_all_regs_and_modes(
        as_code in 0u16..4,
        // Valid 32-bit DSP regs: A1(5), A0(7), X0(8), X1(9), Y0(10), Y1(11), M0(12), M1(14)
        reg_idx in 0usize..8,
        mode in 0u16..4,
        val in any::<u32>(),
        r8_step in (-64i32..=64).prop_map(|x| (x * 4) as u32),
    ) {
        const REGS_32: [u16; 8] = [0x5, 0x7, 0x8, 0x9, 0xA, 0xB, 0xC, 0xE];
        let dddd = REGS_32[reg_idx];
        let as_reg = [4usize, 5, 2, 3][as_code as usize];

        let mut bus = Bus::new();
        let mut dsp = Dsp::default();
        let mut r = [0u32; 16];
        let base_addr: u32 = 0xA801_0400;
        r[as_reg] = base_addr;
        r[8] = r8_step;

        dsp.write_reg32(dddd as u8, val);
        // MOVS.L Ds, <ea>: 0xF400 | (as_code << 8) | (dddd << 4) | (mode << 2) | 0b11
        let store_op = 0xF400 | (as_code << 8) | (dddd << 4) | (mode << 2) | 0x3;
        dsp.exec_movs(store_op, &mut r, &mut bus).unwrap();

        let expected_after = match mode {
            0 => base_addr.wrapping_sub(4),
            1 => base_addr,
            2 => base_addr.wrapping_add(4),
            _ => base_addr.wrapping_add(r8_step),
        };
        prop_assert_eq!(r[as_reg], expected_after);

        // Clear register and load back from the same effective address
        dsp.write_reg32(dddd as u8, !val);
        r[as_reg] = base_addr;
        let load_op = 0xF400 | (as_code << 8) | (dddd << 4) | (mode << 2) | 0x2;
        dsp.exec_movs(load_op, &mut r, &mut bus).unwrap();

        prop_assert_eq!(r[as_reg], expected_after);
        prop_assert_eq!(dsp.read_reg32(dddd as u8), Some(val));
        // For A0/A1, 32-bit load must sign-extend into guard bits
        if dddd == 0x7 {
            prop_assert_eq!(dsp.a0, val as i32 as i64);
        } else if dddd == 0x5 {
            prop_assert_eq!(dsp.a1, val as i32 as i64);
        }
    }

    #[test]
    fn prop_dsp_movs_w_roundtrip_and_guard_regs(
        as_code in 0u16..4,
        // Include guard regs A1G(0xD), A0G(0xF) and regular regs
        reg_idx in 0usize..10,
        mode in 0u16..4,
        val16 in any::<u16>(),
    ) {
        const REGS_ALL: [u16; 10] = [0x5, 0x7, 0x8, 0x9, 0xA, 0xB, 0xC, 0xD, 0xE, 0xF];
        let dddd = REGS_ALL[reg_idx];
        let as_reg = [4usize, 5, 2, 3][as_code as usize];

        let mut bus = Bus::new();
        let mut dsp = Dsp::default();
        let mut r = [0u32; 16];
        let base_addr: u32 = 0xA801_0800;
        r[as_reg] = base_addr;
        r[8] = 6;

        // MOVS.W load puts 16-bit value into upper half (or low byte for A0G/A1G), store writes it back
        let store_addr = if mode == 0 { base_addr - 2 } else { base_addr };
        bus.write16(store_addr, val16).unwrap();

        let load_op = 0xF400 | (as_code << 8) | (dddd << 4) | (mode << 2);
        dsp.exec_movs(load_op, &mut r, &mut bus).unwrap();

        if dddd == 0xD {
            prop_assert_eq!(dsp.a1g(), val16 as u8);
        } else if dddd == 0xF {
            prop_assert_eq!(dsp.a0g(), val16 as u8);
        } else {
            prop_assert_eq!(dsp.read_reg32(dddd as u8), Some((val16 as u32) << 16));
        }

        // Now store back to a fresh address and verify stored 16-bit value
        let dst_base: u32 = 0xA801_0900;
        let dst_addr = if mode == 0 { dst_base - 2 } else { dst_base };
        r[as_reg] = dst_base;
        let store_op = 0xF400 | (as_code << 8) | (dddd << 4) | (mode << 2) | 0x1;
        dsp.exec_movs(store_op, &mut r, &mut bus).unwrap();

        let stored = bus.read16(dst_addr).unwrap();
        if dddd == 0xD || dddd == 0xF {
            prop_assert_eq!(stored, (val16 as u8 as i8 as i16) as u16);
        } else {
            prop_assert_eq!(stored, val16);
        }
    }

    #[test]
    fn prop_dsp_xy_modulo_addressing_cycles_buffer_periodically(
        buf_words in 1usize..=16,
        x_vals in prop::collection::vec(any::<u16>(), 16),
        y_vals in prop::collection::vec(any::<u16>(), 16),
        steps in 1usize..40,
    ) {
        let mut bus = Bus::new();
        let mut dsp = Dsp::default();
        let mut r = [0u32; 16];

        let x_base: u32 = 0xE500_7000;
        let y_base: u32 = 0xE501_7000;
        for i in 0..buf_words {
            bus.write16(x_base + (i as u32) * 2, x_vals[i]).unwrap();
            bus.write16(y_base + (i as u32) * 2, y_vals[i]).unwrap();
        }

        let mod_start = 0x7000u32;
        let mod_end = mod_start + ((buf_words - 1) as u32) * 2;
        let mod_reg = (mod_end << 16) | mod_start;
        let sr = SR_DMX | SR_DMY;
        r[4] = x_base;
        r[6] = y_base;

        // 0xF00A: MOVX.W @R4+, X0 | MOVY.W @R6+, Y0 (ax=0 -> R4, ay=0 -> R6, ix=2 (+2), iy=2 (+2))
        for step in 0..steps {
            dsp.exec_xy_transfer(0xF00A, &mut r, sr, mod_reg, &mut bus).unwrap();
            let idx = step % buf_words;
            prop_assert_eq!(dsp.x0, (x_vals[idx] as u32) << 16);
            prop_assert_eq!(dsp.y0, (y_vals[idx] as u32) << 16);
            let next_idx = (step + 1) % buf_words;
            prop_assert_eq!(r[4], x_base + (next_idx as u32) * 2);
            prop_assert_eq!(r[6], y_base + (next_idx as u32) * 2);
        }
    }

    #[test]
    fn prop_disassembler_pc_relative_targets_match_sh4a_spec(
        pc in any::<u32>().prop_map(|p| p & !1),
        d8 in any::<u8>(),
        d12 in 0u16..0x1000,
        rn in 0u16..16,
    ) {
        let s8 = (d8 as i8) as i32;
        let s12 = (((d12 as i16) << 4) >> 4) as i32;

        // Branch with 8-bit signed displacement: pc + 4 + s8 * 2
        let br8_target = pc.wrapping_add(4).wrapping_add((s8 * 2) as u32);
        for (prefix, mnem) in [(0x8900u16, "bt"), (0x8B00, "bf"), (0x8D00, "bt/s"), (0x8F00, "bf/s")] {
            let text = disassemble(prefix | (d8 as u16), pc);
            prop_assert_eq!(text, format!("{mnem} 0x{br8_target:08X}"));
        }

        // Branch with 12-bit signed displacement: pc + 4 + s12 * 2
        let br12_target = pc.wrapping_add(4).wrapping_add((s12 * 2) as u32);
        prop_assert_eq!(disassemble(0xA000 | d12, pc), format!("bra 0x{br12_target:08X}"));
        prop_assert_eq!(disassemble(0xB000 | d12, pc), format!("bsr 0x{br12_target:08X}"));

        // LDRS / LDRE: pc + 4 + d8 * 2
        let rep_target = pc.wrapping_add(4).wrapping_add((d8 as u32) * 2);
        prop_assert_eq!(disassemble(0x8C00 | (d8 as u16), pc), format!("ldrs 0x{rep_target:08X}"));
        prop_assert_eq!(disassemble(0x8E00 | (d8 as u16), pc), format!("ldre 0x{rep_target:08X}"));

        // MOV.W @(disp*2, PC), Rn
        prop_assert_eq!(
            disassemble(0x9000 | (rn << 8) | (d8 as u16), pc),
            format!("mov.w @(0x{rep_target:08X}), r{rn}")
        );

        // MOV.L @(disp*4, PC), Rn and MOVA @(disp*4, PC), R0: ((pc + 4) & !3) + d8 * 4
        let l32_target = (pc.wrapping_add(4) & !3).wrapping_add((d8 as u32) * 4);
        prop_assert_eq!(
            disassemble(0xD000 | (rn << 8) | (d8 as u16), pc),
            format!("mov.l @(0x{l32_target:08X}), r{rn}")
        );
        prop_assert_eq!(
            disassemble(0xC700 | (d8 as u16), pc),
            format!("mova @(0x{l32_target:08X}), r0")
        );
    }
}

#[test]
fn disassembler_all_65536_opcodes_never_panic() {
    for op in 0u16..=u16::MAX {
        let s = disassemble(op, 0xA000_1234);
        assert!(!s.is_empty(), "Empty disassembly for 0x{op:04X}");
    }
}

// ============================================================================
// 2. Savestate Corruption, Atomicity, and Post-Import Safety
// ============================================================================

#[derive(Clone, Debug)]
enum BlobMutation {
    Truncate(usize),
    Append(Vec<u8>),
    /// Offsets relative to start (`from_end = false`) or end (`from_end = true`) so mutations
    /// concentrate on structured header/CPU/MMU/peripheral fields rather than bulk RAM.
    FlipBytes(Vec<(bool, usize, u8)>),
    OverwriteSlice {
        from_end: bool,
        offset: usize,
        bytes: Vec<u8>,
    },
    ArbitraryRaw(Vec<u8>),
    ValidHeaderPlusJunk(Vec<u8>),
}

fn arb_blob_mutation() -> impl Strategy<Value = BlobMutation> {
    prop_oneof![
        3 => (0usize..620_000).prop_map(BlobMutation::Truncate),
        2 => prop::collection::vec(any::<u8>(), 1..32).prop_map(BlobMutation::Append),
        // Focus flips on header+CPU/DSP (first 512 bytes) and MMU+peripherals (last 6 KiB)
        5 => prop::collection::vec(
            (
                any::<bool>(),
                prop_oneof![
                    4 => 0usize..512,
                    4 => 0usize..6144,
                    1 => 0usize..620_000,
                ],
                any::<u8>(),
            ),
            1..16
        ).prop_map(BlobMutation::FlipBytes),
        3 => (
            any::<bool>(),
            prop_oneof![0usize..512, 0usize..6144],
            prop::collection::vec(any::<u8>(), 1..16)
        ).prop_map(|(from_end, offset, bytes)| BlobMutation::OverwriteSlice { from_end, offset, bytes }),
        2 => prop::collection::vec(any::<u8>(), 0..256).prop_map(BlobMutation::ArbitraryRaw),
        2 => prop::collection::vec(any::<u8>(), 0..256).prop_map(BlobMutation::ValidHeaderPlusJunk),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn prop_savestate_corruption_atomic_and_safe_to_step(mutation in arb_blob_mutation()) {
        // Build a realistic baseline savestate from a running machine
        let mut src = Machine::new();
        src.load_test_rom();
        src.step_cycles(1024);
        let valid_blob = src.export_state();

        let mutated = match mutation {
            BlobMutation::Truncate(n) => valid_blob[..n.min(valid_blob.len())].to_vec(),
            BlobMutation::Append(extra) => {
                let mut b = valid_blob.clone();
                b.extend_from_slice(&extra);
                b
            }
            BlobMutation::FlipBytes(flips) => {
                let mut b = valid_blob.clone();
                let len = b.len();
                for (from_end, off, xor) in flips {
                    let idx = if from_end {
                        len - 1 - (off % len)
                    } else {
                        off % len
                    };
                    b[idx] ^= xor;
                }
                b
            }
            BlobMutation::OverwriteSlice {
                from_end,
                offset,
                bytes,
            } => {
                let mut b = valid_blob.clone();
                let len = b.len();
                let start = if from_end {
                    len.saturating_sub(1 + (offset % len))
                } else {
                    offset % len
                };
                for (i, byte) in bytes.into_iter().enumerate() {
                    if start + i < len {
                        b[start + i] = byte;
                    }
                }
                b
            }
            BlobMutation::ArbitraryRaw(raw) => raw,
            BlobMutation::ValidHeaderPlusJunk(junk) => {
                let mut b = Vec::with_capacity(12 + junk.len());
                b.extend_from_slice(&valid_blob[..12]); // valid MAGIC + VERSION
                b.extend_from_slice(&junk);
                b
            }
        };

        let mut dst = Machine::new();
        dst.load_test_rom();
        dst.step_cycles(256);
        let before_blob = dst.export_state();

        match dst.import_state(&mutated) {
            Err(_) => {
                // Atomicity invariant: failed import MUST leave dst completely untouched
                let after_blob = dst.export_state();
                prop_assert_eq!(after_blob, before_blob, "Failed import_state mutated target machine");
            }
            Ok(()) => {
                // Post-import safety invariant: any accepted savestate must step, render, and re-export without panicking
                let _ = dst.cpu_hz();
                let mut fb = [0u8; 1024];
                dst.copy_framebuffer(&mut fb);
                dst.step_cycles(64);
                dst.copy_framebuffer(&mut fb);
                let re_exported = dst.export_state();
                prop_assert!(re_exported.len() >= 12);
                prop_assert_eq!(dst.cpu.sr & !SR_ALLOWED_MASK, 0);
                prop_assert_eq!(dst.cpu.dsp.a0, Dsp::sext40(dst.cpu.dsp.a0));
                prop_assert_eq!(dst.cpu.dsp.a1, Dsp::sext40(dst.cpu.dsp.a1));
            }
        }
    }
}

// ============================================================================
// 3. RTC Civil Calendar Oracle, BCD Round-Trips, ADJ, and Alarm Semantics
// ============================================================================

/// Howard Hinnant's proleptic Gregorian days-from-civil algorithm (independent oracle).
fn days_from_civil(y: i64, m: u8, d: u8) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = m as u64;
    let d = d as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// Howard Hinnant's civil-from-days inverse algorithm.
fn civil_from_days(z: i64) -> (u16, u8, u8) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y as u16, m as u8, d as u8)
}

type RtcDateTime = (u16, u8, u8, u8, u8, u8, u8);

fn oracle_add_seconds(
    (year, month, day, weekday, hour, min, sec): RtcDateTime,
    delta_secs: u64,
) -> RtcDateTime {
    let total_sec = (hour as u64) * 3600 + (min as u64) * 60 + (sec as u64) + delta_secs;
    let add_days = (total_sec / 86_400) as i64;
    let rem = total_sec % 86_400;
    let new_hour = (rem / 3600) as u8;
    let new_min = ((rem % 3600) / 60) as u8;
    let new_sec = (rem % 60) as u8;
    let new_wd = ((weekday as u64 + add_days as u64) % 7) as u8;
    let (ny, nm, nd) = civil_from_days(days_from_civil(year as i64, month, day) + add_days);
    (ny, nm, nd, new_wd, new_hour, new_min, new_sec)
}

fn oracle_days_in_month(year: u16, month: u8) -> u8 {
    let start = days_from_civil(year as i64, month, 1);
    let (ny, nm) = if month == 12 {
        (year as i64 + 1, 1)
    } else {
        (year as i64, month + 1)
    };
    (days_from_civil(ny, nm, 1) - start) as u8
}

fn arb_rtc_start() -> impl Strategy<Value = RtcDateTime> {
    let year = prop_oneof![
        // Bias toward leap-year & century edge cases alongside arbitrary years
        3 => prop_oneof![Just(1900u16), Just(1999), Just(2000), Just(2024), Just(2025), Just(2100), Just(2400), Just(9998)],
        3 => 1900u16..=9998,
    ];
    let month = prop_oneof![
        2 => prop_oneof![Just(2u8), Just(4), Just(12)],
        3 => 1u8..=12,
    ];
    (year, month).prop_flat_map(|(y, m)| {
        let dim = oracle_days_in_month(y, m);
        let day = prop_oneof![
            2 => Just(dim),
            1 => Just(dim.saturating_sub(1).max(1)),
            2 => 1u8..=dim,
        ];
        let hour = prop_oneof![2 => Just(23u8), 2 => 0u8..24];
        let min = prop_oneof![2 => Just(59u8), 2 => 0u8..60];
        let sec = prop_oneof![2 => Just(59u8), 2 => 0u8..60];
        (Just(y), Just(m), day, 0u8..7, hour, min, sec)
    })
}

fn to_bcd_u8(v: u8) -> u8 {
    ((v / 10) << 4) | (v % 10)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn prop_rtc_calendar_matches_civil_oracle(
        (year, month, day, weekday, hour, min, sec) in arb_rtc_start(),
        delta_secs in prop_oneof![
            4 => 1u64..=120,
            2 => 121u64..=900,
            1 => 3595u64..=3665, // crosses an hour boundary
        ],
    ) {
        let mut rtc = Rtc::new();
        rtc.set_datetime(year, month, day, weekday, hour, min, sec);

        // Use cpu_hz = 256 so 1 cycle = 1/256 s (256 cycles = 1 exact second) and ticking
        // large deltas stays fast while exercising the exact 256 Hz divider & advance_second().
        let mut rem = delta_secs;
        while rem > 0 {
            let chunk_secs = rem.min(100_000);
            rtc.tick((chunk_secs * 256) as u32, 256);
            rem -= chunk_secs;
        }

        let (ey, em, ed, ewd, eh, emin, esec) =
            oracle_add_seconds((year, month, day, weekday, hour, min, sec), delta_secs);
        prop_assert_eq!(
            (rtc.year, rtc.month, rtc.day, rtc.weekday, rtc.hour, rtc.min, rtc.sec),
            (ey, em, ed, ewd, eh, emin, esec),
            "RTC diverged from civil calendar oracle after +{}s",
            delta_secs
        );
        // Verify BCD MMIO readback matches
        prop_assert_eq!(rtc.read8(0x02), to_bcd_u8(esec));
        prop_assert_eq!(rtc.read8(0x04), to_bcd_u8(emin));
        prop_assert_eq!(rtc.read8(0x06), to_bcd_u8(eh));
        prop_assert_eq!(rtc.read8(0x08), ewd);
        prop_assert_eq!(rtc.read8(0x0A), to_bcd_u8(ed));
        prop_assert_eq!(rtc.read8(0x0C), to_bcd_u8(em));
        let exp_yr_bcd = ((to_bcd_u8((ey / 100) as u8) as u16) << 8) | (to_bcd_u8((ey % 100) as u8) as u16);
        prop_assert_eq!(rtc.read16(0x0E), exp_yr_bcd);
    }

    #[test]
    fn prop_rtc_bcd_write_read_roundtrip(
        (year, month, day, weekday, hour, min, sec) in arb_rtc_start(),
    ) {
        let mut rtc = Rtc::new();
        let yr_bcd = ((to_bcd_u8((year / 100) as u8) as u16) << 8) | (to_bcd_u8((year % 100) as u8) as u16);
        rtc.write16(0x0E, yr_bcd);
        rtc.write8(0x0C, to_bcd_u8(month));
        rtc.write8(0x0A, to_bcd_u8(day));
        rtc.write8(0x08, weekday);
        rtc.write8(0x06, to_bcd_u8(hour));
        rtc.write8(0x04, to_bcd_u8(min));
        rtc.write8(0x02, to_bcd_u8(sec));

        prop_assert_eq!(
            (rtc.year, rtc.month, rtc.day, rtc.weekday, rtc.hour, rtc.min, rtc.sec),
            (year, month, day, weekday, hour, min, sec)
        );
    }

    #[test]
    fn prop_rtc_adj_rounds_to_nearest_minute(
        (year, month, day, weekday, hour, min, sec) in arb_rtc_start(),
        sub_ticks in 0u32..255,
    ) {
        let mut rtc = Rtc::new();
        rtc.set_datetime(year, month, day, weekday, hour, min, sec);
        rtc.tick(sub_ticks, 256); // advance sub-second divider without rolling second

        // Trigger ADJ (bit 2) while keeping START=1
        rtc.write8(0x1E, 0x05);
        prop_assert_eq!(rtc.rcr2 & 0x04, 0, "ADJ bit must auto-clear");
        prop_assert_eq!((rtc.sub256, rtc.r64cnt, rtc.cycle_acc), (0, 0, 0));

        let expected = if sec >= 30 {
            oracle_add_seconds((year, month, day, weekday, hour, min, sec), (60 - sec) as u64)
        } else {
            (year, month, day, weekday, hour, min, 0)
        };
        prop_assert_eq!(
            (rtc.year, rtc.month, rtc.day, rtc.weekday, rtc.hour, rtc.min, rtc.sec),
            expected
        );
    }

    #[test]
    fn prop_rtc_alarm_matches_iff_all_enabled_fields_match(
        (year, month, day, weekday, hour, min, sec) in arb_rtc_start(),
        enables in prop::array::uniform6(any::<bool>()),
        mismatches in prop::array::uniform6(any::<bool>()),
        aie in any::<bool>(),
    ) {
        let mut rtc = Rtc::new();
        rtc.set_datetime(year, month, day, weekday, hour, min, sec);

        // Compute the exact post-1-second state so we can program matching or intentionally mismatched alarm fields
        let (_ny, nm, nd, nwd, nh, nmin, nsec) =
            oracle_add_seconds((year, month, day, weekday, hour, min, sec), 1);

        let target_vals = [
            to_bcd_u8(nsec),
            to_bcd_u8(nmin),
            to_bcd_u8(nh),
            nwd,
            to_bcd_u8(nd),
            to_bcd_u8(nm),
        ];
        let offsets = [0x10u32, 0x12, 0x14, 0x16, 0x18, 0x1A];

        let mut any_enabled = false;
        let mut all_matched = true;
        for i in 0..6 {
            let val = if mismatches[i] {
                (target_vals[i] ^ 0x01) & 0x7F
            } else {
                target_vals[i] & 0x7F
            };
            let reg = if enables[i] {
                any_enabled = true;
                if val != target_vals[i] {
                    all_matched = false;
                }
                0x80 | val
            } else {
                val
            };
            rtc.write8(offsets[i], reg);
        }

        // Clear CF/AF and configure AIE
        rtc.write8(0x1C, if aie { 0x08 } else { 0x00 });
        rtc.tick(256, 256); // +1 second

        let expect_af = any_enabled && all_matched;
        prop_assert_eq!((rtc.read8(0x1C) & 0x01) != 0, expect_af);
        prop_assert_eq!(rtc.is_alarm_irq_pending(), expect_af && aie);
        prop_assert_ne!(rtc.read8(0x1C) & 0x80, 0, "CF must set on 1-second rollover");

        // Writing 1 to AF/CF must NOT clear them; writing 0 MUST clear them
        rtc.write8(0x1C, 0x81 | if aie { 0x08 } else { 0 });
        prop_assert_eq!((rtc.read8(0x1C) & 0x01) != 0, expect_af);
        prop_assert_ne!(rtc.read8(0x1C) & 0x80, 0);

        rtc.write8(0x1C, if aie { 0x08 } else { 0 });
        prop_assert_eq!(rtc.read8(0x1C) & 0x81, 0);
        prop_assert!(!rtc.is_alarm_irq_pending());
    }
}

// ============================================================================
// 4. I-Cache + O-Cache + Bus Coherence State Machine (Self-Modifying Code)
// ============================================================================

/// Same 4-way aliasing set-0 addresses + 512 KiB mirror + set-1 line used to stress O-Cache.
const ICACHE_TEST_BASES: [u32; 7] = [
    0x0800_0000, // set 0, tag A
    0x0800_2000, // set 0, tag B
    0x0800_4000, // set 0, tag C
    0x0800_6000, // set 0, tag D
    0x0800_8000, // set 0, tag E (forces 4-way eviction)
    0x0808_0000, // 512 KiB mirror of 0x0800_0000 (distinct physical tag!)
    0x0800_0020, // set 1
];

#[derive(Clone, Copy, Debug)]
enum CacheSpace {
    P0,
    P1,
    P2,
}

impl CacheSpace {
    fn vaddr(self, paddr: u32) -> u32 {
        match self {
            CacheSpace::P0 => paddr,
            CacheSpace::P1 => paddr | 0x8000_0000,
            CacheSpace::P2 => paddr | 0xA000_0000,
        }
    }
}

#[derive(Clone, Debug)]
enum IcacheTransition {
    Fetch16 {
        space: CacheSpace,
        base_idx: usize,
        off: u8,
    },
    WriteCode16 {
        space: CacheSpace,
        base_idx: usize,
        off: u8,
        val: u16,
    },
    Ocbwb {
        space: CacheSpace,
        base_idx: usize,
    },
    Ocbp {
        space: CacheSpace,
        base_idx: usize,
    },
    Icbi {
        space: CacheSpace,
        base_idx: usize,
    },
    IcacheAssocInval {
        base_idx: usize,
        keep_valid: bool,
    },
    SetCcr {
        ice: bool,
        ici: bool,
        oce: bool,
        wt: bool,
        oci: bool,
    },
}

#[derive(Clone, Debug, Default)]
struct RefLine {
    valid: bool,
    dirty: bool,
    tag: u32,
    data: [u8; 32],
}

#[derive(Clone, Debug)]
struct IcacheBusRef {
    ram: Vec<u8>,
    icache: [[RefLine; 4]; 2],
    icache_next: [usize; 2],
    ocache: [[RefLine; 4]; 2],
    ocache_next: [usize; 2],
    ice: bool,
    oce: bool,
    wt: bool,
}

impl IcacheBusRef {
    fn new() -> Self {
        Self {
            ram: vec![0; RAM_SIZE],
            icache: Default::default(),
            icache_next: [0; 2],
            ocache: Default::default(),
            ocache_next: [0; 2],
            ice: true,
            oce: true,
            wt: false,
        }
    }

    fn set_idx(paddr: u32) -> usize {
        ((paddr >> 5) & 0xFF) as usize
    }

    fn tag(paddr: u32) -> u32 {
        paddr & 0x1FFF_E000
    }

    fn ram_off(paddr: u32) -> usize {
        ((paddr - 0x0800_0000) as usize) % RAM_SIZE
    }

    fn fill_line(&self, line_paddr: u32) -> [u8; 32] {
        let off = Self::ram_off(line_paddr);
        let mut buf = [0u8; 32];
        buf.copy_from_slice(&self.ram[off..off + 32]);
        buf
    }

    fn flush_line(&mut self, line_paddr: u32, data: &[u8; 32]) {
        let off = Self::ram_off(line_paddr);
        self.ram[off..off + 32].copy_from_slice(data);
    }

    fn find_way(sets: &[[RefLine; 4]; 2], set: usize, tag: u32) -> Option<usize> {
        sets[set].iter().position(|l| l.valid && l.tag == tag)
    }

    fn alloc_icache(&mut self, paddr: u32) -> usize {
        let set = Self::set_idx(paddr);
        let tag = Self::tag(paddr);
        if let Some(w) = Self::find_way(&self.icache, set, tag) {
            return w;
        }
        let way = if let Some(empty) = self.icache[set].iter().position(|l| !l.valid) {
            empty
        } else {
            let w = self.icache_next[set];
            self.icache_next[set] = (w + 1) & 3;
            w
        };
        let filled = self.fill_line(paddr & !0x1F);
        self.icache[set][way] = RefLine {
            valid: true,
            dirty: false,
            tag,
            data: filled,
        };
        way
    }

    fn alloc_ocache(&mut self, paddr: u32) -> usize {
        let set = Self::set_idx(paddr);
        let tag = Self::tag(paddr);
        if let Some(w) = Self::find_way(&self.ocache, set, tag) {
            return w;
        }
        let way = if let Some(empty) = self.ocache[set].iter().position(|l| !l.valid) {
            empty
        } else {
            let w = self.ocache_next[set];
            self.ocache_next[set] = (w + 1) & 3;
            w
        };
        if self.ocache[set][way].valid && self.ocache[set][way].dirty {
            let victim_paddr = self.ocache[set][way].tag | ((set as u32) << 5);
            let data = self.ocache[set][way].data;
            self.flush_line(victim_paddr, &data);
        }
        let filled = self.fill_line(paddr & !0x1F);
        self.ocache[set][way] = RefLine {
            valid: true,
            dirty: false,
            tag,
            data: filled,
        };
        way
    }

    fn fetch16(&mut self, space: CacheSpace, paddr: u32) -> u16 {
        let cacheable = !matches!(space, CacheSpace::P2);
        if cacheable && self.ice {
            let set = Self::set_idx(paddr);
            let off = (paddr & 0x1F) as usize;
            let way = self.alloc_icache(paddr);
            let d = &self.icache[set][way].data;
            u16::from_be_bytes([d[off], d[off + 1]])
        } else {
            let off = Self::ram_off(paddr);
            u16::from_be_bytes([self.ram[off], self.ram[(off + 1) % RAM_SIZE]])
        }
    }

    fn write16(&mut self, space: CacheSpace, paddr: u32, val: u16) {
        let bytes = val.to_be_bytes();
        let (cacheable, cb) = match space {
            CacheSpace::P0 => (true, !self.wt),
            CacheSpace::P1 => (true, false),
            CacheSpace::P2 => (false, false),
        };
        if cacheable && self.oce {
            if cb {
                let set = Self::set_idx(paddr);
                let off = (paddr & 0x1F) as usize;
                let way = self.alloc_ocache(paddr);
                self.ocache[set][way].data[off..off + 2].copy_from_slice(&bytes);
                self.ocache[set][way].dirty = true;
                return;
            }
            let set = Self::set_idx(paddr);
            let tag = Self::tag(paddr);
            if let Some(way) = Self::find_way(&self.ocache, set, tag) {
                let off = (paddr & 0x1F) as usize;
                self.ocache[set][way].data[off..off + 2].copy_from_slice(&bytes);
            }
        }
        let off = Self::ram_off(paddr);
        self.ram[off] = bytes[0];
        self.ram[(off + 1) % RAM_SIZE] = bytes[1];
    }

    fn ocbwb(&mut self, paddr: u32) {
        let set = Self::set_idx(paddr);
        let tag = Self::tag(paddr);
        if let Some(way) = Self::find_way(&self.ocache, set, tag)
            && self.ocache[set][way].dirty
        {
            let line_paddr = tag | ((set as u32) << 5);
            let data = self.ocache[set][way].data;
            self.flush_line(line_paddr, &data);
            self.ocache[set][way].dirty = false;
        }
    }

    fn ocbp(&mut self, paddr: u32) {
        let set = Self::set_idx(paddr);
        let tag = Self::tag(paddr);
        if let Some(way) = Self::find_way(&self.ocache, set, tag) {
            if self.ocache[set][way].dirty {
                let line_paddr = tag | ((set as u32) << 5);
                let data = self.ocache[set][way].data;
                self.flush_line(line_paddr, &data);
            }
            self.ocache[set][way].valid = false;
            self.ocache[set][way].dirty = false;
        }
    }

    fn icbi(&mut self, paddr: u32) {
        let set = Self::set_idx(paddr);
        let tag = Self::tag(paddr);
        if let Some(way) = Self::find_way(&self.icache, set, tag) {
            self.icache[set][way].valid = false;
            self.icache[set][way].dirty = false;
        }
    }

    fn icache_assoc_inval(&mut self, paddr: u32, keep_valid: bool) {
        let set = Self::set_idx(paddr);
        let tag = Self::tag(paddr);
        if let Some(way) = Self::find_way(&self.icache, set, tag)
            && !keep_valid
        {
            self.icache[set][way].valid = false;
            self.icache[set][way].dirty = false;
        }
    }

    fn inval_icache_all(&mut self) {
        for s in &mut self.icache {
            for l in s.iter_mut() {
                l.valid = false;
                l.dirty = false;
            }
        }
        self.icache_next = [0; 2];
    }

    fn inval_ocache_all(&mut self) {
        for s in &mut self.ocache {
            for l in s.iter_mut() {
                l.valid = false;
                l.dirty = false;
            }
        }
        self.ocache_next = [0; 2];
    }
}

fn arb_cache_space() -> impl Strategy<Value = CacheSpace> {
    prop_oneof![
        Just(CacheSpace::P0),
        Just(CacheSpace::P1),
        Just(CacheSpace::P2)
    ]
}

struct IcacheSm;

impl ReferenceStateMachine for IcacheSm {
    type State = IcacheBusRef;
    type Transition = IcacheTransition;

    fn init_state() -> BoxedStrategy<Self::State> {
        Just(IcacheBusRef::new()).boxed()
    }

    fn transitions(_state: &Self::State) -> BoxedStrategy<Self::Transition> {
        let base = 0..ICACHE_TEST_BASES.len();
        let off16 = (0u8..16).prop_map(|x| x * 2);
        prop_oneof![
            5 => (arb_cache_space(), base.clone(), off16.clone())
                .prop_map(|(space, base_idx, off)| IcacheTransition::Fetch16 { space, base_idx, off }),
            5 => (arb_cache_space(), base.clone(), off16, any::<u16>())
                .prop_map(|(space, base_idx, off, val)| IcacheTransition::WriteCode16 { space, base_idx, off, val }),
            2 => (arb_cache_space(), base.clone())
                .prop_map(|(space, base_idx)| IcacheTransition::Ocbwb { space, base_idx }),
            2 => (arb_cache_space(), base.clone())
                .prop_map(|(space, base_idx)| IcacheTransition::Ocbp { space, base_idx }),
            3 => (arb_cache_space(), base.clone())
                .prop_map(|(space, base_idx)| IcacheTransition::Icbi { space, base_idx }),
            2 => (base, any::<bool>())
                .prop_map(|(base_idx, keep_valid)| IcacheTransition::IcacheAssocInval { base_idx, keep_valid }),
            1 => (any::<bool>(), any::<bool>(), any::<bool>(), any::<bool>(), any::<bool>())
                .prop_map(|(ice, ici, oce, wt, oci)| IcacheTransition::SetCcr { ice, ici, oce, wt, oci }),
        ]
        .boxed()
    }

    fn apply(mut state: Self::State, t: &Self::Transition) -> Self::State {
        match *t {
            IcacheTransition::Fetch16 {
                space,
                base_idx,
                off,
            } => {
                let _ = state.fetch16(space, ICACHE_TEST_BASES[base_idx] + off as u32);
            }
            IcacheTransition::WriteCode16 {
                space,
                base_idx,
                off,
                val,
            } => {
                state.write16(space, ICACHE_TEST_BASES[base_idx] + off as u32, val);
            }
            IcacheTransition::Ocbwb { space, base_idx } => {
                if !matches!(space, CacheSpace::P2) {
                    state.ocbwb(ICACHE_TEST_BASES[base_idx]);
                }
            }
            IcacheTransition::Ocbp { space, base_idx } => {
                if !matches!(space, CacheSpace::P2) {
                    state.ocbp(ICACHE_TEST_BASES[base_idx]);
                }
            }
            IcacheTransition::Icbi { space, base_idx } => {
                if !matches!(space, CacheSpace::P2) {
                    state.icbi(ICACHE_TEST_BASES[base_idx]);
                }
            }
            IcacheTransition::IcacheAssocInval {
                base_idx,
                keep_valid,
            } => {
                state.icache_assoc_inval(ICACHE_TEST_BASES[base_idx], keep_valid);
            }
            IcacheTransition::SetCcr {
                ice,
                ici,
                oce,
                wt,
                oci,
            } => {
                if oci {
                    state.inval_ocache_all();
                }
                if ici {
                    state.inval_icache_all();
                }
                state.ice = ice;
                state.oce = oce;
                state.wt = wt;
            }
        }
        state
    }
}

struct IcacheSut {
    bus: Bus,
}

impl StateMachineTest for IcacheSut {
    type SystemUnderTest = Self;
    type Reference = IcacheSm;

    fn init_test(_ref_state: &IcacheBusRef) -> Self {
        let mut bus = Bus::new();
        // Enable both ICE (bit 8) and OCE (bit 0)
        bus.write32(0xFF00_001C, 0x0000_0101).unwrap();
        Self { bus }
    }

    fn apply(mut state: Self, ref_state: &IcacheBusRef, t: IcacheTransition) -> Self {
        match t {
            IcacheTransition::Fetch16 {
                space,
                base_idx,
                off,
            } => {
                let paddr = ICACHE_TEST_BASES[base_idx] + off as u32;
                let got = state.bus.fetch16(space.vaddr(paddr)).unwrap();
                let mut ref_copy = ref_state.clone();
                let exp = ref_copy.fetch16(space, paddr);
                assert_eq!(
                    got, exp,
                    "fetch16 mismatch at {space:?} 0x{paddr:08X}: got 0x{got:04X}, exp 0x{exp:04X}"
                );
            }
            IcacheTransition::WriteCode16 {
                space,
                base_idx,
                off,
                val,
            } => {
                let vaddr = space.vaddr(ICACHE_TEST_BASES[base_idx] + off as u32);
                state.bus.write16(vaddr, val).unwrap();
            }
            IcacheTransition::Ocbwb { space, base_idx } => {
                state
                    .bus
                    .ocbwb(space.vaddr(ICACHE_TEST_BASES[base_idx]))
                    .unwrap();
            }
            IcacheTransition::Ocbp { space, base_idx } => {
                state
                    .bus
                    .ocbp(space.vaddr(ICACHE_TEST_BASES[base_idx]))
                    .unwrap();
            }
            IcacheTransition::Icbi { space, base_idx } => {
                state
                    .bus
                    .icbi(space.vaddr(ICACHE_TEST_BASES[base_idx]))
                    .unwrap();
            }
            IcacheTransition::IcacheAssocInval {
                base_idx,
                keep_valid,
            } => {
                let paddr = ICACHE_TEST_BASES[base_idx];
                let set = (paddr >> 5) & 0xFF;
                let addr = 0xF000_0000 | (set << 5) | 0x08;
                let val = (paddr & 0x1FFF_E000) | if keep_valid { 1 } else { 0 };
                state.bus.write32(addr, val).unwrap();
            }
            IcacheTransition::SetCcr {
                ice,
                ici,
                oce,
                wt,
                oci,
            } => {
                let mut ccr = 0u32;
                if oce {
                    ccr |= 1 << 0;
                }
                if wt {
                    ccr |= 1 << 1;
                }
                if oci {
                    ccr |= 1 << 3;
                }
                if ice {
                    ccr |= 1 << 8;
                }
                if ici {
                    ccr |= 1 << 11;
                }
                state.bus.write32(0xFF00_001C, ccr).unwrap();
            }
        }
        state
    }

    fn check_invariants(state: &Self, ref_state: &IcacheBusRef) {
        // Backing RAM matches on all tracked lines
        for &base in &ICACHE_TEST_BASES {
            let off = IcacheBusRef::ram_off(base);
            assert_eq!(
                &state.bus.ram[off..off + 32],
                &ref_state.ram[off..off + 32],
                "Backing RAM diverged at 0x{base:08X}"
            );
        }
        // Self-modifying-code coherence check on a clone: after O-Cache purge + I-Cache invalidate,
        // fetching via P0 MUST match uncached P2 RAM on every tracked word.
        let mut bus_c = state.bus.clone();
        let mut ref_c = ref_state.clone();
        for &base in &ICACHE_TEST_BASES {
            bus_c.ocbp(base).unwrap();
            bus_c.icbi(base).unwrap();
            ref_c.ocbp(base);
            ref_c.icbi(base);
            for off in (0u32..32).step_by(2) {
                let paddr = base + off;
                let p0 = bus_c.fetch16(paddr).unwrap();
                let p2 = bus_c.fetch16(paddr | 0xA000_0000).unwrap();
                let exp = ref_c.fetch16(CacheSpace::P0, paddr);
                assert_eq!(p0, p2, "Post-sync P0 != P2 at 0x{paddr:08X}");
                assert_eq!(p0, exp, "Post-sync P0 != ref at 0x{paddr:08X}");
            }
        }
    }
}

prop_state_machine! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn mbt_icache_bus_coherence(sequential 1..40 => IcacheSut);
}

// ============================================================================
// 5. CPG Clock Frequency Bounds & Divider Monotonicity
// ============================================================================

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn prop_cpg_frequency_bounds_kick_autoclear_and_monotone_dividers(
        frqcr in any::<u32>(),
        pllcr in any::<u32>(),
        fllfrq in any::<u32>(),
        ifc_a in 0u32..8,
        ifc_b in 0u32..8,
    ) {
        let mut cpg = Cpg::new();
        cpg.write32(0xA415_0024, pllcr);
        cpg.write32(0xA415_0050, fllfrq);
        cpg.write32(0xA415_0000, frqcr);

        // KICK bit 31 auto-clears, LSTATS always reads 0
        prop_assert_eq!(cpg.read32(0xA415_0000), frqcr & !0x8000_0000);
        prop_assert_eq!(cpg.read32(0xA415_0060), 0);

        let cpu_hz = cpg.cpu_hz();
        let pphi_hz = cpg.pphi_hz();
        prop_assert!((CRYSTAL_HZ as u32..=MAX_CPU_HZ).contains(&cpu_hz));
        prop_assert!((CRYSTAL_HZ as u32..=MAX_PPHI_HZ).contains(&pphi_hz));

        // Larger IFC divider code (0..=7 => /2../256) must yield <= CPU frequency
        let (lo_div, hi_div) = if ifc_a <= ifc_b { (ifc_a, ifc_b) } else { (ifc_b, ifc_a) };
        let base_frqcr = frqcr & !(0xF << 20);
        cpg.write32(0xA415_0000, base_frqcr | (lo_div << 20));
        let fast_hz = cpg.cpu_hz();
        cpg.write32(0xA415_0000, base_frqcr | (hi_div << 20));
        let slow_hz = cpg.cpu_hz();
        prop_assert!(
            fast_hz >= slow_hz,
            "Larger divider {} gave faster clock ({}) than {} ({})",
            hi_div,
            slow_hz,
            lo_div,
            fast_hz
        );
    }
}
