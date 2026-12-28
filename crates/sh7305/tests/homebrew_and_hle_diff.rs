//! Interactive homebrew `.g1a` stress tests and black-box HLE vs. real Casio OS ROM
//! differential syscall tests.
//!
//! - HLE stress tests run everywhere (including clean CI without a ROM).
//! - Real-ROM stress tests and HLE-vs-ROM differential tests run automatically when a local
//!   fx-9860GII ROM (`roms/fx9860gii.rom` or `fx-9860gii-02.09.0201.rom`) is present and skip
//!   cleanly otherwise.

use std::path::PathBuf;

use sh7305::Machine;
use sh7305::asm::Asm;
use sh7305::debug::CASIO_SYSCALL_DISPATCH;
use sh7305::hle::{G1A_ENTRY_VADDR, pack_minimal_g1a};

const KEY_F1: (u8, u8) = (9, 6);
const KEY_F2: (u8, u8) = (9, 5);
const KEY_F3: (u8, u8) = (9, 4);
const KEY_SHIFT: (u8, u8) = (8, 6);
const KEY_MENU: (u8, u8) = (8, 3);
const KEY_UP: (u8, u8) = (8, 1);
const KEY_LEFT: (u8, u8) = (8, 2);
const KEY_ALPHA: (u8, u8) = (7, 6);
const KEY_EXIT: (u8, u8) = (7, 3);
const KEY_DOWN: (u8, u8) = (7, 2);
const KEY_RIGHT: (u8, u8) = (7, 1);
const KEY_XTT: (u8, u8) = (6, 6);
const KEY_1: (u8, u8) = (2, 6);
const KEY_2: (u8, u8) = (2, 5);
const KEY_EXE: (u8, u8) = (1, 2);

/// User RAM output buffer mapped identically at virtual `0x0810_4000` in both HLE and real Casio OS.
const DIFF_OUT_ADDR: u32 = 0x0810_4000;
const DIFF_DONE_MAGIC: u32 = 0x55AA_1234;
const DIFF_KEY_OUT: u32 = 0x0810_4FF0;

fn load_real_rom() -> Option<Vec<u8>> {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for rel in [
        "../../roms/fx9860gii.rom",
        "../../fx-9860gii-02.09.0201.rom",
    ] {
        if let Ok(bytes) = std::fs::read(base.join(rel)) {
            return Some(bytes);
        }
    }
    None
}

fn addins_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../web/public/addins")
}

fn framebuffer(m: &Machine) -> [u8; 1024] {
    let mut fb = [0u8; 1024];
    m.copy_framebuffer(&mut fb);
    fb
}

fn lit_pixels(fb: &[u8; 1024]) -> u32 {
    fb.iter().map(|b| b.count_ones()).sum()
}

fn step_frames(m: &mut Machine, frames: usize) {
    for _ in 0..frames {
        let cyc = m.cpu_hz() / 60;
        m.step_cycles(cyc);
    }
}

fn tap_key(m: &mut Machine, key: (u8, u8), hold_frames: usize, settle_frames: usize) {
    m.set_key(key.0, key.1, true);
    step_frames(m, hold_frames);
    m.set_key(key.0, key.1, false);
    step_frames(m, settle_frames);
}

fn assert_machine_healthy(m: &Machine, context: &str) {
    assert!(
        m.cpu.last_illegal.is_none(),
        "[{context}] illegal opcode: {:X?} at PC=0x{:08X}",
        m.cpu.last_illegal,
        m.cpu.pc
    );
    assert!(
        m.bus.expevt != 0x0E0 && m.bus.expevt != 0x100,
        "[{context}] address error EXPEVT=0x{:X} TEA=0x{:08X} PC=0x{:08X}",
        m.bus.expevt,
        m.bus.tea,
        m.cpu.pc
    );
    let unhandled_mmio = m.bus.mmio_log_lines();
    assert!(
        unhandled_mmio.is_empty(),
        "[{context}] unexpected unhandled MMIO accesses: {unhandled_mmio:?}"
    );
}

fn stress_keys_for_addin(filename: &str) -> &'static [(u8, u8)] {
    match filename {
        "doom.g1a" => &[
            KEY_EXE, KEY_EXE, KEY_EXE, KEY_EXE, KEY_EXE, KEY_UP, KEY_SHIFT,
        ],
        "chessos.g1a" => &[KEY_RIGHT, KEY_DOWN, KEY_EXE, KEY_UP, KEY_LEFT, KEY_EXE],
        "fx-mines.g1a" => &[KEY_EXE, KEY_RIGHT, KEY_DOWN, KEY_EXE, KEY_F1],
        "timer.g1a" => &[KEY_F1, KEY_EXE, KEY_F2, KEY_F3],
        "ascii.g1a" => &[KEY_DOWN, KEY_RIGHT, KEY_F2, KEY_F1],
        "base-n.g1a" => &[KEY_1, KEY_2, KEY_EXE, KEY_F2, KEY_F3],
        "chemistry.g1a" => &[KEY_RIGHT, KEY_DOWN, KEY_EXE, KEY_EXIT, KEY_F1],
        "electronics.g1a" => &[KEY_DOWN, KEY_EXE, KEY_1, KEY_EXE, KEY_EXIT, KEY_F2],
        "nettools.g1a" => &[KEY_DOWN, KEY_EXE, KEY_1, KEY_2, KEY_EXE],
        "physics.g1a" => &[KEY_DOWN, KEY_EXE, KEY_1, KEY_EXE, KEY_EXIT, KEY_F1],
        _ => &[KEY_DOWN, KEY_RIGHT, KEY_EXE, KEY_F1],
    }
}

