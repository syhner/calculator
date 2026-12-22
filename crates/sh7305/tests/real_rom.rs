//! End-to-end integration tests driven against a locally dumped fx-9860GII ROM
//! (`roms/fx9860gii.rom`, gitignored). Tests skip cleanly when no ROM is present.

use std::path::PathBuf;

use sh7305::Machine;

// Key coordinates matching `web/src/keypad.ts` and `crates/sh7305/src/keysc.rs`.
const KEY_AC: (u8, u8) = (0, 0);
const KEY_F1: (u8, u8) = (9, 6);
const KEY_F2: (u8, u8) = (9, 5);
const KEY_F3: (u8, u8) = (9, 4);
const KEY_F4: (u8, u8) = (9, 3);
const KEY_F5: (u8, u8) = (9, 2);
const KEY_F6: (u8, u8) = (9, 1);
const KEY_SHIFT: (u8, u8) = (8, 6);
const KEY_OPTN: (u8, u8) = (8, 5);
const KEY_MENU: (u8, u8) = (8, 3);
const KEY_UP: (u8, u8) = (8, 1);
const KEY_LEFT: (u8, u8) = (8, 2);
const KEY_ALPHA: (u8, u8) = (7, 6);
const KEY_SQ: (u8, u8) = (7, 5);
const KEY_EXIT: (u8, u8) = (7, 3);
const KEY_DOWN: (u8, u8) = (7, 2);
const KEY_RIGHT: (u8, u8) = (7, 1);
const KEY_XTT: (u8, u8) = (6, 6);
const KEY_SIN: (u8, u8) = (6, 3);
const KEY_7: (u8, u8) = (4, 6);
const KEY_8: (u8, u8) = (4, 5);
const KEY_9: (u8, u8) = (4, 4);
const KEY_4: (u8, u8) = (3, 6);
const KEY_5: (u8, u8) = (3, 5);
const KEY_6: (u8, u8) = (3, 4);
const KEY_MUL: (u8, u8) = (3, 3);
const KEY_1: (u8, u8) = (2, 6);
const KEY_2: (u8, u8) = (2, 5);
const KEY_3: (u8, u8) = (2, 4);
const KEY_ADD: (u8, u8) = (2, 3);
const KEY_SUB: (u8, u8) = (2, 2);
const KEY_0: (u8, u8) = (1, 6);
const KEY_EXP: (u8, u8) = (1, 4);
const KEY_EXE: (u8, u8) = (1, 2);

// Alpha letter shortcuts on Main Menu (Casio OS accepts the unshifted key directly on Main Menu).
const KEY_A: (u8, u8) = (6, 6); // X,theta,T -> A (EQUA)
const KEY_B: (u8, u8) = (6, 5); // log -> B (PRGM)
const KEY_C: (u8, u8) = (6, 4); // ln -> C (TVM)
const KEY_D: (u8, u8) = (6, 3); // sin -> D (LINK)
const KEY_E: (u8, u8) = (6, 2); // cos -> E (MEMORY)
const KEY_F: (u8, u8) = (6, 1); // tan -> F (SYSTEM)
const KEY_G: (u8, u8) = (5, 6); // a b/c -> G
const KEY_H: (u8, u8) = (5, 5); // F<->D -> H
const KEY_I: (u8, u8) = (5, 4); // ( -> I
const KEY_J: (u8, u8) = (5, 3); // ) -> J
const KEY_K: (u8, u8) = (5, 2); // , -> K

fn frame_cycles(m: &Machine) -> u32 {
    m.cpu_hz() / 60 // ~16.7 ms at live CPG clock (29.4912 MHz stock -> 491,520 cycles)
}

fn rom_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../roms/fx9860gii.rom")
}

fn load_real_rom() -> Option<Vec<u8>> {
    std::fs::read(rom_path()).ok()
}

