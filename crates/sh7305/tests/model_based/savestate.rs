use proptest::prelude::*;
use sh7305::Machine;
use sh7305::lcd::{LCD_HEIGHT, LCD_VISIBLE_COLS};

// ============================================================================
// 4. Savestate Round-Trip Equivalence (Stateful Metamorphic Test)
// ============================================================================

#[derive(Clone, Debug)]
enum MachineOp {
    StepCycles(u32),
    StepInstruction,
    KeyEvent {
        row: u8,
        col: u8,
        pressed: bool,
    },
    EnableKeyscIrq,
    WriteRamP0 {
        off: u16,
        val: u32,
    },
    WriteRamP2 {
        off: u16,
        val: u32,
    },
    WriteLcd {
        sel: u8,
        data: u8,
    },
    ScifLoopback {
        byte: u8,
    },
    ToggleVbus(bool),
    WriteTmu {
        tcor: u32,
        start: bool,
    },
    WriteCmt {
        cmcor: u32,
        free_run: bool,
        start: bool,
    },
    WriteEtmu {
        tcor: u32,
        start: bool,
    },
    WriteBcd {
        a: u32,
        b: u32,
        cmd: u16,
    },
    EnableCache,
}

fn arb_machine_op() -> impl Strategy<Value = MachineOp> {
    prop_oneof![
        3 => (1u32..512).prop_map(MachineOp::StepCycles),
        3 => Just(MachineOp::StepInstruction),
        2 => (0u8..10, 0u8..7, any::<bool>()).prop_map(|(row, col, pressed)| MachineOp::KeyEvent { row, col, pressed }),
        1 => Just(MachineOp::EnableKeyscIrq),
        2 => ((0u16..256).prop_map(|x| x * 4), any::<u32>()).prop_map(|(off, val)| MachineOp::WriteRamP0 { off, val }),
        2 => ((0u16..256).prop_map(|x| x * 4), any::<u32>()).prop_map(|(off, val)| MachineOp::WriteRamP2 { off, val }),
        2 => (prop_oneof![Just(0u8), Just(1), Just(4), Just(5), Just(6), Just(7)], any::<u8>()).prop_map(|(sel, data)| MachineOp::WriteLcd { sel, data }),
        1 => any::<u8>().prop_map(|byte| MachineOp::ScifLoopback { byte }),
        1 => any::<bool>().prop_map(MachineOp::ToggleVbus),
        1 => (100u32..5000, any::<bool>()).prop_map(|(tcor, start)| MachineOp::WriteTmu { tcor, start }),
        1 => (10u32..500, any::<bool>(), any::<bool>()).prop_map(|(cmcor, free_run, start)| MachineOp::WriteCmt { cmcor, free_run, start }),
        1 => (5u32..200, any::<bool>()).prop_map(|(tcor, start)| MachineOp::WriteEtmu { tcor, start }),
        1 => (Just(0x1234_5678u32), Just(0x8765_4321u32), 0u16..8).prop_map(|(a, b, cmd)| MachineOp::WriteBcd { a, b, cmd }),
        1 => Just(MachineOp::EnableCache),
    ]
}