/// Installs a `.g1a` into a clean `fls0` volume on a real Casio OS ROM, boots to Main Menu,
/// navigates to slot 16 (first add-in slot), and launches it with `EXE`.
fn launch_g1a_on_real_rom(rom: &[u8], dos_name: &str, g1a: &[u8]) -> Machine {
    let mut m = Machine::new();
    m.load_rom(rom);

    let listing = m.fls0_list();
    for f in &listing.files {
        let _ = m.fls0_delete_file(&f.name);
    }
    let _ = m.fls0_optimize();
    m.fls0_write_file(dos_name, g1a)
        .unwrap_or_else(|e| panic!("fls0_write_file({dos_name}) failed: {e}"));

    m.reset();
    assert!(m.boot_to_idle(240), "ROM did not reach Main Menu");
    step_frames(&mut m, 10);

    for _ in 0..4 {
        tap_key(&mut m, KEY_DOWN, 3, 12);
    }
    m.bus.clear_mmio_log();
    tap_key(&mut m, KEY_EXE, 4, 35);
    m
}

// ===========================================================================
// Part A: Interactive Homebrew .g1a Stress Tests (HLE + Real Casio OS ROM)
// ===========================================================================

#[test]
fn hle_stress_all_bundled_addins_interactively() {
    let dir = addins_dir();
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("web/public/addins should exist")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("g1a"))
        })
        .collect();
    paths.sort();
    assert!(paths.len() >= 10, "expected >= 10 bundled add-ins");

    for path in paths {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let data = std::fs::read(&path).unwrap();
        let mut m = Machine::new();
        m.load_g1a(&data)
            .unwrap_or_else(|e| panic!("[HLE {name}] load_g1a failed: {e}"));

        let boot_frames = if name == "doom.g1a" { 90 } else { 35 };
        step_frames(&mut m, boot_frames);
        let initial_fb = framebuffer(&m);
        assert!(
            lit_pixels(&initial_fb) > 200,
            "[HLE {name}] initial screen rendered only {} pixels",
            lit_pixels(&initial_fb)
        );
        assert_machine_healthy(&m, &format!("HLE {name} boot"));

        let mut fb_changed = false;
        let mut prev_fb = initial_fb;
        for &key in stress_keys_for_addin(&name) {
            let settle = if name == "doom.g1a" { 25 } else { 15 };
            tap_key(&mut m, key, 4, settle);
            assert_machine_healthy(&m, &format!("HLE {name} key {key:?}"));
            let cur_fb = framebuffer(&m);
            if cur_fb != prev_fb {
                fb_changed = true;
                prev_fb = cur_fb;
            }
            assert!(
                !m.cpu.halted,
                "[HLE {name}] exited or halted unexpectedly during interaction (PC=0x{:08X})",
                m.cpu.pc
            );
        }

        let hle = m.hle.as_ref().unwrap();
        assert!(
            hle.unhandled_syscalls.is_empty(),
            "[HLE {name}] hit unhandled syscalls during interaction: {:?}",
            hle.unhandled_syscalls
        );
        assert!(
            fb_changed,
            "[HLE {name}] framebuffer never changed in response to interactive keys"
        );
    }
}

#[test]
fn real_rom_stress_all_bundled_addins_interactively() {
    let Some(rom) = load_real_rom() else {
        eprintln!("Skipping real_rom_stress_all_bundled_addins_interactively (no local ROM)");
        return;
    };
    let dir = addins_dir();
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("web/public/addins should exist")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("g1a"))
        })
        .collect();
    paths.sort();

    for path in paths {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let data = std::fs::read(&path).unwrap();
        let dos_name = format!(
            "{}.G1A",
            name.trim_end_matches(".g1a")
                .replace('-', "")
                .chars()
                .take(8)
                .collect::<String>()
                .to_ascii_uppercase()
        );

        let mut m = launch_g1a_on_real_rom(&rom, &dos_name, &data);
        if name == "doom.g1a" {
            step_frames(&mut m, 60);
        }
        let initial_fb = framebuffer(&m);
        assert!(
            lit_pixels(&initial_fb) > 200,
            "[ROM {name}] initial screen rendered only {} pixels (PC=0x{:08X})",
            lit_pixels(&initial_fb),
            m.cpu.pc
        );
        assert_machine_healthy(&m, &format!("ROM {name} launch"));

        let mut fb_changed = false;
        let mut prev_fb = initial_fb;
        for &key in stress_keys_for_addin(&name) {
            let settle = if name == "doom.g1a" { 25 } else { 15 };
            tap_key(&mut m, key, 4, settle);
            assert_machine_healthy(&m, &format!("ROM {name} key {key:?}"));
            let cur_fb = framebuffer(&m);
            if cur_fb != prev_fb {
                fb_changed = true;
                prev_fb = cur_fb;
            }
        }
        assert!(
            fb_changed,
            "[ROM {name}] framebuffer never changed in response to interactive keys"
        );

        if name == "doom.g1a" {
            step_frames(&mut m, 90);
        }
        tap_key(&mut m, KEY_MENU, 4, 35);
        assert_machine_healthy(&m, &format!("ROM {name} MENU exit"));
        assert!(
            m.cpu.pc >= 0x8000_0000,
            "[ROM {name}] did not return to Casio OS after MENU (PC=0x{:08X})",
            m.cpu.pc
        );
    }
}

// ===========================================================================
// Part B: Black-Box HLE vs. Real Casio OS ROM Differential Syscall Tests
// ===========================================================================