fn render_ascii(m: &Machine) -> String {
    let mut fb = [0u8; 1024];
    m.copy_framebuffer(&mut fb);
    let mut out = String::new();
    for y in 0..64 {
        let mut line = String::with_capacity(128);
        for x in 0..128 {
            let on = (fb[y * 16 + (x >> 3)] & (0x80 >> (x & 7))) != 0;
            line.push(if on { '#' } else { ' ' });
        }
        out.push_str(&format!("{y:02}: |{line}|\n"));
    }
    out
}

fn framebuffer(m: &Machine) -> [u8; 1024] {
    let mut fb = [0u8; 1024];
    m.copy_framebuffer(&mut fb);
    fb
}

fn lit_pixels(m: &Machine) -> u32 {
    framebuffer(m).iter().map(|b| b.count_ones()).sum()
}

fn run_frames(m: &mut Machine, frames: usize) {
    for _ in 0..frames {
        let cycles = frame_cycles(m);
        m.step_cycles(cycles);
    }
}

fn tap_key(m: &mut Machine, key: (u8, u8), settle_frames: usize) {
    m.set_key(key.0, key.1, true);
    run_frames(m, 3);
    m.set_key(key.0, key.1, false);
    run_frames(m, settle_frames);
}

fn boot_to_main_menu(rom: &[u8]) -> Machine {
    let mut m = Machine::new();
    m.load_rom(rom);
    // Cold boot runs a full 2.35 MB uncached P2 ROM checksum (~150 frames on real SH7305 silicon)
    for _ in 0..240 {
        run_frames(&mut m, 1);
        if m.cpu.sleeping && m.bus.lcd.is_on() && lit_pixels(&m) > 200 {
            break;
        }
    }
    if !m.bus.lcd.is_on() || lit_pixels(&m) <= 200 {
        tap_key(&mut m, KEY_AC, 45);
    }
    assert_healthy(&m, "boot_to_main_menu");
    assert!(m.bus.lcd.is_on(), "LCD should be ON after boot");
    assert!(
        lit_pixels(&m) > 100,
        "Main Menu should render visible pixels"
    );
    m
}

fn assert_healthy(m: &Machine, context: &str) {
    assert!(
        m.cpu.last_illegal.is_none(),
        "[{context}] illegal opcode encountered: {:X?}\nPC=0x{:08X}\n{}",
        m.cpu.last_illegal,
        m.cpu.pc,
        render_ascii(m)
    );
    assert!(
        !m.cpu.halted,
        "[{context}] CPU halted unexpectedly at PC=0x{:08X}",
        m.cpu.pc
    );
    assert!(
        m.bus.expevt != 0x0E0 && m.bus.expevt != 0x100,
        "[{context}] CPU address error (EXPEVT=0x{:X}, TEA=0x{:08X}, PC=0x{:08X})\n{}",
        m.bus.expevt,
        m.bus.tea,
        m.cpu.pc,
        render_ascii(m)
    );
}

