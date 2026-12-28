use std::path::PathBuf;

use proptest::prelude::*;
use sh7305::Machine;
use sh7305::asm::Asm;
use sh7305::bus::MmioAudit;
use sh7305::debug::CASIO_SYSCALL_DISPATCH;
use sh7305::hle::{G1A_ENTRY_VADDR, pack_minimal_g1a};

/// Builds a compact SH-4A ROM that exercises ALU loops, TMU0/ETMU0/CMT0/RTC/KEYSC MMIO reads and
/// writes, `LDC SR` (toggling `SR.BL`/`SR.IMASK`), `SLEEP`, and an unmasked TMU0 interrupt handler.
fn build_timer_irq_program(
    tmu_tcnt: u32,
    tmu_tcor: u32,
    use_sleep: bool,
    toggle_bl: bool,
) -> Vec<u8> {
    let mut a = Asm::new_auto_flush();
    // Place VBR at 0x8800_1000 and install TMU0 ISR at VBR+0x600 (0x8800_1600) by copying from ROM.
    a.mov_l_lit(0, 0x8800_1000);
    a.emit(0x402E); // ldc r0, vbr

    // Copy ISR words from ROM label "isr" to 0x8800_1600
    a.mov_l_label(1, "isr");
    a.mov_l_lit(2, 0x8800_1600);
    a.mov_imm(3, 16);
    a.label("copy_loop");
    a.mov_l_load_postinc(1, 0);
    a.mov_l_store(0, 2);
    a.add_imm(2, 4);
    a.dt(3);
    a.bf("copy_loop");

    // Zero counters at 0x8800_0200 (ISR count) and 0x8800_0204 (sampled TCNT sum)
    a.mov_l_lit(10, 0x8800_0200);
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 10, 0);
    a.mov_l_store_disp(0, 10, 1);

    // Unmask TMU0 in INTC (IPRA prio 5, IMCR4 bit 4)
    a.mov_l_lit(1, 0xA408_0000);
    a.mov_l_lit(0, 0x5000);
    a.mov_w_store(0, 1);
    a.mov_l_lit(1, 0xA408_00D0);
    a.mov_imm(0, 0x10);
    a.mov_b_store(0, 1);

    // Start CMT0 (Pphi/8, free-running) so we also test polling a non-IRQ timer mid-chunk
    a.mov_l_lit(1, 0xA44A_0010);
    a.mov_l_lit(0, 0x0104);
    a.mov_w_store(0, 1);
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 1, 1);
    a.mov_l_lit(0, 50);
    a.mov_l_store_disp(0, 1, 2);
    a.mov_l_lit(1, 0xA44A_0000);
    a.mov_imm(0, 1);
    a.mov_w_store(0, 1);

    // Configure TMU0: Pphi/4, UNIE=1, TCOR, TCNT, start
    a.mov_l_lit(1, 0xA449_0000);
    a.mov_l_lit(0, tmu_tcor);
    a.mov_l_store_disp(0, 1, 2); // TCOR0 (+0x08)
    a.mov_l_lit(0, tmu_tcnt);
    a.mov_l_store_disp(0, 1, 3); // TCNT0 (+0x0C)
    a.mov_l_lit(2, 0xA449_0010);
    a.mov_imm(0, 0x20); // Pphi/4, UNIE=1
    a.mov_w_store(0, 2);
    a.mov_l_lit(2, 0xA449_0004);
    a.mov_imm(0, 1);
    a.mov_b_store(0, 2); // TSTR.STR0 = 1

    // Unblock interrupts: SR = MD=1, RB=0, BL=0, IMASK=0
    a.mov_l_lit(0, 0x4000_0000);
    a.ldc_sr(0);

    // Main loop: mix pure ALU work, optional SR.BL toggling, timer reads, and optional SLEEP
    a.mov_imm(7, 0);
    a.label("main_loop");
    a.add_imm(7, 1);
    if toggle_bl {
        a.mov_l_lit(0, 0x5000_0000); // BL=1
        a.ldc_sr(0);
        a.nop();
        a.nop();
        a.nop();
        a.mov_l_lit(0, 0x4000_0000); // BL=0
        a.ldc_sr(0);
    }
    // Pure ALU stretch that spans chunk boundaries
    a.mov_imm(6, 20);
    a.label("alu_spin");
    a.add_reg(6, 7);
    a.dt(6);
    a.bf("alu_spin");

    // Read TMU0 TCNT and CMT0 CMCNT and fold into RAM[0x8800_0204]
    a.mov_l_lit(1, 0xA449_000C);
    a.mov_l_load(1, 2);
    a.mov_l_lit(1, 0xA44A_0014);
    a.mov_l_load(1, 3);
    a.add_reg(3, 2);
    a.mov_l_load_disp(10, 1, 0);
    a.add_reg(2, 0);
    a.mov_l_store_disp(0, 10, 1);

    if use_sleep {
        a.emit(0x001B); // SLEEP
    }
    a.bra("main_loop");
    a.nop();
    a.flush_lits_raw();

    // ISR copied to 0x8800_1600 (position-independent via literal pool)
    a.label("isr");
    // Clear TMU0 UNF (write 0x0020 to 0xA449_0010) and increment RAM[0x8800_0200]
    a.mov_l_lit(1, 0xA449_0010);
    a.mov_imm(0, 0x20);
    a.mov_w_store(0, 1);
    a.mov_l_lit(1, 0x8800_0200);
    a.mov_l_load(1, 0);
    a.add_imm(0, 1);
    a.mov_l_store(0, 1);
    a.rte();
    a.nop();
    a.flush_lits_raw();

    a.finish(0xA000_0000)
}