fn emit_syscall(a: &mut Asm, id: u32) {
    a.mov_l_lit(2, CASIO_SYSCALL_DISPATCH);
    a.mov_l_lit(0, id);
    a.jsr(2);
    a.nop();
}

/// Stores `R0` to `DIFF_OUT_ADDR + idx * 4` without 4-bit displacement wraparound.
fn store_out_r0(a: &mut Asm, idx: u32) {
    if idx < 16 {
        a.mov_l_store_disp(0, 10, idx as u16);
    } else {
        a.mov_l_lit(1, DIFF_OUT_ADDR + idx * 4);
        a.mov_l_store(0, 1);
    }
}

/// Emits the standard epilogue for differential test `.g1a` binaries:
/// writes `DIFF_DONE_MAGIC` to `DIFF_OUT_ADDR` and blocks in `GetKey(&DIFF_KEY_OUT)` so user RAM
/// stays mapped and inspectable on both HLE and real Casio OS ROM.
fn emit_diff_epilogue(a: &mut Asm) {
    a.mov_l_lit(1, DIFF_OUT_ADDR);
    a.mov_l_lit(0, DIFF_DONE_MAGIC);
    a.mov_l_store(0, 1);
    a.mov_l_lit(4, DIFF_KEY_OUT);
    emit_syscall(a, 0x090F); // GetKey
    a.lds_l_pr_pop(15);
    a.rts();
    a.nop();
}

fn utf16be_z(s: &str) -> Vec<u8> {
    s.encode_utf16()
        .chain(std::iter::once(0u16))
        .flat_map(u16::to_be_bytes)
        .collect()
}

/// Runs the exact same `.g1a` binary on HLE and (if present) real Casio OS ROM, invoking `driver`
/// on each machine until `DIFF_OUT_ADDR == DIFF_DONE_MAGIC`, then returns `(hle_machine, rom_machine)`.
fn run_diff_g1a<F>(
    dos_name: &str,
    g1a: &[u8],
    max_frames: usize,
    mut driver: F,
) -> (Machine, Option<Machine>)
where
    F: FnMut(&mut Machine, bool),
{
    let mut hle = Machine::new();
    hle.load_g1a(g1a).expect("HLE load_g1a failed");
    driver(&mut hle, true);
    for _ in 0..max_frames {
        if hle.bus.peek32_checked(DIFF_OUT_ADDR) == Some(DIFF_DONE_MAGIC) {
            break;
        }
        step_frames(&mut hle, 1);
    }
    assert_eq!(
        hle.bus.peek32_checked(DIFF_OUT_ADDR),
        Some(DIFF_DONE_MAGIC),
        "[HLE {dos_name}] test add-in did not reach DIFF_DONE_MAGIC (PC=0x{:08X}, unhandled={:?})",
        hle.cpu.pc,
        hle.hle.as_ref().map(|h| &h.unhandled_syscalls)
    );
    assert_machine_healthy(&hle, &format!("HLE diff {dos_name}"));
    assert!(
        hle.hle.as_ref().unwrap().unhandled_syscalls.is_empty(),
        "[HLE {dos_name}] unhandled syscalls: {:?}",
        hle.hle.as_ref().unwrap().unhandled_syscalls
    );

    let rom_machine = load_real_rom().map(|rom| {
        let mut m = launch_g1a_on_real_rom(&rom, dos_name, g1a);
        driver(&mut m, false);
        for _ in 0..max_frames {
            if m.bus.peek32_checked(DIFF_OUT_ADDR) == Some(DIFF_DONE_MAGIC) {
                break;
            }
            step_frames(&mut m, 1);
        }
        if m.bus.peek32_checked(DIFF_OUT_ADDR) != Some(DIFF_DONE_MAGIC) {
            let partial = read_out_words(&m, 21);
            panic!(
                "[ROM {dos_name}] test add-in did not reach DIFF_DONE_MAGIC (PC=0x{:08X}, partial={partial:X?})",
                m.cpu.pc
            );
        }
        assert_machine_healthy(&m, &format!("ROM diff {dos_name}"));
        m
    });

    (hle, rom_machine)
}

fn read_out_words(m: &Machine, count: usize) -> Vec<u32> {
    (0..count)
        .map(|i| {
            m.bus
                .peek32_checked(DIFF_OUT_ADDR + (i as u32) * 4)
                .unwrap_or_else(|| panic!("failed to peek word {i}"))
        })
        .collect()
}