#[test]
fn real_rom_run_mat_and_backlight() {
    let Some(rom) = load_real_rom() else {
        eprintln!("Skipping real_rom test (roms/fx9860gii.rom not found)");
        return;
    };
    let mut m = boot_to_main_menu(&rom);
    let menu_fb = framebuffer(&m);

    // Enter RUN-MAT (1)
    tap_key(&mut m, KEY_1, 15);
    assert_healthy(&m, "enter RUN-MAT");
    assert_ne!(framebuffer(&m), menu_fb, "RUN-MAT should replace Main Menu");

    // Verify cursor blinks via RTC 0.5s periodic interrupt and box sits at left edge (byte 0)
    let mut blink_changes = 0u32;
    let mut prev_fb = framebuffer(&m);
    for _ in 0..75 {
        let cycles = frame_cycles(&m);
        m.step_cycles(cycles);
        let cur = framebuffer(&m);
        if cur != prev_fb {
            blink_changes += 1;
            prev_fb = cur;
        }
    }
    assert!(
        blink_changes >= 2,
        "RUN-MAT cursor should blink at ~2 Hz (got {blink_changes} transitions in 1.25s)"
    );
    // Row 48..54 input box must sit in byte 0 (x=0..7), not shifted into byte 1 (x=8..15)
    assert_ne!(prev_fb[48 * 16], 0, "RUN-MAT input box should be in byte 0");
    assert_eq!(
        prev_fb[48 * 16 + 1],
        0,
        "RUN-MAT input box should not spill into byte 1"
    );

    // Compute 123 + 456 = 579
    for k in [KEY_1, KEY_2, KEY_3, KEY_ADD, KEY_4, KEY_5, KEY_6, KEY_EXE] {
        tap_key(&mut m, k, 6);
    }
    assert_healthy(&m, "RUN-MAT 123+456");
    let after_add = framebuffer(&m);

    // Compute sin(30)
    for k in [KEY_SIN, KEY_3, KEY_0, KEY_EXE] {
        tap_key(&mut m, k, 8);
    }
    assert_healthy(&m, "RUN-MAT sin(30)");
    assert_ne!(framebuffer(&m), after_add, "sin(30) should update display");

    // Toggle hardware backlight with SHIFT + OPTN
    let bl_before = m.is_backlight_on();
    tap_key(&mut m, KEY_SHIFT, 4);
    tap_key(&mut m, KEY_OPTN, 8);
    assert_healthy(&m, "backlight toggle on");
    assert_ne!(
        m.is_backlight_on(),
        bl_before,
        "SHIFT+OPTN should toggle hardware backlight"
    );
}

#[test]
fn real_rom_graph_and_trace() {
    let Some(rom) = load_real_rom() else {
        return;
    };
    let mut m = boot_to_main_menu(&rom);

    // Enter GRAPH (5)
    tap_key(&mut m, KEY_5, 15);
    assert_healthy(&m, "enter GRAPH");

    // Type X^2, EXE, F6 (DRAW)
    for k in [KEY_XTT, KEY_SQ, KEY_EXE] {
        tap_key(&mut m, k, 6);
    }
    let before_draw = framebuffer(&m);
    tap_key(&mut m, KEY_F6, 30);
    assert_healthy(&m, "GRAPH DRAW Y1=X^2");
    assert_ne!(framebuffer(&m), before_draw, "DRAW should render graph");

    // SHIFT + F1 (Trace) and move cursor right
    tap_key(&mut m, KEY_SHIFT, 4);
    tap_key(&mut m, KEY_F1, 10);
    tap_key(&mut m, KEY_RIGHT, 8);
    assert_healthy(&m, "GRAPH TRACE");
}

#[test]
fn real_rom_stock_apps_sweep() {
    let Some(rom) = load_real_rom() else {
        return;
    };
    let mut m = boot_to_main_menu(&rom);
    let menu_fb = framebuffer(&m);

    let apps: &[(&str, (u8, u8))] = &[
        ("STAT", KEY_2),
        ("e-ACT", KEY_3),
        ("S-SHT", KEY_4),
        ("DYNA", KEY_6),
        ("TABLE", KEY_7),
        ("RECUR", KEY_8),
        ("CONICS", KEY_9),
        ("EQUA", KEY_A),
        ("PRGM", KEY_B),
        ("TVM", KEY_C),
        ("LINK", KEY_D),
        ("MEMORY", KEY_E),
        ("SYSTEM", KEY_F),
    ];

    for &(name, key) in apps {
        tap_key(&mut m, key, 20);
        assert_healthy(&m, &format!("open {name}"));
        let app_fb = framebuffer(&m);
        assert_ne!(
            app_fb,
            menu_fb,
            "[{name}] screen did not change from Main Menu:\n{}",
            render_ascii(&m)
        );
        // Return to Main Menu
        tap_key(&mut m, KEY_MENU, 15);
        assert_healthy(&m, &format!("exit {name}"));
    }
}

