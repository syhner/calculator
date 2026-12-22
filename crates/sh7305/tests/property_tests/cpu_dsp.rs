use proptest::prelude::*;
use sh7305::Machine;
use sh7305::bus::Bus;
use sh7305::cpu::{SR_BL, SR_DSP, SR_MD, SR_RB};
use sh7305::disasm::disassemble;
use sh7305::dsp::{Dsp, SR_DMX, SR_DMY};

use crate::SR_ALLOWED_MASK;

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