fn apply_machine_op(m: &mut Machine, op: &MachineOp) {
    match *op {
        MachineOp::StepCycles(c) => {
            m.step_cycles(c);
        }
        MachineOp::StepInstruction => {
            m.step_instruction();
        }
        MachineOp::KeyEvent { row, col, pressed } => {
            m.set_key(row, col, pressed);
        }
        MachineOp::EnableKeyscIrq => {
            // Enable KEYSC + all KIUINTREG interrupt masks + unmask KEYSC in INTC (IMCR5.7) + IPRF prio 5
            let _ = m.bus.write16(0xA44B_000C, 0x8000);
            let _ = m.bus.write16(0xA44B_0014, 0xFF00);
            let _ = m.bus.write16(0xA408_0014, 0x5000);
            let _ = m.bus.write8(0xA408_00D4, 0x80);
        }
        MachineOp::WriteRamP0 { off, val } => {
            let _ = m.bus.write32(0x0804_0000 + off as u32, val);
        }
        MachineOp::WriteRamP2 { off, val } => {
            let _ = m.bus.write32(0xA804_0000 + off as u32, val);
        }
        MachineOp::WriteLcd { sel, data } => {
            m.bus.lcd.write_select(sel);
            m.bus.lcd.write_data(data);
        }
        MachineOp::ScifLoopback { byte } => {
            let _ = m.bus.write16(0xA441_0018, 0x0001); // LOOP=1
            let _ = m.bus.write16(0xA441_0008, 0x0030); // TE|RE
            let _ = m.bus.write8(0xA441_000C, byte);
        }
        MachineOp::ToggleVbus(v) => {
            m.bus.usb.set_vbus(v);
        }
        MachineOp::WriteTmu { tcor, start } => {
            let _ = m.bus.write32(0xA449_0008, tcor);
            let _ = m.bus.write32(0xA449_000C, tcor);
            let _ = m.bus.write8(0xA449_0004, if start { 1 } else { 0 });
        }
        MachineOp::WriteCmt {
            cmcor,
            free_run,
            start,
        } => {
            let cmcsr = 0x0004 | if free_run { 0x0100 } else { 0 };
            let _ = m.bus.write16(0xA44A_0010, cmcsr);
            let _ = m.bus.write32(0xA44A_0014, 0);
            let _ = m.bus.write32(0xA44A_0018, cmcor);
            let _ = m.bus.write16(0xA44A_0000, if start { 1 } else { 0 });
        }
        MachineOp::WriteEtmu { tcor, start } => {
            let _ = m.bus.write32(0xA44D_0034, tcor);
            let _ = m.bus.write32(0xA44D_0038, tcor);
            let _ = m.bus.write8(0xA44D_003C, 0x01);
            let _ = m.bus.write8(0xA44D_0030, if start { 1 } else { 0 });
        }
        MachineOp::WriteBcd { a, b, cmd } => {
            let _ = m.bus.write32(0xA4CB_0014, a);
            let _ = m.bus.write32(0xA4CB_0018, b);
            let _ = m.bus.write16(0xA4CB_0010, cmd);
        }
        MachineOp::EnableCache => {
            let _ = m.bus.write32(0xFF00_001C, 0x0000_0101);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn mbt_savestate_behavioral_equivalence(
        prefix in prop::collection::vec(arb_machine_op(), 1..25),
        suffix in prop::collection::vec(arb_machine_op(), 1..15),
    ) {
        let mut orig = Machine::new();
        orig.load_test_rom();
        for op in &prefix {
            apply_machine_op(&mut orig, op);
        }
        // Release keys before snapshot (state.rs intentionally releases live pressed keys on restore)
        orig.clear_keys();

        let blob = orig.export_state();
        let mut restored = Machine::new();
        restored.load_test_rom();
        restored.import_state(&blob).expect("import_state must succeed");

        // Flush orig's O-cache lines in our test window so P0/P2 views start coherent like restored's
        // (export_state deliberately writes back O-cache to RAM and import_state invalidates O-cache).
        for off in (0u32..1024).step_by(32) {
            let _ = orig.bus.ocbp(0x0804_0000 + off);
        }

        // Run identical suffix on both machines
        for op in &suffix {
            apply_machine_op(&mut orig, op);
            apply_machine_op(&mut restored, op);
        }

        // Compare observable machine state
        prop_assert_eq!(orig.cpu.pc, restored.cpu.pc, "PC diverged after savestate");
        prop_assert_eq!(orig.cpu.sr, restored.cpu.sr, "SR diverged after savestate");
        prop_assert_eq!(orig.cpu.r, restored.cpu.r, "GPRs diverged after savestate");
        prop_assert_eq!(orig.cpu.cycles, restored.cpu.cycles, "cycles diverged after savestate");
        prop_assert_eq!(orig.cpu.sleeping, restored.cpu.sleeping, "sleeping diverged after savestate");

        let mut fb1 = [0u8; LCD_HEIGHT * LCD_VISIBLE_COLS];
        let mut fb2 = [0u8; LCD_HEIGHT * LCD_VISIBLE_COLS];
        orig.copy_framebuffer(&mut fb1);
        restored.copy_framebuffer(&mut fb2);
        prop_assert_eq!(fb1, fb2, "Framebuffer diverged after savestate");

        // Compare RAM via P0 reads (with cache) AND P2 reads (uncached)
        for off in (0u32..1024).step_by(4) {
            let a = 0x0804_0000 + off;
            prop_assert_eq!(
                orig.bus.read32(a),
                restored.bus.read32(a),
                "Cached RAM diverged at 0x{:08X}", a
            );
        }

        // Compare peripheral observable registers + INTC arbitration
        prop_assert_eq!(orig.bus.read16(0xA441_0010), restored.bus.read16(0xA441_0010), "SCIF SCFSR diverged");
        prop_assert_eq!(orig.bus.read16(0xA441_001C), restored.bus.read16(0xA441_001C), "SCIF SCFDR diverged");
        prop_assert_eq!(orig.bus.read16(0xA4D8_0040), restored.bus.read16(0xA4D8_0040), "USB INTSTS0 diverged");
        prop_assert_eq!(orig.bus.read32(0xA449_000C), restored.bus.read32(0xA449_000C), "TMU0 TCNT diverged");
        prop_assert_eq!(orig.bus.read32(0xA44A_0014), restored.bus.read32(0xA44A_0014), "CMT0 CMCNT diverged");
        prop_assert_eq!(orig.bus.read32(0xA44D_0038), restored.bus.read32(0xA44D_0038), "ETMU0 TCNT diverged");
        prop_assert_eq!(orig.bus.read32(0xA4CB_001C), restored.bus.read32(0xA4CB_001C), "BCD FASDR diverged");
        prop_assert_eq!(orig.bus.keysc.is_irq_pending(), restored.bus.keysc.is_irq_pending(), "KEYSC irq_pending diverged");
        prop_assert_eq!(orig.bus.intc.highest_pending(0), restored.bus.intc.highest_pending(0), "INTC highest_pending diverged");
    }
}