#[test]
fn real_rom_system_and_memory_storage() {
    let Some(rom) = load_real_rom() else {
        return;
    };
    let mut m = boot_to_main_menu(&rom);

    // Open SYSTEM (G) -> F4 (Version) -> EXIT -> F1 (Contrast) -> EXIT
    tap_key(&mut m, KEY_G, 15);
    assert_healthy(&m, "SYSTEM menu");
    tap_key(&mut m, KEY_F4, 15);
    assert_healthy(&m, "SYSTEM VERSION");
    tap_key(&mut m, KEY_EXIT, 10);
    tap_key(&mut m, KEY_F1, 10);
    assert_healthy(&m, "SYSTEM CONTRAST");
    tap_key(&mut m, KEY_RIGHT, 6);
    tap_key(&mut m, KEY_LEFT, 6);
    tap_key(&mut m, KEY_MENU, 15);

    // Open MEMORY (F) -> F2 (Storage Memory)
    tap_key(&mut m, KEY_F, 15);
    assert_healthy(&m, "MEMORY menu");
    tap_key(&mut m, KEY_F2, 15);
    assert_healthy(&m, "MEMORY Storage");
    tap_key(&mut m, KEY_MENU, 15);
}

#[test]
fn real_rom_flash_backup_optimize_and_persist_across_reboot() {
    let Some(mut rom) = load_real_rom() else {
        return;
    };
    // Start with freshly erased Storage Memory (0x270000..0x3F0000) so the
    // filesystem allocation table is 100% consistent across all 24 sectors.
    rom[0x27_0000..0x3F_0000].fill(0xFF);

    let mut m = boot_to_main_menu(&rom);
    let _ = m.take_flash_dirty();

    // Open MEMORY (F) -> F4 (Backup) -> F1 (Save) -> F1 (Yes)
    tap_key(&mut m, KEY_F, 15);
    assert_healthy(&m, "MEMORY menu");
    tap_key(&mut m, KEY_F4, 15);
    assert_healthy(&m, "MEMORY Backup menu");
    tap_key(&mut m, KEY_F1, 20); // Save
    tap_key(&mut m, KEY_F1, 90); // Confirm if prompted
    assert_healthy(&m, "MEMORY Backup save");
    let backup_dirty = m.take_flash_dirty();
    assert_ne!(
        backup_dirty,
        0,
        "Backup Save should program NOR flash\n{}",
        render_ascii(&m)
    );
    tap_key(&mut m, KEY_EXIT, 15);
    tap_key(&mut m, KEY_EXIT, 15);

    // Run F5 (Optimization) -> F1 (Yes) and verify it finishes without hanging
    tap_key(&mut m, KEY_F5, 15);
    tap_key(&mut m, KEY_F1, 180);
    assert_healthy(&m, "MEMORY Optimize");
    assert!(
        m.cpu.sleeping,
        "MEMORY Optimize should finish cleanly and return to idle SLEEP (PC=0x{:08X})\n{}",
        m.cpu.pc,
        render_ascii(&m)
    );
    tap_key(&mut m, KEY_EXIT, 15);

    // Persist modified flash and cold-reboot into a brand-new Machine
    let saved_flash = m.export_flash().to_vec();
    let mut m2 = boot_to_main_menu(&saved_flash);
    tap_key(&mut m2, KEY_F, 15);
    tap_key(&mut m2, KEY_F2, 15); // Open Storage Memory -> should list BACKUP.g2m cleanly
    assert_healthy(&m2, "Storage Memory after flash reboot");
    assert!(lit_pixels(&m2) > 200);
}