fn lit_bbox(fb: &[u8; 1024]) -> Option<(usize, usize, usize, usize)> {
    let mut min_x = usize::MAX;
    let mut max_x = 0usize;
    let mut min_y = usize::MAX;
    let mut max_y = 0usize;
    for y in 0..64 {
        for x in 0..128 {
            if (fb[y * 16 + (x >> 3)] & (0x80 >> (x & 7))) != 0 {
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
    }
    if min_x == usize::MAX {
        None
    } else {
        Some((min_x, min_y, max_x, max_y))
    }
}

#[test]
fn hle_diff_vram_display_and_cursor() {
    let mut a = Asm::new_auto_flush();
    a.sts_l_pr_push(15);
    a.mov_l_lit(10, DIFF_OUT_ADDR);

    // [1] GetVRAMAddress != 0
    emit_syscall(&mut a, 0x0135);
    a.mov_reg(0, 11); // r11 = vram_ptr
    a.mov_l_store_disp(0, 10, 1);

    // Fill VRAM[0] = 0xA5, SaveDisp(1), Bdisp_AllClr_VRAM -> [2]=VRAM[0] after clear (0)
    a.mov_imm(0, -91); // 0xA5
    a.mov_b_store(0, 11);
    a.mov_imm(4, 1);
    emit_syscall(&mut a, 0x0153); // SaveDisp(1)
    emit_syscall(&mut a, 0x0143); // Bdisp_AllClr_VRAM
    a.mov_b_load(11, 0);
    a.extu_b(0, 0);
    a.mov_l_store_disp(0, 10, 2);

    // [3] Disp_GetPtr(1)[0] (expect 0xA5)
    a.mov_imm(4, 1);
    emit_syscall(&mut a, 0x0155);
    a.mov_b_load(0, 1);
    a.extu_b(1, 1);
    a.mov_l_store_disp(1, 10, 3);

    // RestoreDisp(1) -> [4]=VRAM[0] (expect 0xA5)
    a.mov_imm(4, 1);
    emit_syscall(&mut a, 0x0154);
    a.mov_b_load(11, 0);
    a.extu_b(0, 0);
    a.mov_l_store_disp(0, 10, 4);

    // Clear VRAM, Cursor_SetPosition(1, 1), Print("X"), PutDisp_DD -> inspect LCD bbox!
    emit_syscall(&mut a, 0x0143);
    a.mov_imm(4, 1);
    a.mov_imm(5, 1);
    emit_syscall(&mut a, 0x0138); // Cursor_SetPosition(1, 1)
    a.mov_l_label(4, "str_x");
    emit_syscall(&mut a, 0x013C); // Print("X")
    emit_syscall(&mut a, 0x0028); // Bdisp_PutDisp_DD

    emit_diff_epilogue(&mut a);
    a.flush_lits_raw();
    a.label("str_x");
    a.emit_bytes_aligned(b"X\0");

    let g1a = pack_minimal_g1a(b"@DIFFDSP", &a.finish(G1A_ENTRY_VADDR));
    let (hle, rom) = run_diff_g1a("DIFFDSP.G1A", &g1a, 120, |_, _| {});
    let hw = read_out_words(&hle, 5);
    let hle_bbox = lit_bbox(&framebuffer(&hle)).expect("HLE should draw 'X'");
    assert_ne!(hw[1], 0);
    assert_eq!(hw[2], 0);
    assert_eq!(hw[3], 0xA5);
    assert_eq!(hw[4], 0xA5);

    if let Some(rom) = rom {
        let rw = read_out_words(&rom, 5);
        let rom_bbox = lit_bbox(&framebuffer(&rom)).expect("ROM should draw 'X'");
        println!("DIFF DISPLAY: HLE={hw:X?} bbox={hle_bbox:?} | ROM={rw:X?} bbox={rom_bbox:?}");
        assert_eq!(hw[2], rw[2], "VRAM byte after Bdisp_AllClr_VRAM");
        assert_eq!(hw[3], rw[3], "Disp_GetPtr(1)[0] after SaveDisp(1)");
        assert_eq!(hw[4], rw[4], "VRAM[0] after RestoreDisp(1)");
        // Same 6x8 character cell (allow 1px glyph padding differences, catch 0-based vs 1-based cell shift!)
        assert_eq!(
            hle_bbox.0 / 6,
            rom_bbox.0 / 6,
            "Cursor_SetPosition(1, 1) column cell mismatch: HLE={hle_bbox:?} vs ROM={rom_bbox:?}"
        );
        assert_eq!(
            hle_bbox.1 / 8,
            rom_bbox.1 / 8,
            "Cursor_SetPosition(1, 1) row cell mismatch: HLE={hle_bbox:?} vs ROM={rom_bbox:?}"
        );
    }
}

#[test]
fn hle_diff_rtc_and_timers() {
    let mut a = Asm::new_auto_flush();
    a.sts_l_pr_push(15);
    a.mov_l_lit(10, DIFF_OUT_ADDR);

    // Clear callback counter at [12] (+0x30)
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 10, 12);

    // [1..4]: RTC_GetTime(&h, &m, &s, &ms)
    a.mov_reg(10, 4);
    a.add_imm(4, 4);
    a.mov_reg(10, 5);
    a.add_imm(5, 8);
    a.mov_reg(10, 6);
    a.add_imm(6, 12);
    a.mov_reg(10, 7);
    a.add_imm(7, 16);
    emit_syscall(&mut a, 0x003A);

    // [5]: RTC_GetTicks
    emit_syscall(&mut a, 0x003B);
    a.mov_reg(0, 11);
    a.mov_l_store_disp(0, 10, 5);

    // [6]: RTC_HasElapsed_ms(start, 0)
    a.mov_reg(11, 4);
    a.mov_imm(5, 0);
    emit_syscall(&mut a, 0x003C);
    a.mov_l_store_disp(0, 10, 6);

    // [7]: RTC_HasElapsed_ms(start, 500) -> 0 immediately
    a.mov_reg(11, 4);
    a.mov_l_lit(5, 500);
    emit_syscall(&mut a, 0x003C);
    a.mov_l_store_disp(0, 10, 7);

    // Test fx-9860GII timer syscall ordering:
    //   0x0118 = Timer_Install, 0x011A = Timer_Start, 0x011B = Timer_Stop, 0x0119 = Timer_Deinstall
    // [8]: Timer_Install(0, timer_cb, 20)
    a.mov_imm(4, 0);
    a.mov_l_label(5, "timer_cb");
    a.mov_imm(6, 20);
    emit_syscall(&mut a, 0x0118);
    a.mov_reg(0, 12); // timer id
    a.mov_l_store_disp(0, 10, 8);

    // [9]: 0x011A(id)
    a.mov_reg(12, 4);
    emit_syscall(&mut a, 0x011A);
    a.mov_l_store_disp(0, 10, 9);

    // Sleep(120 ms)
    a.mov_imm(4, 120);
    emit_syscall(&mut a, 0x0420);

    // [10]: 0x011B(id)
    a.mov_reg(12, 4);
    emit_syscall(&mut a, 0x011B);
    a.mov_l_store_disp(0, 10, 10);

    // [11]: 0x0119(id)
    a.mov_reg(12, 4);
    emit_syscall(&mut a, 0x0119);
    a.mov_l_store_disp(0, 10, 11);

    // [13]: RTC_HasElapsed_ms(start, 50) -> 1 after 120ms Sleep
    a.mov_reg(11, 4);
    a.mov_imm(5, 50);
    emit_syscall(&mut a, 0x003C);
    a.mov_l_store_disp(0, 10, 13);

    // [14]: Timer_Install(99, timer_cb, 20) invalid id error
    a.mov_imm(4, 99);
    a.mov_l_label(5, "timer_cb");
    a.mov_imm(6, 20);
    emit_syscall(&mut a, 0x0118);
    a.mov_l_store_disp(0, 10, 14);

    // [15]: 0x011A(99) invalid id error
    a.mov_imm(4, 99);
    emit_syscall(&mut a, 0x011A);
    a.mov_l_store_disp(0, 10, 15);

    emit_diff_epilogue(&mut a);
    a.flush_lits_raw();
    a.label("timer_cb");
    a.mov_l_lit(1, DIFF_OUT_ADDR + 12 * 4);
    a.mov_l_load(1, 0);
    a.add_imm(0, 1);
    a.mov_l_store(0, 1);
    a.rts();
    a.nop();

    let g1a = pack_minimal_g1a(b"@DIFFRTC", &a.finish(G1A_ENTRY_VADDR));
    let (hle, rom) = run_diff_g1a("DIFFRTC.G1A", &g1a, 180, |_, _| {});
    let hw = read_out_words(&hle, 16);
    if let Some(rom) = rom {
        let rw = read_out_words(&rom, 16);
        println!("DIFF RTC/TIMER:\n  HLE={hw:X?}\n  ROM={rw:X?}");
        // Verify RTC_GetTime ms units and ticks relation
        assert!(
            hw[4] < 1000 && rw[4] < 1000,
            "ms in 0..999: HLE={} ROM={}",
            hw[4],
            rw[4]
        );
        assert_eq!(hw[6], rw[6], "RTC_HasElapsed_ms(start, 0)");
        assert_eq!(hw[7], rw[7], "RTC_HasElapsed_ms(start, 500)");
        assert_eq!(hw[8], rw[8], "Timer_Install(0, ...) auto-assigned ID");
        assert_eq!(hw[9], rw[9], "Timer_Start(id)");
        assert_eq!(hw[10], rw[10], "Timer_Stop(id)");
        assert_eq!(hw[11], rw[11], "Timer_Deinstall(id)");
        assert!(
            rw[12] >= 2,
            "ROM timer should fire >=2 times, got {}",
            rw[12]
        );
        assert_eq!(
            hw[13], rw[13],
            "RTC_HasElapsed_ms(start, 50) after 120ms Sleep"
        );
        assert_eq!(hw[14] as i32, rw[14] as i32, "Timer_Install(99) error code");
        assert_eq!(hw[15] as i32, rw[15] as i32, "Timer_Start(99) error code");
    }
    assert_eq!(hw[6], 1);
    assert_eq!(hw[7], 0);
    assert_eq!(hw[9], 0);
    assert_eq!(hw[10], 0);
    assert_eq!(hw[11], 0);
    assert!(
        hw[12] >= 2,
        "HLE timer should fire >=2 times, got {}",
        hw[12]
    );
    assert_eq!(hw[13], 1);
}

#[test]
fn hle_diff_bfile_syscalls() {
    let mut a = Asm::new_auto_flush();
    a.sts_l_pr_push(15);
    a.mov_l_lit(10, DIFF_OUT_ADDR);

    // Scratch buffers in user RAM:
    //   0x0810_4200: size_in (u32)
    //   0x0810_4210: read_buf (16 bytes)
    //   0x0810_4240: find_handle (u32)
    //   0x0810_4260: found_name (UTF-16)
    //   0x0810_42C0: FILE_INFO (20 bytes)
    //   0x0810_4300: media_free (u32)

    // [1]: Open non-existent file (READ = 0x01) -> negative error
    a.mov_l_label(4, "path_nope");
    a.mov_imm(5, 0x01);
    a.mov_imm(6, 0);
    emit_syscall(&mut a, 0x042C);
    store_out_r0(&mut a, 1);

    // [2]: CreateEntry(\\fls0\DIFF.BIN, mode=1, &16) -> 0
    a.mov_l_lit(6, 0x0810_4200);
    a.mov_imm(0, 16);
    a.mov_l_store(0, 6);
    a.mov_l_label(4, "path_diff");
    a.mov_imm(5, 1);
    emit_syscall(&mut a, 0x0434);
    store_out_r0(&mut a, 2);

    // [3]: CreateEntry duplicate \\fls0\DIFF.BIN -> -13 (IML_FILE_ALREADY_EXISTS)
    a.mov_l_lit(6, 0x0810_4200);
    a.mov_l_label(4, "path_diff");
    a.mov_imm(5, 1);
    emit_syscall(&mut a, 0x0434);
    store_out_r0(&mut a, 3);

    // [4]: Open READ (0x00) and call WriteFile -> matches real Casio OS behavior (writes 4 bytes)
    a.mov_l_label(4, "path_diff");
    a.mov_imm(5, 0x00);
    a.mov_imm(6, 0);
    emit_syscall(&mut a, 0x042C);
    a.mov_reg(0, 11);
    a.mov_reg(11, 4);
    a.mov_l_label(5, "data_abcd");
    a.mov_imm(6, 4);
    emit_syscall(&mut a, 0x0435);
    store_out_r0(&mut a, 4);
    a.mov_reg(11, 4);
    emit_syscall(&mut a, 0x042D);

    // Open READWRITE (0x03) -> r11 = handle
    a.mov_l_label(4, "path_diff");
    a.mov_imm(5, 0x03);
    a.mov_imm(6, 0);
    emit_syscall(&mut a, 0x042C);
    a.mov_reg(0, 11);

    // [5]: WriteFile(h, "ABCD", 4) return value
    a.mov_reg(11, 4);
    a.mov_l_label(5, "data_abcd");
    a.mov_imm(6, 4);
    emit_syscall(&mut a, 0x0435);
    store_out_r0(&mut a, 5);

    // [6]: WriteFile(h, "EFGH", 4) return value
    a.mov_reg(11, 4);
    a.mov_l_label(5, "data_efgh");
    a.mov_imm(6, 4);
    emit_syscall(&mut a, 0x0435);
    store_out_r0(&mut a, 6);

    // [7]: GetFileSize(h)
    a.mov_reg(11, 4);
    emit_syscall(&mut a, 0x042F);
    store_out_r0(&mut a, 7);

    // [8]: Bfile_SeekFile_OS(h, 2) via 0x0431 -> returns remaining bytes (size - pos = 14)
    a.mov_reg(11, 4);
    a.mov_imm(5, 2);
    emit_syscall(&mut a, 0x0431);
    store_out_r0(&mut a, 8);

    // [9]: ReadFile(h, 0x0810_4210, 4, -1) sequential read from seek pos 2 -> "CDEF"
    a.mov_reg(11, 4);
    a.mov_l_lit(5, 0x0810_4210);
    a.mov_imm(6, 4);
    a.mov_imm(7, -1);
    emit_syscall(&mut a, 0x0432);
    store_out_r0(&mut a, 9);
    // [10]: 4 bytes read at 0x0810_4210
    a.mov_l_lit(1, 0x0810_4210);
    a.mov_l_load(1, 0);
    store_out_r0(&mut a, 10);

    // [11]: ReadFile(h, 0x0810_4214, 4, 0) explicit pos 0 -> "ABCD"
    a.mov_reg(11, 4);
    a.mov_l_lit(5, 0x0810_4214);
    a.mov_imm(6, 4);
    a.mov_imm(7, 0);
    emit_syscall(&mut a, 0x0432);
    store_out_r0(&mut a, 11);
    // [12]: 4 bytes read at 0x0810_4214
    a.mov_l_lit(1, 0x0810_4214);
    a.mov_l_load(1, 0);
    store_out_r0(&mut a, 12);

    // [13]: CloseFile(h)
    a.mov_reg(11, 4);
    emit_syscall(&mut a, 0x042D);
    store_out_r0(&mut a, 13);

    // [14]: FindFirst("\\fls0\DIFF.BIN", &fh, found_name, file_info)
    a.mov_l_label(4, "path_diff");
    a.mov_l_lit(5, 0x0810_4240);
    a.mov_l_lit(6, 0x0810_4260);
    a.mov_l_lit(7, 0x0810_42C0);
    emit_syscall(&mut a, 0x043B);
    store_out_r0(&mut a, 14);

    // [15]: FILE_INFO.type (u16 at +2), [16]: FILE_INFO.fsize (+4), [17]: FILE_INFO.dsize (+8)
    a.mov_l_lit(1, 0x0810_42C0);
    a.mov_w_load_disp(1, 1, 0); // +2 -> r0
    a.extu_w(0, 0);
    store_out_r0(&mut a, 15);
    a.mov_l_lit(1, 0x0810_42C4);
    a.mov_l_load(1, 0);
    store_out_r0(&mut a, 16);
    a.mov_l_lit(1, 0x0810_42C8);
    a.mov_l_load(1, 0);
    store_out_r0(&mut a, 17);

    // [18]: FindClose(fh)
    a.mov_l_lit(1, 0x0810_4240);
    a.mov_l_load(1, 4);
    emit_syscall(&mut a, 0x043D);
    store_out_r0(&mut a, 18);

    // [19]: DeleteEntry(\\fls0\DIFF.BIN)
    a.mov_l_label(4, "path_diff");
    emit_syscall(&mut a, 0x0439);
    store_out_r0(&mut a, 19);

    // [20]: DeleteEntry again (non-existent) -> negative error
    a.mov_l_label(4, "path_diff");
    emit_syscall(&mut a, 0x0439);
    store_out_r0(&mut a, 20);

    emit_diff_epilogue(&mut a);
    a.flush_lits_raw();
    a.label("path_nope");
    a.emit_bytes_aligned(&utf16be_z("\\\\fls0\\NOPE.BIN"));
    a.label("path_diff");
    a.emit_bytes_aligned(&utf16be_z("\\\\fls0\\DIFF.BIN"));
    a.label("data_abcd");
    a.emit_bytes_aligned(b"ABCD");
    a.label("data_efgh");
    a.emit_bytes_aligned(b"EFGH");

    let g1a = pack_minimal_g1a(b"@DIFFBF", &a.finish(G1A_ENTRY_VADDR));
    let (hle, rom) = run_diff_g1a("DIFFBF.G1A", &g1a, 240, |_, _| {});
    let hw = read_out_words(&hle, 21);

    if let Some(rom) = rom {
        let rw = read_out_words(&rom, 21);
        println!("DIFF BFILE:");
        for i in 1..21 {
            let mark = if hw[i] == rw[i] { "OK" } else { "DIFF" };
            println!(
                "  [{i:02}] {mark:4}  HLE=0x{:08X} ({})  ROM=0x{:08X} ({})",
                hw[i], hw[i] as i32, rw[i], rw[i] as i32
            );
        }
        assert_eq!(hw[1], rw[1], "open non-existent");
        assert_eq!(hw[2], rw[2], "create file ret");
        assert_eq!(hw[3], rw[3], "create duplicate ret (-13)");
        assert_eq!(hw[4], rw[4], "write on mode=0 handle ret");
        assert_eq!(hw[5], rw[5], "WriteFile #1 ret");
        assert_eq!(hw[6], rw[6], "WriteFile #2 ret");
        assert_eq!(hw[7], rw[7], "GetFileSize");
        assert_eq!(hw[8], rw[8], "SeekFile(h, 2) ret");
        assert_eq!(hw[9], rw[9], "ReadFile sequential ret");
        assert_eq!(hw[10], rw[10], "ReadFile sequential data (CDEF)");
        assert_eq!(hw[11], rw[11], "ReadFile pos=0 ret");
        assert_eq!(hw[12], rw[12], "ReadFile pos=0 data (ABCD)");
        assert_eq!(hw[13], rw[13], "CloseFile ret");
        assert_eq!(hw[14], rw[14], "FindFirst ret");
        assert_eq!(hw[15], rw[15], "FILE_INFO.type");
        assert_eq!(hw[16], rw[16], "FILE_INFO.fsize");
        assert_eq!(hw[17], rw[17], "FILE_INFO.dsize");
        assert_eq!(hw[18], rw[18], "FindClose ret");
        assert_eq!(hw[19], rw[19], "DeleteEntry ret");
        assert!(
            (hw[20] as i32) < 0 && (rw[20] as i32) < 0,
            "DeleteEntry non-existent < 0"
        );
    }
}

#[test]
fn hle_diff_keyboard_syscalls() {
    let mut a = Asm::new_auto_flush();
    a.sts_l_pr_push(15);
    a.mov_l_lit(10, DIFF_OUT_ADDR);

    // Push stack args (menu=0, unused=0) for 6-arg Bkey_GetKeyWait(code1, code2, wait_type, time, menu, unused)
    a.add_imm(15, -8);
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 15, 0);
    a.mov_l_store_disp(0, 15, 1);

    // [1]: Bkey_GetKeyWait non-blocking poll (wait_type=1) -> 0
    a.mov_l_lit(4, 0x0810_4300);
    a.mov_l_lit(5, 0x0810_4304);
    a.mov_imm(6, 1);
    a.mov_imm(7, 0);
    emit_syscall(&mut a, 0x0247);
    store_out_r0(&mut a, 1);

    // [2..4]: Bkey_GetKeyWait blocking (wait_type=0) on F1 -> ret, code1, code2
    a.mov_l_lit(4, 0x0810_4300);
    a.mov_l_lit(5, 0x0810_4304);
    a.mov_imm(6, 0);
    a.mov_imm(7, 0);
    emit_syscall(&mut a, 0x0247);
    store_out_r0(&mut a, 2);
    a.mov_l_lit(1, 0x0810_4300);
    a.mov_l_load(1, 0);
    store_out_r0(&mut a, 3);
    a.mov_l_load_disp(1, 1, 0);
    store_out_r0(&mut a, 4);
    a.add_imm(15, 8);

    // [5..12]: GetKey on 8 key events: EXE, 1, UP, EXIT, SHIFT, SHIFT+EXIT(QUIT), ALPHA, ALPHA+XTT('A')
    for idx in 5..=12u16 {
        a.mov_reg(10, 4);
        a.add_imm(4, (idx * 4) as i8);
        emit_syscall(&mut a, 0x090F);
    }

    emit_diff_epilogue(&mut a);
    a.flush_lits_raw();

    let g1a = pack_minimal_g1a(b"@DIFFKY", &a.finish(G1A_ENTRY_VADDR));
    let keys = [
        KEY_F1, // Bkey_GetKeyWait
        KEY_EXE, KEY_1, KEY_UP, KEY_EXIT, KEY_SHIFT, KEY_EXIT, // SHIFT+EXIT -> QUIT (30029)
        KEY_ALPHA, KEY_XTT, // ALPHA+XTT -> 'A' (65)
    ];
    let (hle, rom) = run_diff_g1a("DIFFKY.G1A", &g1a, 180, |m, _is_hle| {
        step_frames(m, 10);
        for &k in &keys {
            tap_key(m, k, 3, 12);
        }
    });
    let hw = read_out_words(&hle, 13);

    if let Some(rom) = rom {
        let rw = read_out_words(&rom, 13);
        println!("DIFF KEYBOARD:");
        for i in 1..13 {
            let mark = if hw[i] == rw[i] { "OK" } else { "DIFF" };
            println!(
                "  [{i:02}] {mark:4}  HLE={} (0x{:X})  ROM={} (0x{:X})",
                hw[i], hw[i], rw[i], rw[i]
            );
        }
        assert_eq!(hw[1], rw[1], "Bkey_GetKeyWait poll");
        assert_eq!(hw[2], rw[2], "Bkey_GetKeyWait blocking ret");
        assert_eq!(hw[3], rw[3], "Bkey_GetKeyWait F1 code1");
        assert_eq!(hw[4], rw[4], "Bkey_GetKeyWait F1 code2");
        assert_eq!(hw[5], rw[5], "GetKey EXE");
        assert_eq!(hw[6], rw[6], "GetKey 1");
        assert_eq!(hw[7], rw[7], "GetKey UP");
        assert_eq!(hw[8], rw[8], "GetKey EXIT");
        assert_eq!(hw[9], rw[9], "GetKey SHIFT");
        assert_eq!(hw[10], rw[10], "GetKey SHIFT+EXIT (QUIT)");
        assert_eq!(hw[11], rw[11], "GetKey ALPHA");
        assert_eq!(hw[12], rw[12], "GetKey ALPHA+XTT ('A')");
    }
}

