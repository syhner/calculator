use proptest::prelude::*;
use sh7305::Machine;

// ============================================================================
// 12. CPU Control-Flow, Exceptions, Delay Slots, Repeat Loops, MOVLI/MOVCO
// ============================================================================

#[derive(Clone, Debug)]
enum CtrlScenario {
    /// Delayed branch (`BRA`, `BSR`, `JMP`, `JSR`, `RTS`, `BT/S`, `BF/S`) with a slot-illegal op in its delay slot.
    SlotIllegal {
        branch_kind: u8,
        illegal_slot_op: u16,
    },
    /// Delayed branch whose delay slot causes an Address Error (`MOV.L` at odd address).
    FaultInDelaySlot { branch_kind: u8 },
    /// `RTE` returning from kernel mode (RB=1, MD=1, BL=1) to user mode (MD=0, RB=0, BL=0)
    /// while executing a kernel-only read/STC in the `RTE` delay slot.
    RteKernelSlotThenUser { target_user_op: u16, flip_rb: bool },
    /// `RTE` whose delay slot faults (unaligned `MOV.L`) -> exception handler must NOT drop `SR` to `SSR`!
    RteSlotFault,
    /// `TRAPA #imm` with prior `MOVLI.L` -> verifies `TRA`, `EXPEVT=0x160`, `SPC=pc+2`, `ll_active` cleared.
    TrapaClearsLl { imm: u8 },
    /// SH4AL-DSP `LDRS`/`LDRE`/`SETRC` repeat loop with varying body length (1..=3) and count (0..=5).
    RepeatLoop { count: u8, body_len: usize },
    /// `SLEEP` woken by pending IRQ with `SR.BL` = 0 or 1 and varying `SR.IMASK` vs IRQ priority.
    SleepWakeup { bl: bool, imask: u8, irq_prio: u8 },
    /// `LDC Rm, SR` bank-switching invariant (`R0..R7` <-> `R0_BANK..R7_BANK`).
    BankSwitch {
        r0_b0: u32,
        r0_b1: u32,
        flips: Vec<bool>,
    },
}

fn arb_ctrl_scenario() -> impl Strategy<Value = CtrlScenario> {
    let slot_illegal_op = prop_oneof![
        Just(0xA000u16), // BRA
        Just(0xB000u16), // BSR
        Just(0x000Bu16), // RTS
        Just(0x002Bu16), // RTE
        Just(0x412Bu16), // JMP @R1
        Just(0x410Bu16), // JSR @R1
        Just(0xC301u16), // TRAPA #1
        Just(0xC701u16), // MOVA @(4,PC), R0
        Just(0x9001u16), // MOV.W @(2,PC), R0
        Just(0xD001u16), // MOV.L @(4,PC), R0
        Just(0x8901u16), // BT
        Just(0x8B01u16), // BF
        Just(0x8D01u16), // BT/S
        Just(0x8F01u16), // BF/S
    ];
    prop_oneof![
        3 => (0u8..7, slot_illegal_op).prop_map(|(branch_kind, illegal_slot_op)| CtrlScenario::SlotIllegal { branch_kind, illegal_slot_op }),
        2 => (0u8..4).prop_map(|branch_kind| CtrlScenario::FaultInDelaySlot { branch_kind }),
        2 => (prop_oneof![Just(0x0009u16), Just(0x001Bu16), Just(0x0002u16)], any::<bool>())
            .prop_map(|(target_user_op, flip_rb)| CtrlScenario::RteKernelSlotThenUser { target_user_op, flip_rb }),
        2 => Just(CtrlScenario::RteSlotFault),
        2 => any::<u8>().prop_map(|imm| CtrlScenario::TrapaClearsLl { imm }),
        3 => (0u8..=5, 1usize..=3).prop_map(|(count, body_len)| CtrlScenario::RepeatLoop { count, body_len }),
        3 => (any::<bool>(), 0u8..16, 1u8..16).prop_map(|(bl, imask, irq_prio)| CtrlScenario::SleepWakeup { bl, imask, irq_prio }),
        2 => (any::<u32>(), any::<u32>(), prop::collection::vec(any::<bool>(), 1..10))
            .prop_map(|(r0_b0, r0_b1, flips)| CtrlScenario::BankSwitch { r0_b0, r0_b1, flips }),
    ]
}