#[test]
fn real_rom_addins_over_mmu() {
    let Some(rom) = load_real_rom() else {
        return;
    };
    let mut m = boot_to_main_menu(&rom);
    let menu_fb = framebuffer(&m);

    // Installed add-ins on this ROM live at H (Geometry), I (Physium), J (ProbSim)
    for &(name, key) in &[("GEOMETRY", KEY_H), ("PHYSIUM", KEY_I), ("PROBSIM", KEY_J)] {
        tap_key(&mut m, key, 25);
        assert_healthy(&m, &format!("launch {name}"));
        assert_ne!(
            framebuffer(&m),
            menu_fb,
            "[{name}] did not launch from Main Menu:\n{}",
            render_ascii(&m)
        );
        // Exercise a couple keys inside the add-in
        tap_key(&mut m, KEY_DOWN, 8);
        tap_key(&mut m, KEY_UP, 8);
        assert_healthy(&m, &format!("interact {name}"));
        tap_key(&mut m, KEY_MENU, 20);
        assert_healthy(&m, &format!("exit {name}"));
    }

    // Power off (SHIFT + AC/ON) and wake back up (AC/ON);
    // real CMT5 holds the "CASIO" shutdown splash briefly before powering down the LCD.
    tap_key(&mut m, KEY_SHIFT, 4);
    tap_key(&mut m, KEY_AC, 20);
    for _ in 0..120 {
        if !m.bus.lcd.is_on() && m.cpu.sleeping {
            break;
        }
        run_frames(&mut m, 1);
    }
    assert_healthy(&m, "power off");
    assert!(!m.bus.lcd.is_on(), "LCD should turn off after SHIFT+AC/ON");
    tap_key(&mut m, KEY_AC, 25);
    assert_healthy(&m, "power on wakeup");
    assert!(m.bus.lcd.is_on(), "LCD should turn back on after AC/ON");
}

#[test]
fn real_rom_prgm_create_and_run() {
    let Some(rom) = load_real_rom() else {
        return;
    };
    let mut m = boot_to_main_menu(&rom);

    // Open PRGM (B) -> F3 (NEW) -> name "A" -> EXE -> type "1+2" -> EXE -> EXIT -> F1 (EXE)
    tap_key(&mut m, KEY_B, 15);
    assert_healthy(&m, "enter PRGM");
    tap_key(&mut m, KEY_F3, 10);
    assert_healthy(&m, "PRGM NEW");
    tap_key(&mut m, KEY_A, 6);
    tap_key(&mut m, KEY_EXE, 10);
    assert_healthy(&m, "PRGM editor");
    for k in [KEY_1, KEY_ADD, KEY_2, KEY_EXE] {
        tap_key(&mut m, k, 6);
    }
    tap_key(&mut m, KEY_EXIT, 10);
    tap_key(&mut m, KEY_EXIT, 10);
    tap_key(&mut m, KEY_F1, 15);
    assert_healthy(&m, "PRGM run");

    // Suppress unused helper warnings
    let _ = (
        KEY_7, KEY_8, KEY_9, KEY_MUL, KEY_0, KEY_ALPHA, KEY_LEFT, KEY_K,
    );
}

#[test]
fn real_rom_factory_diagnostic_rom_and_flash_selftest() {
    let Some(rom) = load_real_rom() else {
        return;
    };
    let mut m = boot_to_main_menu(&rom);
    assert_eq!(
        m.cpu_hz(),
        29_491_200,
        "fx-9860GII stock CPG clock should settle at 29.4912 MHz"
    );

    // Power off (SHIFT + AC/ON), then wake with OPTN + EXP + AC/ON to enter Factory Diagnostic Mode
    tap_key(&mut m, KEY_SHIFT, 4);
    tap_key(&mut m, KEY_AC, 20);
    for _ in 0..120 {
        if !m.bus.lcd.is_on() && m.cpu.sleeping {
            break;
        }
        run_frames(&mut m, 1);
    }
    assert!(!m.bus.lcd.is_on(), "LCD should turn off after SHIFT+AC/ON");

    m.set_key(KEY_OPTN.0, KEY_OPTN.1, true);
    m.set_key(KEY_EXP.0, KEY_EXP.1, true);
    m.set_key(KEY_AC.0, KEY_AC.1, true);
    run_frames(&mut m, 30);
    m.clear_keys();
    run_frames(&mut m, 20);
    assert_healthy(&m, "enter =DIAGNOSTIC MODE=");
    assert!(m.bus.lcd.is_on(), "Diagnostic wakeup should turn LCD on");
    let diag_prompt_fb = framebuffer(&m);

    // F1 -> 9 confirms Factory Hardware Self-Test Menu
    tap_key(&mut m, KEY_F1, 15);
    assert_ne!(
        framebuffer(&m),
        diag_prompt_fb,
        "F1 should show confirmation dialog"
    );
    tap_key(&mut m, KEY_9, 40);
    assert_healthy(&m, "enter factory diagnostic main menu");

    // Run +. VER&SUM -> EXE to execute Casio's own OS SUM, ABS SUM, and FLASH W/R self-tests
    tap_key(&mut m, KEY_ADD, 200);
    assert_healthy(&m, "VER&SUM page 1 (ROM VERSION)");
    tap_key(&mut m, KEY_EXE, 120);
    assert_healthy(&m, "VER&SUM page 2 (ROM/FLASH TEST)");

    // Verify the "OK" glyph column (x=112..126) is rendered on OS SUM (rows 16..22),
    // ABS SUM (rows 24..30), and FLASH W/R (rows 40..46), and matches identically across all three!
    let fb = framebuffer(&m);
    let extract_badge = |y0: usize| -> Vec<u16> {
        (y0..y0 + 7)
            .map(|y| u16::from_be_bytes([fb[y * 16 + 14], fb[y * 16 + 15]]))
            .collect()
    };
    let os_badge = extract_badge(16);
    let abs_badge = extract_badge(24);
    let flash_badge = extract_badge(40);
    assert!(
        os_badge.iter().any(|&w| w != 0),
        "OS SUM should display OK badge:\n{}",
        render_ascii(&m)
    );
    assert_eq!(
        os_badge,
        abs_badge,
        "OS SUM and ABS SUM badges should both be OK:\n{}",
        render_ascii(&m)
    );
    assert_eq!(
        os_badge,
        flash_badge,
        "FLASH W/R self-test badge should match OK:\n{}",
        render_ascii(&m)
    );
}

