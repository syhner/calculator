//! SH7305 Hardware Probe `.g1a` builder, in-emulator runner, and real-vs-emulator diff tool.
//!
//! Usage:
//!   cargo run --release -p sh7305 --example probe_tool -- build <out.g1a>
//!   cargo run --release -p sh7305 --example probe_tool -- run <rom.bin> <probe.g1a> <out.bin>
//!   cargo run --release -p sh7305 --example probe_tool -- diff <real_probe.bin> <emu_probe.bin>
//!   cargo run --release -p sh7305 --example probe_tool -- dump <probe.bin>

#[path = "../common/asm.rs"]
mod asm;
mod builder;
#[path = "../common/g1a.rs"]
mod g1a;

use std::env;
use std::fs;
use std::process;

use sh7305::Machine;

use builder::{PROBE_BUF_SIZE, PROBE_MAGIC_HI, PROBE_MAGIC_LO, PROBE_VERSION, build_probe_g1a};

fn parse_probe_bin(data: &[u8]) -> Result<Vec<u32>, String> {
    if data.len() < 16 {
        return Err(format!("PROBE.BIN too short ({} bytes)", data.len()));
    }
    let words: Vec<u32> = data
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&c| u32::from_be_bytes(c))
        .collect();
    if words[0] != PROBE_MAGIC_HI || words[1] != PROBE_MAGIC_LO {
        return Err(format!("bad magic: 0x{:08X} 0x{:08X}", words[0], words[1]));
    }
    if words[2] != PROBE_VERSION {
        return Err(format!("unsupported version {}", words[2]));
    }
    let count = words[3] as usize;
    if count > words.len() {
        return Err(format!("count {count} exceeds {} words", words.len()));
    }
    Ok(words[..count].to_vec())
}

fn run_in_emulator(rom_path: &str, g1a_path: &str, out_path: &str) {
    let mut rom = fs::read(rom_path).unwrap_or_else(|e| panic!("read {rom_path}: {e}"));
    let probe_g1a = fs::read(g1a_path).unwrap_or_else(|e| panic!("read {g1a_path}: {e}"));

    // Locate @PHYSIUM in Storage Memory (0x270000.., launched by KEY_I) and swap its image in-memory.
    let needle = b"@PHYSIUM";
    let rel_pos = rom[0x27_0000..]
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("could not find @PHYSIUM add-in inside Storage Memory to inject PROBE.g1a");
    let g1a_off = 0x27_0000 + rel_pos - 0x20;
    let orig_size = u32::from_be_bytes([
        rom[g1a_off + 0x1F0],
        rom[g1a_off + 0x1F1],
        rom[g1a_off + 0x1F2],
        rom[g1a_off + 0x1F3],
    ]) as usize;
    assert!(
        probe_g1a.len() <= orig_size,
        "PROBE.g1a ({}) exceeds @PHYSIUM slot ({orig_size})",
        probe_g1a.len()
    );
    // Keep the Storage Memory file size consistent with @PHYSIUM's existing fls0 directory entry
    // by padding the in-memory copy to orig_size and updating header size bytes accordingly.
    let mut padded = probe_g1a.clone();
    padded.resize(orig_size, 0);
    let sz32 = orig_size as u32;
    padded[0x0E] = (sz32.wrapping_add(0x41) as u8) ^ 0xFF;
    for (i, b) in sz32.to_be_bytes().iter().enumerate() {
        padded[0x10 + i] = b ^ 0xFF;
    }
    padded[0x14] = (sz32.wrapping_add(0xB8) as u8) ^ 0xFF;
    padded[0x1F0..0x1F4].copy_from_slice(&sz32.to_be_bytes());
    rom[g1a_off..g1a_off + orig_size].copy_from_slice(&padded);

    let mut m = Machine::new();
    m.load_rom(&rom);

    let step_frames = |m: &mut Machine, frames: usize| {
        for _ in 0..frames {
            let cyc = m.cpu_hz() / 60;
            m.step_cycles(cyc);
        }
    };
    let tap = |m: &mut Machine, key: (u8, u8), settle: usize| {
        m.set_key(key.0, key.1, true);
        step_frames(m, 3);
        m.set_key(key.0, key.1, false);
        step_frames(m, settle);
    };

    // Cold boot to Main Menu (full 2.35 MB uncached P2 ROM checksum takes ~150 frames on real silicon)
    let mut fb = [0u8; 1024];
    for _ in 0..240 {
        step_frames(&mut m, 1);
        m.copy_framebuffer(&mut fb);
        let lit: u32 = fb.iter().map(|b| b.count_ones()).sum();
        if m.cpu.sleeping && m.bus.lcd.is_on() && lit > 200 {
            break;
        }
    }
    m.copy_framebuffer(&mut fb);
    let lit: u32 = fb.iter().map(|b| b.count_ones()).sum();
    if !m.bus.lcd.is_on() || lit <= 200 {
        tap(&mut m, (0, 0), 45); // AC/ON
    } else {
        step_frames(&mut m, 15);
    }

    // Launch slot I (@PHYSIUM -> replaced with PROBE.g1a), allow up to 360 frames (~6s)
    const KEY_I: (u8, u8) = (5, 4);
    m.set_key(KEY_I.0, KEY_I.1, true);
    step_frames(&mut m, 3);
    m.set_key(KEY_I.0, KEY_I.1, false);
    for _frame in 0..360 {
        let cyc = m.cpu_hz() / 60;
        m.step_cycles(cyc);
        m.copy_framebuffer(&mut fb);
        if m.cpu.sleeping && (fb[24 * 16 + 4] == 0xFF || fb[24 * 16 + 4] == 0xAA) {
            break;
        }
    }

    // Verify status banner on row 24 (0xFF = OK, 0xAA = Bfile error)
    m.copy_framebuffer(&mut fb);
    let banner_byte = fb[24 * 16 + 4];
    println!(
        "Emulator PROBE.g1a finished: PC=0x{:08X} SLEEP={} banner=0x{banner_byte:02X} ({})",
        m.cpu.pc,
        m.cpu.sleeping,
        if banner_byte == 0xFF {
            "OK"
        } else if banner_byte == 0xAA {
            "BFILE_ERR"
        } else {
            "UNKNOWN"
        }
    );
    if banner_byte != 0xFF {
        eprintln!(
            "DIAG: EXPEVT=0x{:X} INTEVT=0x{:X} TEA=0x{:08X} SPC=0x{:08X} PC=0x{:08X} PR=0x{:08X} R12=0x{:08X} R14=0x{:08X} R15=0x{:08X}",
            m.bus.expevt,
            m.bus.intevt,
            m.bus.tea,
            m.cpu.spc,
            m.cpu.pc,
            m.cpu.pr,
            m.cpu.r[12],
            m.cpu.r[14],
            m.cpu.r[15]
        );
        for y in 0..64 {
            let mut row = String::with_capacity(128);
            for x in 0..128 {
                let on = (fb[y * 16 + (x >> 3)] & (0x80 >> (x & 7))) != 0;
                row.push(if on { '#' } else { ' ' });
            }
            eprintln!("{y:02}: |{row}|");
        }
    }
    assert_eq!(
        banner_byte, 0xFF,
        "PROBE.g1a did not report OK banner (got 0x{banner_byte:02X})"
    );

    // Extract PROBE.BIN payload directly from emulated NOR Flash (Storage Memory 0x270000..0x3F0000)
    let flash = m.export_flash();
    let magic = b"SH7305PR";
    let pos = flash[0x27_0000..]
        .windows(magic.len())
        .position(|w| w == magic)
        .map(|p| 0x27_0000 + p)
        .expect("PROBE.BIN (SH7305PR) not found in emulated flash Storage Memory!");
    let payload = &flash[pos..pos + PROBE_BUF_SIZE];
    fs::write(out_path, payload).unwrap_or_else(|e| panic!("write {out_path}: {e}"));
    println!("Extracted {PROBE_BUF_SIZE}-byte PROBE.BIN from flash @ 0x{pos:06X} -> {out_path}");
}

