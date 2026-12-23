//! End-to-end verification of `DOOM.g1a` on both no-ROM HLE mode and real Casio OS ROM.
//!
//! Usage:
//!   cargo run --release -p sh7305 --example verify_doom -- web/public/addins/doom.g1a [fx-9860gii-02.09.0201.rom]

use std::env;
use std::fs;
use std::process;

use sh7305::Machine;

fn render_ascii_lcd(fb: &[u8; 1024]) -> String {
    let mut out = String::new();
    for y in (0..64).step_by(2) {
        for x in 0..128 {
            let b0 = (fb[y * 16 + (x >> 3)] >> (7 - (x & 7))) & 1;
            let b1 = (fb[(y + 1) * 16 + (x >> 3)] >> (7 - (x & 7))) & 1;
            let ch = match (b0, b1) {
                (0, 0) => ' ',
                (1, 0) => '▀',
                (0, 1) => '▄',
                _ => '█',
            };
            out.push(ch);
        }
        out.push('\n');
    }
    out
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

fn tap_key(m: &mut Machine, row: u8, col: u8, hold_frames: usize, settle_frames: usize) {
    m.set_key(row, col, true);
    step_frames(m, hold_frames);
    m.set_key(row, col, false);
    step_frames(m, settle_frames);
}

fn maybe_dump(m: &Machine, label: &str, name: &str, fb: &[u8; 1024]) {
    let Ok(dir) = env::var("DOOM_DUMP_DIR") else {
        return;
    };
    let _ = fs::create_dir_all(&dir);
    let _ = fs::write(format!("{dir}/{label}_{name}_lcd.bin"), fb);
    if let Ok(hex) = env::var("DOOM_BB_ADDR")
        && let Ok(addr) = u32::from_str_radix(hex.trim_start_matches("0x"), 16)
    {
        let off = (addr & 0x00FF_FFFF) as usize;
        if off + 240 * 160 <= m.bus.ram.len() {
            let _ = fs::write(
                format!("{dir}/{label}_{name}_bb.bin"),
                &m.bus.ram[off..off + 240 * 160],
            );
        }
    }
}

fn run_session(label: &str, m: &mut Machine) {
    let mut fb = [0u8; 1024];

    // Boot to title screen
    step_frames(m, 90);
    m.copy_framebuffer(&mut fb);
    let title_lit = lit_pixels(&fb);
    println!(
        "=== [{label}] After boot (90 frames): PC=0x{:08X} lit={title_lit} ===",
        m.cpu.pc
    );
    maybe_dump(m, label, "01_title", &fb);
    assert!(title_lit > 1000, "[{label}] title screen did not render");

    // Press EXE (1,2) through menu -> New Game -> Episode 1 -> Skill -> E1M1
    for step in 0..5 {
        tap_key(m, 1, 2, 4, 25);
        m.copy_framebuffer(&mut fb);
        println!(
            "=== [{label}] After EXE #{step}: PC=0x{:08X} lit={} ===",
            m.cpu.pc,
            lit_pixels(&fb)
        );
        maybe_dump(m, label, &format!("02_exe{step}"), &fb);
    }

    // Let E1M1 finish screen wipe and render gameplay
    step_frames(m, 90);
    m.copy_framebuffer(&mut fb);
    let play_lit = lit_pixels(&fb);
    println!(
        "=== [{label}] E1M1 Gameplay: PC=0x{:08X} lit={play_lit} ===",
        m.cpu.pc
    );
    maybe_dump(m, label, "03_e1m1", &fb);
    println!("{}", render_ascii_lcd(&fb));
    assert!(play_lit > 1000, "[{label}] E1M1 gameplay did not render");

    // Move forward (UP = 8,1) and fire (SHIFT = 8,6)
    m.set_key(8, 1, true);
    m.set_key(8, 6, true);
    step_frames(m, 30);
    m.set_key(8, 6, false);
    m.set_key(8, 1, false);
    step_frames(m, 20);
    m.copy_framebuffer(&mut fb);
    println!(
        "=== [{label}] After Move+Fire: PC=0x{:08X} lit={} ===",
        m.cpu.pc,
        lit_pixels(&fb)
    );
    maybe_dump(m, label, "04_move", &fb);

    // Press MENU (8,3) to verify clean exit
    tap_key(m, 8, 3, 4, 30);
    m.copy_framebuffer(&mut fb);
    println!(
        "=== [{label}] After MENU exit: PC=0x{:08X} sleeping={} lit={} ===",
        m.cpu.pc,
        m.cpu.sleeping,
        lit_pixels(&fb)
    );
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let g1a_path = args
        .get(1)
        .map(String::as_str)
        .unwrap_or("web/public/addins/doom.g1a");
    let rom_path = args.get(2).map(String::as_str);

    let g1a = fs::read(g1a_path).unwrap_or_else(|e| {
        eprintln!("Failed to read {g1a_path}: {e}");
        process::exit(1);
    });
    println!(
        "Loaded {g1a_path}: {} bytes ({:.1} KiB)",
        g1a.len(),
        g1a.len() as f64 / 1024.0
    );

    // 1. Verify in no-ROM HLE mode
    {
        let mut m = Machine::new();
        let meta = m.load_g1a(&g1a).unwrap_or_else(|e| {
            eprintln!("HLE load_g1a failed: {e}");
            process::exit(1);
        });
        println!("HLE loaded: {} (v{})", meta.internal_name, meta.version);
        run_session("HLE", &mut m);
        assert_eq!(
            m.cpu.pc,
            sh7305::hle::HLE_EXIT_PC,
            "HLE did not exit cleanly"
        );
        if let Some(hle) = &m.hle {
            assert!(
                hle.unhandled_syscalls.is_empty(),
                "HLE unhandled syscalls: {:?}",
                hle.unhandled_syscalls
            );
        }
    }

    // 2. Verify on real Casio OS ROM if provided
    if let Some(rp) = rom_path {
        let rom = fs::read(rp).unwrap_or_else(|e| {
            eprintln!("Failed to read {rp}: {e}");
            process::exit(1);
        });
        let mut m = Machine::new();
        m.load_rom(&rom);

        let listing = m.fls0_list();
        println!(
            "ROM fls0 initial: free={} KiB, {} files",
            listing.free_bytes / 1024,
            listing.files.len()
        );
        if listing.free_bytes < g1a.len() + 65536 {
            for f in &listing.files {
                let _ = m.fls0_delete_file(&f.name);
            }
            let _ = m.fls0_optimize();
        }

        let existing_addins = m
            .fls0_list()
            .files
            .iter()
            .filter(|f| f.addin.is_some())
            .count();

        let res = m.fls0_write_file("DOOM.G1A", &g1a).unwrap_or_else(|e| {
            eprintln!("fls0_write_file failed: {e}");
            process::exit(1);
        });
        println!(
            "Installed DOOM.G1A into fls0 ({} bytes), add-in slot #{existing_addins}",
            res.size
        );

        m.reset();
        assert!(m.boot_to_idle(240), "ROM did not reach Main Menu");
        step_frames(&mut m, 10);

        // Built-in fx-9860GII OS 02.09 icons occupy slots 0..15 (4 rows of 4);
        // add-ins begin at slot 16. Navigate to DOOM's icon and launch with EXE.
        let slot = 16 + existing_addins;
        for _ in 0..(slot / 4) {
            tap_key(&mut m, 7, 2, 3, 12); // DOWN
        }
        for _ in 0..(slot % 4) {
            tap_key(&mut m, 7, 1, 3, 12); // RIGHT
        }
        let mut menu_fb = [0u8; 1024];
        m.copy_framebuffer(&mut menu_fb);
        maybe_dump(&m, "REAL-ROM", "00_main_menu", &menu_fb);
        tap_key(&mut m, 1, 2, 4, 30); // EXE

        run_session("REAL-ROM", &mut m);
        assert!(
            m.cpu.sleeping && m.cpu.pc >= 0x8000_0000,
            "REAL-ROM did not return cleanly to Casio OS Main Menu (PC=0x{:08X})",
            m.cpu.pc
        );
    }

    println!("ALL VERIFICATION CHECKS PASSED!");
}