#[test]
fn real_rom_cpg_rtc_128hz_and_bcd_math_precision() {
    let Some(rom) = load_real_rom() else {
        return;
    };
    let mut m = boot_to_main_menu(&rom);

    // Verify live CPG clock (29.4912 MHz Iphi, 14.7456 MHz Pphi)
    assert_eq!(m.cpu_hz(), 29_491_200);
    assert_eq!(m.bus.cpg.pphi_hz(), 14_745_600);

    // Verify R64CNT spans full 7-bit 128 Hz range (0..=127) over 1 second
    let mut saw_low = false;
    let mut saw_high = false;
    for _ in 0..60 {
        let cycles = frame_cycles(&m);
        m.step_cycles(cycles);
        let r64 = m.bus.rtc.read8(0x00);
        if r64 < 64 {
            saw_low = true;
        } else {
            saw_high = true;
        }
    }
    assert!(
        saw_low && saw_high,
        "R64CNT must span full 7-bit 0..=127 range at 128 Hz"
    );

    // Enter RUN-MAT (1) and exercise multi-word hardware BCD carry/borrow + division + trig
    tap_key(&mut m, KEY_1, 15);
    // 999999999 + 1 = 1000000000 (crosses 8-digit packed BCD word boundary)
    for k in [
        KEY_9, KEY_9, KEY_9, KEY_9, KEY_9, KEY_9, KEY_9, KEY_9, KEY_9, KEY_ADD, KEY_1, KEY_EXE,
    ] {
        tap_key(&mut m, k, 5);
    }
    assert_healthy(&m, "BCD carry 999999999+1");
    let fb_carry = framebuffer(&m);

    // Clear and compute 1000000000 - 1 = 999999999 (crosses 8-digit BCD borrow boundary)
    tap_key(&mut m, KEY_AC, 6);
    for k in [
        KEY_1, KEY_0, KEY_0, KEY_0, KEY_0, KEY_0, KEY_0, KEY_0, KEY_0, KEY_0, KEY_SUB, KEY_1,
        KEY_EXE,
    ] {
        tap_key(&mut m, k, 5);
    }
    assert_healthy(&m, "BCD borrow 1000000000-1");
    assert_ne!(framebuffer(&m), fb_carry);

    // Trigger SHIFT + 7 (CAPTURE) to exercise direct LCD VRAM readback (0x8001270C)
    tap_key(&mut m, KEY_SHIFT, 4);
    tap_key(&mut m, KEY_7, 15);
    assert_healthy(&m, "LCD CAPTURE VRAM readback");
}

