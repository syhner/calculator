//! Headless SH7305 ROM tracer for debugging boot sequences and MMIO traffic.
//!
//! Usage:
//!   cargo run --release -p sh7305 --example trace_rom -- <rom.bin> [max_steps] [--wake] [--disasm <hex> <count>] [--break <hex>] [--watch-call <hex>]

use std::collections::{BTreeMap, VecDeque};
use std::env;
use std::fs;
use std::process;

use sh7305::Machine;

fn parse_hex(s: &str) -> Option<u32> {
    let s = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    u32::from_str_radix(s, 16).ok()
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        eprintln!(
            "Usage: {} <rom.bin> [max_steps] [--wake] [--disasm <hex> <count>] [--break <hex>]",
            args[0]
        );
        process::exit(1);
    }

    let rom_path = &args[1];
    let rom = fs::read(rom_path).unwrap_or_else(|e| {
        eprintln!("Failed to read {rom_path}: {e}");
        process::exit(1);
    });

    let mut m = Machine::new();
    m.load_rom(&rom);

    // Optional static disassembly mode
    if let Some(pos) = args.iter().position(|a| a == "--disasm") {
        let addr = args
            .get(pos + 1)
            .and_then(|s| parse_hex(s))
            .unwrap_or(0x8001_0000);
        let count: usize = args.get(pos + 2).and_then(|s| s.parse().ok()).unwrap_or(64);
        for (pc, op, text) in m.disassemble_at(addr, count) {
            // Also show PC-relative mov.l / mov.w literal value if applicable
            let extra = if (op & 0xF000) == 0xD000 {
                let disp = (op & 0xFF) as u32;
                let lit_addr = (pc & !3).wrapping_add(4 + disp * 4);
                let val = u32::from_be_bytes([
                    m.bus.peek8(lit_addr),
                    m.bus.peek8(lit_addr + 1),
                    m.bus.peek8(lit_addr + 2),
                    m.bus.peek8(lit_addr + 3),
                ]);
                format!("  ; [0x{lit_addr:08X}] = 0x{val:08X}")
            } else if (op & 0xF000) == 0x9000 {
                let disp = (op & 0xFF) as u32;
                let lit_addr = pc.wrapping_add(4 + disp * 2);
                let val = u16::from_be_bytes([m.bus.peek8(lit_addr), m.bus.peek8(lit_addr + 1)]);
                format!("  ; [0x{lit_addr:08X}] = 0x{val:04X}")
            } else {
                String::new()
            };
            println!("0x{pc:08X}: {op:04X}  {text:<28}{extra}");
        }
        return;
    }

    let max_steps: u64 = args
        .get(2)
        .filter(|s| !s.starts_with("--"))
        .and_then(|s| s.parse().ok())
        .unwrap_or(500_000);
    let wake = args.iter().any(|a| a == "--wake");
    let break_pc = args
        .iter()
        .position(|a| a == "--break")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| parse_hex(s));
    let key_seq: Vec<(u8, u8)> = args
        .iter()
        .position(|a| a == "--keys")
        .and_then(|i| args.get(i + 1))
        .map(|s| {
            s.split(';')
                .filter_map(|pair| {
                    let (r, c) = pair.split_once(',')?;
                    Some((r.parse::<u8>().ok()?, c.parse::<u8>().ok()?))
                })
                .collect()
        })
        .unwrap_or_default();
    let trace_key = args.iter().any(|a| a == "--trace-key");
    let trace_history = break_pc.is_some();

    let mut hot_pcs: BTreeMap<u32, u64> = BTreeMap::new();
    let mut last_illegal = None;
    let mut woke = false;
    let mut history: VecDeque<(u64, u32, u32, u32, u32)> = VecDeque::with_capacity(256);
    let mut key_idx = 0usize;
    let mut key_held: Option<(u8, u8, u64)> = None;
    let mut next_key_step: u64 = 0;
    let mut trace_left = 0usize;

    for step in 0..max_steps {
        let pc = m.cpu.pc;
        *hot_pcs.entry(pc).or_insert(0) += 1;

        if trace_left > 0 {
            let op = m.bus.peek16(pc);
            let text = sh7305::disasm::disassemble(op, pc);
            println!(
                "  [{step}] 0x{pc:08X}: {op:04X} {text:<24} R0={:08X} R1={:08X} R2={:08X} R4={:08X} SR={:08X}",
                m.cpu.r[0], m.cpu.r[1], m.cpu.r[2], m.cpu.r[4], m.cpu.sr
            );
            trace_left -= 1;
        }

        if trace_history {
            if history.len() >= 200 {
                history.pop_front();
            }
            history.push_back((step, pc, m.cpu.r[0], m.cpu.r[4], m.cpu.pr));
            if Some(pc) == break_pc {
                println!("=== Hit breakpoint 0x{pc:08X} at step {step} ===");
                println!("Last {} instructions:", history.len());
                for &(st, hpc, r0, r4, pr) in &history {
                    let op = m.bus.peek16(hpc);
                    let text = sh7305::disasm::disassemble(op, hpc);
                    println!(
                        "  [{st}] 0x{hpc:08X}: {op:04X} {text:<24} R0={r0:08X} R4={r4:08X} PR={pr:08X}"
                    );
                }
                break;
            }
        }

        m.step_instruction();

        if let Some((r, c, release_at)) = key_held {
            if step >= release_at {
                m.set_key(r, c, false);
                key_held = None;
                next_key_step = step + 2_000_000;
            }
        } else if key_idx < key_seq.len() && m.cpu.sleeping && step >= next_key_step {
            let (r, c) = key_seq[key_idx];
            key_idx += 1;
            println!("[step {step}] Pressing key ({r}, {c})");
            m.set_key(r, c, true);
            key_held = Some((r, c, step + 500_000));
            if trace_key {
                trace_left = 150;
            }
        }

        if wake && !woke && m.cpu.sleeping {
            println!(
                "[step {step}] Entered SLEEP at 0x{:08X}, pressing AC/ON...",
                m.cpu.pc
            );
            woke = true;
            m.set_key(0, 0, true);
        }
        if wake && woke && step % 500_000 == 0 {
            m.set_key(0, 0, false);
        }

        if m.cpu.last_illegal != last_illegal {
            last_illegal = m.cpu.last_illegal;
            if let Some((ipc, op)) = last_illegal {
                println!("[step {step}] ILLEGAL OPCODE at 0x{ipc:08X}: 0x{op:04X}");
            }
        }
        if m.cpu.halted {
            println!("[step {step}] CPU halted at 0x{:08X}", m.cpu.pc);
            break;
        }
    }

    println!("=== Finished (steps <= {max_steps}) ===");
    println!(
        "PC=0x{:08X} SR=0x{:08X} PR=0x{:08X} VBR=0x{:08X} GBR=0x{:08X} SLEEP={} INTEVT=0x{:X} EXPEVT=0x{:X}",
        m.cpu.pc,
        m.cpu.sr,
        m.cpu.pr,
        m.cpu.vbr,
        m.cpu.gbr,
        m.cpu.sleeping,
        m.bus.intevt,
        m.bus.expevt
    );
    for row in 0..4 {
        let i = row * 4;
        println!(
            "R{:02}=0x{:08X} R{:02}=0x{:08X} R{:02}=0x{:08X} R{:02}=0x{:08X}",
            i,
            m.cpu.r[i],
            i + 1,
            m.cpu.r[i + 1],
            i + 2,
            m.cpu.r[i + 2],
            i + 3,
            m.cpu.r[i + 3]
        );
    }

    println!("\n=== Disassembly @ PC ===");
    for (pc, op, text) in m.disassemble_at(m.cpu.pc, 8) {
        println!("  0x{pc:08X}: {op:04X}  {text}");
    }

    println!("\n=== Top 10 Hot PCs ===");
    let mut ranked: Vec<(u32, u64)> = hot_pcs.into_iter().collect();
    ranked.sort_by_key(|a| std::cmp::Reverse(a.1));
    for (pc, hits) in ranked.into_iter().take(10) {
        let op = m.bus.peek16(pc);
        let text = sh7305::disasm::disassemble(op, pc);
        println!("  0x{pc:08X} ({hits:>8} hits): {op:04X}  {text}");
    }

    println!("\n=== Recent Unhandled MMIO ===");
    for line in m.bus.mmio_log_lines() {
        println!("  {line}");
    }

    let mut fb = [0u8; 1024];
    m.copy_framebuffer(&mut fb);
    let lit_pixels: u32 = fb.iter().map(|b| b.count_ones()).sum();
    println!(
        "\nLCD ON={} lit_pixels={} raw_ram_nonzero={} regs={:02X?}",
        m.bus.lcd.is_on(),
        lit_pixels,
        m.bus.lcd.raw_ram_non_zero(),
        m.bus.lcd.regs()
    );
    if lit_pixels > 0 {
        println!("=== LCD (128x64) ===");
        for y in 0..64 {
            let mut row = String::with_capacity(128);
            for x in 0..128 {
                let on = (fb[y * 16 + (x >> 3)] & (0x80 >> (x & 7))) != 0;
                row.push(if on { '#' } else { ' ' });
            }
            if row.contains('#') {
                println!("{y:02}: |{row}|");
            }
        }
    }
}