fn dump_probe(path: &str, names: &[String]) {
    let data = fs::read(path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    let words = parse_probe_bin(&data).unwrap_or_else(|e| panic!("{path}: {e}"));
    for (i, &w) in words.iter().enumerate() {
        let name = names.get(i).map(String::as_str).unwrap_or("UNKNOWN");
        println!("  [{i:03}] {name:<32} = 0x{w:08X} ({w})");
    }
}

fn diff_probes(real_path: &str, emu_path: &str, names: &[String]) {
    let real_words = parse_probe_bin(&fs::read(real_path).expect("read real")).expect("parse real");
    let emu_words = parse_probe_bin(&fs::read(emu_path).expect("read emu")).expect("parse emu");
    let n = real_words.len().min(emu_words.len());
    let mut diffs = 0usize;
    println!("Comparing {n} probe fields: REAL ({real_path}) vs EMU ({emu_path})");
    println!("{:-<90}", "");
    for i in 0..n {
        let name = names.get(i).map(String::as_str).unwrap_or("UNKNOWN");
        let r = real_words[i];
        let e = emu_words[i];
        if r != e {
            diffs += 1;
            let extra = if (name.starts_with("BENCH_") || name.contains("_RATE_")) && r > 0 {
                format!("  (emu/real = {:.2}x)", (e as f64) / (r as f64))
            } else {
                String::new()
            };
            println!(
                "DIFF [{i:03}] {name:<32} REAL=0x{r:08X} ({r:>10})  EMU=0x{e:08X} ({e:>10}){extra}"
            );
        }
    }
    println!("{:-<90}", "");
    println!(
        "Summary: {} matched, {diffs} differed (out of {n})",
        n - diffs
    );
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let (g1a, names) = build_probe_g1a();
    match args.get(1).map(String::as_str) {
        Some("build") => {
            let out = args.get(2).map(String::as_str).unwrap_or("PROBE.g1a");
            fs::write(out, &g1a).unwrap_or_else(|e| panic!("write {out}: {e}"));
            println!(
                "Built {out} ({} bytes, {} probe fields)",
                g1a.len(),
                names.len()
            );
        }
        Some("run") => {
            let rom = args
                .get(2)
                .expect("usage: run <rom.bin> <probe.g1a> <out.bin>");
            let g1a_path = args
                .get(3)
                .expect("usage: run <rom.bin> <probe.g1a> <out.bin>");
            let out = args
                .get(4)
                .expect("usage: run <rom.bin> <probe.g1a> <out.bin>");
            run_in_emulator(rom, g1a_path, out);
        }
        Some("dump") => {
            let path = args.get(2).expect("usage: dump <probe.bin>");
            dump_probe(path, &names);
        }
        Some("diff") => {
            let real = args.get(2).expect("usage: diff <real.bin> <emu.bin>");
            let emu = args.get(3).expect("usage: diff <real.bin> <emu.bin>");
            diff_probes(real, emu, &names);
        }
        _ => {
            eprintln!("Usage:");
            eprintln!("  probe_tool build <out.g1a>");
            eprintln!("  probe_tool run <rom.bin> <probe.g1a> <out.bin>");
            eprintln!("  probe_tool dump <probe.bin>");
            eprintln!("  probe_tool diff <real_probe.bin> <emu_probe.bin>");
            process::exit(1);
        }
    }
}