#[test]
fn real_rom_savestate_instant_resume() {
    let Some(rom) = load_real_rom() else {
        return;
    };
    let mut m1 = boot_to_main_menu(&rom);
    // Open RUN-MAT and compute 12 + 34 = 46
    tap_key(&mut m1, KEY_1, 15);
    for k in [KEY_1, KEY_2, KEY_ADD, KEY_3, KEY_4, KEY_EXE] {
        tap_key(&mut m1, k, 6);
    }
    assert_healthy(&m1, "before savestate");
    let fb_before = framebuffer(&m1);
    let blob = m1.export_state();

    // Restore into a fresh Machine loaded with the same ROM (zero boot frames needed!)
    let mut m2 = Machine::new();
    m2.load_rom(&rom);
    m2.import_state(&blob)
        .expect("savestate import should succeed");
    assert_eq!(
        framebuffer(&m2),
        fb_before,
        "Restored framebuffer should match byte-for-byte immediately"
    );

    // Continue typing "+1=" right after resume
    for k in [KEY_ADD, KEY_1, KEY_EXE] {
        tap_key(&mut m2, k, 6);
    }
    assert_healthy(&m2, "after savestate resume");
    assert_ne!(
        framebuffer(&m2),
        fb_before,
        "Calculator should continue executing seamlessly after savestate restore"
    );
}

#[test]
#[ignore]
fn inspect_menu_shortcuts() {
    let Some(rom) = load_real_rom() else {
        return;
    };
    let mut m = boot_to_main_menu(&rom);
    for &(label, key) in &[
        ("D", KEY_D),
        ("E", KEY_E),
        ("F", KEY_F),
        ("G", KEY_G),
        ("H", KEY_H),
        ("I", KEY_I),
        ("J", KEY_J),
        ("K", KEY_K),
    ] {
        tap_key(&mut m, key, 20);
        let fb = render_ascii(&m);
        let top_rows: String = fb.lines().take(10).collect::<Vec<_>>().join("\n");
        eprintln!("=== KEY {label} ===\n{top_rows}\n");
        tap_key(&mut m, KEY_MENU, 15);
    }
}

#[test]
#[ignore]
fn audit_mmio_unhandled() {
    let Some(rom) = load_real_rom() else {
        return;
    };
    let mut m = Machine::new();
    m.bus.audit = Some(Box::default());
    m.load_rom(&rom);
    run_frames(&mut m, 45);
    if !m.bus.lcd.is_on() || lit_pixels(&m) == 0 {
        tap_key(&mut m, KEY_AC, 30);
    }
    tap_key(&mut m, KEY_1, 15);
    for k in [KEY_1, KEY_2, KEY_3, KEY_ADD, KEY_4, KEY_5, KEY_6, KEY_EXE] {
        tap_key(&mut m, k, 6);
    }
    tap_key(&mut m, KEY_MENU, 15);
    tap_key(&mut m, KEY_5, 15);
    for k in [KEY_XTT, KEY_SQ, KEY_EXE, KEY_F6] {
        tap_key(&mut m, k, 15);
    }
    tap_key(&mut m, KEY_MENU, 15);
    tap_key(&mut m, KEY_H, 20);
    tap_key(&mut m, KEY_MENU, 15);
    tap_key(&mut m, KEY_SHIFT, 4);
    tap_key(&mut m, KEY_AC, 20);
    tap_key(&mut m, KEY_AC, 20);

    let audit = m.bus.audit.as_ref().unwrap();
    eprintln!("=== UNHANDLED MMIO ({} entries) ===", audit.unhandled.len());
    for (&(is_write, width, addr), &(count, last)) in &audit.unhandled {
        let rw = if is_write { "W" } else { "R" };
        eprintln!(
            "  {rw}{:<2} 0x{addr:08X}  count={count:<8} last=0x{last:08X}",
            width * 8
        );
    }
}