/// Runs `step_instruction` until `m.cpu.cycles >= target_cycles` and returns elapsed cycles.
fn step_single_until(m: &mut Machine, target_cycles: u64) {
    while m.cpu.cycles < target_cycles && !m.cpu.halted {
        m.step_instruction();
    }
}

// Runs `step_cycles` across arbitrary random chunk budgets while keeping exact cycle parity
// with `step_single_until` (using `step_cycles` and aligning on the returned cycle count).
proptest! {
    #![proptest_config(ProptestConfig { cases: 48, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn prop_step_cycles_matches_step_instruction_exactly(
        tmu_tcnt in 1u32..40,
        tmu_tcor in 2u32..60,
        use_sleep in any::<bool>(),
        toggle_bl in any::<bool>(),
        budgets in prop::collection::vec(1u32..512, 2..16),
    ) {
        let rom = build_timer_irq_program(tmu_tcnt, tmu_tcor, use_sleep, toggle_bl);

        let mut batched = Machine::new();
        batched.load_rom(&rom);

        let mut single = batched.clone();

        for &b in &budgets {
            let done = batched.step_cycles(b);
            let target = single.cpu.cycles + (done as u64);
            step_single_until(&mut single, target);

            prop_assert_eq!(
                batched.cpu.cycles,
                single.cpu.cycles,
                "cycle count diverged (budget={})",
                b
            );
            prop_assert_eq!(
                batched.export_state(),
                single.export_state(),
                "batched step_cycles diverged from step_instruction (tcnt={}, tcor={}, sleep={}, toggle_bl={})",
                tmu_tcnt,
                tmu_tcor,
                use_sleep,
                toggle_bl
            );
        }
    }

    #[test]
    fn prop_hle_step_cycles_matches_step_instruction_exactly(
        budgets in prop::collection::vec(1u32..8000, 2..10),
        press_key_at in 0usize..10,
    ) {
        let emit_sc = |a: &mut Asm, id: u32| {
            a.mov_l_lit(2, CASIO_SYSCALL_DISPATCH);
            a.mov_l_lit(0, id);
            a.jsr(2);
            a.nop();
        };

        let mut a = Asm::new_auto_flush();
        a.sts_l_pr_push(15);
        a.mov_l_lit(10, 0x0810_0400);
        a.mov_imm(0, 0);
        a.mov_l_store_disp(0, 10, 0);

        // Install & start 1ms timer callback
        a.mov_imm(4, 0);
        a.mov_l_label(5, "cb");
        a.mov_imm(6, 1);
        emit_sc(&mut a, 0x0118); // Timer_Install
        a.mov_reg(0, 4);
        emit_sc(&mut a, 0x0119); // Timer_Start

        // Poll RTC_GetTicks a few times separated by ALU work
        a.mov_imm(9, 4);
        a.label("poll");
        a.mov_imm(8, 30);
        a.label("spin");
        a.dt(8);
        a.bf("spin");
        emit_sc(&mut a, 0x003B); // RTC_GetTicks
        a.mov_l_store_disp(0, 10, 1);
        a.dt(9);
        a.bf("poll");

        // Block in GetKey
        a.mov_reg(10, 4);
        a.add_imm(4, 8);
        emit_sc(&mut a, 0x090F);

        a.lds_l_pr_pop(15);
        a.rts();
        a.nop();
        a.flush_lits_raw();

        a.label("cb");
        a.mov_l_lit(1, 0x0810_0400);
        a.mov_l_load(1, 0);
        a.add_imm(0, 1);
        a.mov_l_store(0, 1);
        a.rts();
        a.nop();
        a.flush_lits_raw();

        let g1a = pack_minimal_g1a(b"@HLEDET", &a.finish(G1A_ENTRY_VADDR));
        let mut batched = Machine::new();
        batched.load_g1a(&g1a).unwrap();
        let mut single = batched.clone();

        for (idx, &b) in budgets.iter().enumerate() {
            if idx == press_key_at {
                batched.set_key(1, 2, true);
                single.set_key(1, 2, true);
            }
            let done = batched.step_cycles(b);
            let target = single.cpu.cycles + (done as u64);
            step_single_until(&mut single, target);

            prop_assert_eq!(batched.cpu.cycles, single.cpu.cycles);
            prop_assert_eq!(
                batched.export_state(),
                single.export_state(),
                "HLE step_cycles diverged from step_instruction at step {}",
                idx
            );
        }
    }

    #[test]
    fn prop_debugger_observers_do_not_alter_machine_state(
        tmu_tcnt in 1u32..32,
        tmu_tcor in 2u32..48,
        use_sleep in any::<bool>(),
        budgets in prop::collection::vec(1u32..512, 2..12),
    ) {
        let rom = build_timer_irq_program(tmu_tcnt, tmu_tcor, use_sleep, true);

        let mut plain = Machine::new();
        plain.load_rom(&rom);

        let mut observed = plain.clone();
        observed.debug.trace_enabled = true;
        observed.set_profiler_enabled(true);
        observed.add_breakpoint(0xDEAD_BEE0); // never hit, forces active debug loop
        observed.bus.audit = Some(Box::new(MmioAudit::default()));

        for &b in &budgets {
            let d1 = plain.step_cycles(b);
            let (d2, reason) = observed.run_cycles_debug(b);
            prop_assert!(!reason.is_stop(), "unexpected debug stop: {:?}", reason);
            prop_assert_eq!(d1, d2, "debugger changed cycle budget consumption");
            prop_assert_eq!(
                plain.export_state(),
                observed.export_state(),
                "enabling debugger trace/profiler/audit altered architectural machine state"
            );
        }
    }
}