fn write_ops_ram(m: &mut Machine, base: u32, ops: &[u16]) {
    for (i, &op) in ops.iter().enumerate() {
        m.bus.write16(base + (i as u32) * 2, op).unwrap();
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn mbt_cpu_control_flow_and_exceptions(scenario in arb_ctrl_scenario()) {
        let mut m = Machine::new();
        let code_base: u32 = 0xA801_0000; // P2 uncached RAM
        let vbr_base: u32 = 0xA801_1000;
        m.cpu.vbr = vbr_base;
        // Put NOP at VBR+0x100 and VBR+0x600 so we can stop immediately on entry
        write_ops_ram(&mut m, vbr_base + 0x100, &[0x0009, 0x0009]);
        write_ops_ram(&mut m, vbr_base + 0x600, &[0x0009, 0x0009]);
        // Start in kernel mode, RB=0, BL=0, IMASK=0
        m.cpu.set_sr(0x4000_0000);
        m.cpu.pc = code_base;

        match scenario {
            CtrlScenario::SlotIllegal { branch_kind, illegal_slot_op } => {
                // Prepare branch instruction (always taken!) at code_base, followed by illegal_slot_op
                m.cpu.set_t(true);
                m.cpu.r[1] = code_base + 0x20;
                m.cpu.pr = code_base + 0x20;
                let branch_op = match branch_kind {
                    0 => 0xA00E, // BRA +0x20
                    1 => 0xB00E, // BSR +0x20
                    2 => 0x412B, // JMP @R1
                    3 => 0x410B, // JSR @R1
                    4 => 0x000B, // RTS
                    5 => 0x8D0E, // BT/S +0x20 (T=1)
                    _ => {
                        m.cpu.set_t(false);
                        0x8F0E // BF/S +0x20 (T=0)
                    }
                };
                write_ops_ram(&mut m, code_base, &[branch_op, illegal_slot_op, 0x0009]);
                m.step_instruction(); // executes branch -> enters delay slot
                m.step_instruction(); // executes illegal_slot_op -> must trap!
                prop_assert_eq!(m.cpu.pc, vbr_base + 0x100, "Slot illegal must vector to VBR+0x100");
                prop_assert_eq!(m.bus.expevt, 0x1A0, "Slot illegal EXPEVT must be 0x1A0");
                prop_assert_eq!(m.cpu.spc, code_base, "Slot illegal SPC must be branch_pc");
                prop_assert_ne!(m.cpu.sr & 0x7000_0000, 0);
            }
            CtrlScenario::FaultInDelaySlot { branch_kind } => {
                m.cpu.r[1] = code_base + 0x20;
                m.cpu.r[2] = 0xA801_0001; // odd address -> MOV.L @R2, R0 raises AddressError
                m.cpu.pr = code_base + 0x20;
                let branch_op = match branch_kind {
                    0 => 0xA00E, // BRA
                    1 => 0xB00E, // BSR
                    2 => 0x412B, // JMP @R1
                    _ => 0x000B, // RTS
                };
                write_ops_ram(&mut m, code_base, &[branch_op, 0x6022, 0x0009]); // 0x6022 = MOV.L @R2, R0
                m.step_instruction();
                m.step_instruction();
                prop_assert_eq!(m.cpu.pc, vbr_base + 0x100);
                prop_assert_eq!(m.bus.expevt, 0x0E0, "Read address error EXPEVT must be 0x0E0");
                prop_assert_eq!(m.bus.tea, 0xA801_0001);
                prop_assert_eq!(m.cpu.spc, code_base, "Fault in delay slot must report SPC = branch_pc");
            }
            CtrlScenario::RteKernelSlotThenUser { target_user_op, flip_rb } => {
                // Place user code in P0 RAM (0x0801_0040, MMU disabled) so user mode can fetch it
                let user_pc: u32 = 0x0801_0040;
                write_ops_ram(&mut m, 0xA801_0040, &[target_user_op, 0x0009]);
                // Verified live on SH7305 silicon: RTE loads SR = SSR immediately (so delay slot
                // executes in SSR's mode/bank), while the delay-slot instruction FETCH stays privileged.
                // Kernel code: RTE; ADD #1, R3 (unprivileged op fetched from P2 kernel space!)
                write_ops_ram(&mut m, code_base, &[0x002B, 0x7301, 0x0009]);
                let init_sr = 0x5000_0000 | if flip_rb { 0x2000_0000 } else { 0 };
                m.cpu.set_sr(init_sr);
                m.cpu.spc = user_pc;
                m.cpu.ssr = 0x0000_0000; // user mode (MD=0, RB=0, BL=0)
                m.cpu.r[3] = 0x100;
                m.cpu.r_bank[3] = 0x200;
                m.step_instruction(); // RTE -> loads SR=0 immediately (flips to Bank 0 if flip_rb!)
                prop_assert_eq!(m.cpu.sr, 0x0000_0000);
                m.step_instruction(); // ADD #1, R3 fetched in kernel mode, executed in Bank 0 user mode!
                prop_assert_eq!(m.cpu.pc, user_pc, "RTE must jump to SPC after delay slot");
                // Because SR=SSR took effect on RTE, ADD #1, R3 modified Bank 0 R3!
                let expected_b0_r3 = if flip_rb { 0x201 } else { 0x101 };
                prop_assert_eq!(m.cpu.r[3], expected_b0_r3, "RTE delay slot must execute in SSR's register bank");

                // Now execute target_user_op in user mode!
                m.step_instruction();
                if target_user_op == 0x0009 {
                    prop_assert_eq!(m.cpu.pc, user_pc + 2);
                } else {
                    // Privileged SLEEP (0x001B) or STC SR, R0 (0x0002) must trap with EXPEVT=0x180!
                    prop_assert_eq!(m.cpu.pc, vbr_base + 0x100);
                    prop_assert_eq!(m.bus.expevt, 0x180);
                    prop_assert_eq!(m.cpu.spc, user_pc);
                    prop_assert_eq!(m.cpu.ssr, 0x0000_0000);
                }
            }
            CtrlScenario::RteSlotFault => {
                // Verified live on SH7305 silicon: RTE loads SR=SSR (MD=0) immediately, so a
                // privileged op (STC SR, R0) in the RTE delay slot traps as Slot Illegal (0x1A0)!
                m.cpu.spc = 0x0801_0040;
                m.cpu.ssr = 0x0000_0000;
                write_ops_ram(&mut m, code_base, &[0x002B, 0x0002]); // RTE; STC SR, R0
                m.step_instruction(); // RTE
                m.step_instruction(); // STC SR, R0 in user mode -> Slot Illegal (0x1A0)!
                prop_assert_eq!(m.cpu.pc, vbr_base + 0x100);
                prop_assert_eq!(m.bus.expevt, 0x1A0);
                prop_assert_eq!(m.cpu.spc, code_base);
                prop_assert_eq!(m.cpu.ssr, 0x0000_0000);
                // Step one instruction inside exception handler: SR MUST be kernel mode
                m.step_instruction();
                prop_assert_ne!(m.cpu.sr & 0x4000_0000, 0);
            }
            CtrlScenario::TrapaClearsLl { imm } => {
                // MOVLI.L @R2, R0; TRAPA #imm; MOVCO.L R0, @R2 (in handler: check T after MOVCO!)
                m.cpu.r[2] = 0xA801_0200;
                m.bus.write32(0xA801_0200, 0x1234_5678).unwrap();
                write_ops_ram(&mut m, code_base, &[0x0263, 0xC300 | (imm as u16), 0x0009]);
                write_ops_ram(&mut m, vbr_base + 0x100, &[0x0273, 0x0009]); // MOVCO.L R0, @R2 in handler
                m.step_instruction(); // MOVLI.L -> ll_active = true
                prop_assert!(m.cpu.ll_active);
                m.step_instruction(); // TRAPA #imm -> clears ll_active!
                prop_assert!(!m.cpu.ll_active, "TRAPA must clear ll_active");
                prop_assert_eq!(m.bus.expevt, 0x160);
                prop_assert_eq!(m.bus.tra, (imm as u32) << 2);
                prop_assert_eq!(m.cpu.spc, code_base + 4);
                prop_assert_eq!(m.cpu.pc, vbr_base + 0x100);
                m.step_instruction(); // MOVCO.L in handler must fail (T=0)!
                prop_assert!(!m.cpu.t_bit(), "MOVCO.L after TRAPA must fail with T=0");
            }
            CtrlScenario::RepeatLoop { count, body_len } => {
                // Build: LDRS loop_start; LDRE loop_end; SETRC R1; NOP; NOP; <body_len × ADD #1, R2>; NOP
                // Note: SH4AL-DSP SETRC has 2-insn arming delay, so 2 NOPs before loop ensures arming completes.
                let mut ops = Vec::new();
                // 0x8C02 = LDRS @(pc+4 + 2*2) = pc+8 -> wait: let's load RS/RE directly via cpu fields + SETRC!
                // 0x4114 = SETRC R1
                ops.push(0x4114);
                ops.push(0x0009); // arming delay 1
                ops.push(0x0009); // arming delay 2
                let loop_start = code_base + (ops.len() as u32) * 2;
                ops.extend(std::iter::repeat_n(0x7201, body_len)); // ADD #1, R2
                let loop_end = loop_start + ((body_len - 1) as u32) * 2;
                let after_loop = loop_end + 2;
                ops.push(0x0009); // sentinel after loop
                write_ops_ram(&mut m, code_base, &ops);

                // SH4AL-DSP SETRC requires SR.DSP = 1 (verified on SH7305 silicon)
                m.cpu.set_sr(0x4000_1000);
                m.cpu.rs = loop_start;
                m.cpu.re = loop_end;
                m.cpu.r[1] = count as u32;
                m.cpu.r[2] = 0;

                for _ in 0..100 {
                    if m.cpu.pc == after_loop {
                        break;
                    }
                    m.step_instruction();
                }
                prop_assert_eq!(m.cpu.pc, after_loop, "Repeat loop did not terminate at after_loop");
                // count == 0 executes body once (no repeat); count >= 1 executes body `count` times!
                let expected_adds = (count.max(1) as u32) * (body_len as u32);
                prop_assert_eq!(
                    m.cpu.r[2], expected_adds,
                    "Repeat loop count mismatch (count={}, body_len={})",
                    count, body_len
                );
                // Verified live on SH7305 silicon (repeat-re & lrui-ocache probes):
                // - SETRC with count == 0 sets RC=0 and RF=(RS==RE ? 3 : 2) without clearing RF.
                // - SETRC with count >= 1 (RE[0]==0, RF>=2) clears RF and leaves RC=1 upon exit.
                if count == 0 {
                    let expected_rf = if body_len == 1 { 0x0C } else { 0x08 };
                    prop_assert_eq!(m.cpu.sr & 0x0FFF_000C, expected_rf);
                } else {
                    prop_assert_eq!(m.cpu.sr & 0x0FFF_000C, 0x0001_0000);
                }
            }
            CtrlScenario::SleepWakeup { bl, imask, irq_prio } => {
                // Put SLEEP at code_base, NOP at code_base+2
                write_ops_ram(&mut m, code_base, &[0x001B, 0x0009]);
                let sr = 0x4000_0000 | if bl { 0x1000_0000 } else { 0 } | ((imask as u32) << 4);
                m.cpu.set_sr(sr);
                m.step_instruction(); // executes SLEEP
                prop_assert!(m.cpu.sleeping);

                // Configure TMU0 IRQ (0x400) with priority `irq_prio` and raise it
                m.bus.intc.write16(0xA408_0000, (irq_prio as u16) << 12);
                m.bus.intc.write8(0xA408_00D0, 1 << 4); // unmask TMU0
                m.bus.intc.raise(0x400);
                m.cpu.check_interrupt(&mut m.bus);

                if irq_prio > imask {
                    prop_assert!(!m.cpu.sleeping, "Unmasked IRQ above IMASK must wake CPU from SLEEP (even when BL=1)");
                    prop_assert_eq!(m.cpu.pc, vbr_base + 0x600);
                    prop_assert_eq!(m.bus.intevt, 0x400);
                    prop_assert_eq!(m.cpu.spc, code_base + 2);
                } else {
                    prop_assert!(m.cpu.sleeping, "IRQ <= IMASK must NOT wake CPU from SLEEP");
                    prop_assert_eq!(m.cpu.pc, code_base + 2);
                }
            }
            CtrlScenario::BankSwitch { r0_b0, r0_b1, flips } => {
                m.cpu.set_sr(0x4000_0000); // MD=1, RB=0
                m.cpu.r[0] = r0_b0;
                m.cpu.r_bank[0] = r0_b1;
                for want_rb in flips {
                    let sr = 0x4000_0000 | if want_rb { 0x2000_0000 } else { 0 };
                    m.cpu.set_sr(sr);
                    prop_assert_eq!(m.cpu.r[0], if want_rb { r0_b1 } else { r0_b0 });
                    prop_assert_eq!(m.cpu.r_bank[0], if want_rb { r0_b0 } else { r0_b1 });
                }
            }
        }
    }

    #[test]
    fn mbt_savestate_mid_delay_slot_and_repeat_loop(split_step in 1usize..18) {
        // Program exercising: BRA delay slot, MOVLI/MOVCO, SETRC repeat loop, RTE delay slot
        let mut orig = Machine::new();
        let base: u32 = 0xA801_0000;
        let ops: &[u16] = &[
            0x0263, // 0: MOVLI.L @R2, R0  (sets ll_active=true)
            0xA001, // 1: BRA +6 (skips op 3, jumps to op 4)
            0x7301, // 2: ADD #1, R3 (delay slot!)
            0x737F, // 3: ADD #127, R3 (skipped!)
            0x0273, // 4: MOVCO.L R0, @R2 (checks ll_active survived savestate!)
            0x4114, // 5: SETRC R1 (count=3, arms repeat_arm_delay=3)
            0x0009, // 6: NOP (arming 1)
            0x0009, // 7: NOP (arming 2)
            0x7401, // 8: ADD #1, R4 (RS = RE, runs 3 times!)
            0x002B, // 9: RTE (sets pending_rte_sr = SSR!)
            0x7501, // 10: ADD #1, R5 (RTE delay slot!)
            0xAFFE, // 11: BRA -2 (spin cleanly at target of RTE)
            0x0009, // 12: NOP (delay slot of spin)
        ];
        write_ops_ram(&mut orig, base, ops);
        orig.bus.write32(0xA801_0200, 0xCAFE_BABE).unwrap();
        orig.cpu.set_sr(0x7000_10F0); // MD=1, RB=1, BL=1, DSP=1, IMASK=15
        orig.cpu.pc = base;
        orig.cpu.r[1] = 3;
        orig.cpu.r[2] = 0xA801_0200;
        orig.cpu.rs = base + 8 * 2;
        orig.cpu.re = base + 8 * 2;
        orig.cpu.spc = base + 11 * 2;
        orig.cpu.ssr = 0x4000_0000; // flips RB=1->0 and BL=1->0 after RTE delay slot!

        for _ in 0..split_step {
            orig.step_instruction();
        }
        let blob = orig.export_state();
        let mut restored = Machine::new();
        restored.bus.write32(0xA801_0200, 0xCAFE_BABE).unwrap();
        restored.import_state(&blob).unwrap();

        for _ in 0..25 {
            orig.step_instruction();
            restored.step_instruction();
            prop_assert_eq!(orig.cpu.pc, restored.cpu.pc);
            prop_assert_eq!(orig.cpu.sr, restored.cpu.sr);
            prop_assert_eq!(orig.cpu.r, restored.cpu.r);
            prop_assert_eq!(orig.cpu.r_bank, restored.cpu.r_bank);
            prop_assert_eq!(orig.cpu.ll_active, restored.cpu.ll_active);
        }
        // Final sanity assertions that the whole control-flow program produced the exact expected results
        prop_assert_eq!(orig.cpu.r_bank[3], 1, "BRA delay slot should have run exactly once");
        prop_assert_eq!(orig.cpu.r_bank[4], 3, "Repeat loop should have run 3 times");
        // RTE immediately flipped RB 1->0, so ADD #1, R5 in the RTE delay slot updated Bank 0 R5!
        prop_assert_eq!(orig.cpu.r[5], 1, "RTE delay slot should have run in Bank 0 after RB flipped");
    }
}