#[test]
fn hle_diff_serial_and_heap_syscalls() {
    let mut a = Asm::new_auto_flush();
    a.sts_l_pr_push(15);
    a.mov_l_lit(10, DIFF_OUT_ADDR);

    // [1]: Serial_IsOpen before open (3)
    emit_syscall(&mut a, 0x0425);
    store_out_r0(&mut a, 1);

    // [2]: Serial_Open(&mode) where mode = [0, 5 (9600), 0 (no parity), 0 (8-bit), 0 (1 stop), 0]
    a.mov_l_label(4, "ser_mode");
    emit_syscall(&mut a, 0x0418);
    store_out_r0(&mut a, 2);

    // [3]: Serial_IsOpen after open (1)
    emit_syscall(&mut a, 0x0425);
    store_out_r0(&mut a, 3);

    // [4]: Serial_ReadOneByte when empty (1)
    a.mov_l_lit(4, 0x0810_4320);
    emit_syscall(&mut a, 0x040C);
    store_out_r0(&mut a, 4);

    // [5]: Serial_GetRxBufferSize (0)
    emit_syscall(&mut a, 0x0411);
    store_out_r0(&mut a, 5);

    // [6]: Serial_Close(1)
    a.mov_imm(4, 1);
    emit_syscall(&mut a, 0x0419);
    store_out_r0(&mut a, 6);

    // [7]: Serial_IsOpen after close (3)
    emit_syscall(&mut a, 0x0425);
    store_out_r0(&mut a, 7);

    // Heap & memmove tests:
    // malloc(32) -> [13] = p1, write 0x1234_5678 -> realloc(p1, 96) -> [14] = p2 -> [8] = *p2
    a.mov_imm(4, 32);
    emit_syscall(&mut a, 0x0ACD);
    a.mov_reg(0, 11);
    store_out_r0(&mut a, 13);
    a.mov_l_lit(1, 0x1234_5678);
    a.mov_l_store(1, 11);
    a.mov_reg(11, 4);
    a.mov_imm(5, 96);
    emit_syscall(&mut a, 0x0E6D); // realloc
    a.mov_reg(0, 11);
    store_out_r0(&mut a, 14);
    a.mov_l_load(11, 0);
    store_out_r0(&mut a, 8);

    // calloc(4, 16) -> verify first word [9] == 0
    a.mov_imm(4, 4);
    a.mov_imm(5, 16);
    emit_syscall(&mut a, 0x0E6B);
    a.mov_reg(0, 12);
    a.mov_l_load(12, 0);
    store_out_r0(&mut a, 9);

    // Overlapping memmove: write "ABCDEFGH" into r12, memmove(r12+2, r12, 4) -> "ABABCDGH"
    a.mov_l_lit(1, 0x4142_4344);
    a.mov_l_store(1, 12);
    a.mov_l_lit(1, 0x4546_4748);
    a.mov_l_store_disp(1, 12, 1);
    a.mov_reg(12, 4);
    a.add_imm(4, 2);
    a.mov_reg(12, 5);
    a.mov_imm(6, 4);
    emit_syscall(&mut a, 0x0E6C);
    // [10]: return value == dst (1 if equal)
    a.mov_reg(12, 1);
    a.add_imm(1, 2);
    a.cmp_eq(1, 0);
    a.movt(0);
    store_out_r0(&mut a, 10);
    // [11], [12]: resulting 8 bytes ("ABAB", "CDGH")
    a.mov_l_load(12, 0);
    store_out_r0(&mut a, 11);
    a.mov_l_load_disp(12, 1, 0);
    store_out_r0(&mut a, 12);

    // free both
    a.mov_reg(11, 4);
    emit_syscall(&mut a, 0x0ACC);
    a.mov_reg(12, 4);
    emit_syscall(&mut a, 0x0ACC);

    emit_diff_epilogue(&mut a);
    a.flush_lits_raw();
    a.label("ser_mode");
    a.emit_bytes_aligned(&[0, 5, 0, 0, 0, 0]);

    let g1a = pack_minimal_g1a(b"@DIFFSH", &a.finish(G1A_ENTRY_VADDR));
    let (hle, rom) = run_diff_g1a("DIFFSH.G1A", &g1a, 180, |_, _| {});
    let hw = read_out_words(&hle, 15);

    if let Some(rom) = rom {
        let rw = read_out_words(&rom, 15);
        println!("DIFF SERIAL/HEAP:");
        for i in 1..15 {
            let mark = if hw[i] == rw[i] { "OK" } else { "DIFF" };
            println!(
                "  [{i:02}] {mark:4}  HLE=0x{:08X} ({})  ROM=0x{:08X} ({})",
                hw[i], hw[i] as i32, rw[i], rw[i] as i32
            );
        }
        for i in 1..13 {
            assert_eq!(hw[i], rw[i], "DIFF SERIAL/HEAP field [{i}]");
        }
    }
}