/// Fills all volatile RAM regions with a deterministic non-zero pattern before running,
/// catching uninitialized-memory assumptions across boot and add-in execution.
fn poison_volatile_ram(m: &mut Machine, mode: u8) {
    let mut state = 0x9E37_79B9_7F4A_7C15u64 ^ (mode as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let mut fill = |buf: &mut [u8]| match mode {
        0 => buf.fill(0xFF),
        1 => buf.fill(0xAA),
        _ => {
            for b in buf.iter_mut() {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                *b = state as u8;
            }
        }
    };
    fill(&mut m.bus.ram);
    fill(&mut m.bus.xram);
    fill(&mut m.bus.yram);
    fill(&mut m.bus.ilram);
    fill(&mut m.bus.rsram);
    fill(&mut m.bus.sq);
}

#[test]
fn messy_power_on_ram_boots_test_rom_and_bundled_addins_cleanly() {
    for mode in 0u8..3 {
        let mut m = Machine::new();
        m.load_test_rom();
        poison_volatile_ram(&mut m, mode);
        m.step_cycles(300_000);
        assert!(
            m.cpu.last_illegal.is_none(),
            "mode={mode}: illegal opcode on Test ROM: {:X?}",
            m.cpu.last_illegal
        );
        assert!(!m.cpu.halted, "mode={mode}: Test ROM halted unexpectedly");
    }

    let addins_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../web/public/addins");
    for name in ["ascii.g1a", "fx-mines.g1a", "timer.g1a"] {
        let path = addins_dir.join(name);
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        for mode in 0u8..3 {
            let mut m = Machine::new();
            poison_volatile_ram(&mut m, mode);
            m.load_g1a(&bytes).unwrap();
            let frame = m.cpu_hz() / 60;
            for _ in 0..10 {
                m.step_cycles(frame);
            }
            assert!(
                m.cpu.last_illegal.is_none(),
                "{name} mode={mode}: illegal opcode {:X?}",
                m.cpu.last_illegal
            );
            assert!(
                m.bus.expevt != 0x0E0 && m.bus.expevt != 0x100,
                "{name} mode={mode}: address error EXPEVT=0x{:X}",
                m.bus.expevt
            );
        }
    }
}

/// Source-level guardrails modeled after `ratnes/tests/test_rules.py`:
/// keeps the hardware core free of `unsafe`, host I/O/clocks, and accidental ROM commits.
#[test]
fn core_source_and_repo_guardrails() {
    let crate_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let src_dir = crate_root.join("src");

    // 1. Crate root forbids unsafe code
    let lib_rs = std::fs::read_to_string(src_dir.join("lib.rs")).unwrap();
    assert!(
        lib_rs.contains("#![forbid(unsafe_code)]"),
        "crates/sh7305/src/lib.rs must retain #![forbid(unsafe_code)]"
    );

    // 2. Pure hardware emulation modules must never use host I/O, clocks, randomness, or interior mutability.
    let pure_hw_files = [
        "lib.rs",
        "cpu.rs",
        "dsp.rs",
        "bcd.rs",
        "cache.rs",
        "cmt.rs",
        "cpg.rs",
        "etmu.rs",
        "gpio.rs",
        "intc.rs",
        "keysc.rs",
        "lcd.rs",
        "rtc.rs",
        "scif.rs",
        "state.rs",
        "tmu.rs",
        "usb.rs",
        "bus/mod.rs",
        "bus/flash.rs",
        "bus/mmio.rs",
        "bus/mmu.rs",
    ];
    let forbidden = [
        "std::fs",
        "std::io",
        "std::env",
        "std::net",
        "std::process",
        "std::thread",
        "std::time",
        "std::sync",
        "SystemTime",
        "Instant",
        "RefCell",
        "Mutex",
        "static mut",
        "println!",
        "eprintln!",
    ];

    for rel in pure_hw_files {
        let text = std::fs::read_to_string(src_dir.join(rel)).unwrap();
        // Only inspect production code before `#[cfg(test)]` / `#[cfg(kani)]`
        let prod = text
            .split("\n#[cfg(test)]")
            .next()
            .unwrap_or(&text)
            .split("\n#[cfg(kani)]")
            .next()
            .unwrap_or(&text);
        for (line_no, raw) in prod.lines().enumerate() {
            let code = raw.split("//").next().unwrap_or("");
            for pat in forbidden {
                assert!(
                    !code.contains(pat),
                    "Forbidden `{pat}` in pure hardware core {rel}:{}",
                    line_no + 1
                );
            }
        }
    }

    // 3. No proprietary .rom files tracked by git
    let repo_root = crate_root.join("../..");
    if let Ok(out) = std::process::Command::new("git")
        .args(["ls-files"])
        .current_dir(&repo_root)
        .output()
        && out.status.success()
    {
        let tracked = String::from_utf8_lossy(&out.stdout);
        for file in tracked.lines() {
            assert!(
                !file.to_ascii_lowercase().ends_with(".rom"),
                "Proprietary ROM file must never be tracked in git: {file}"
            );
        }
    }
}
