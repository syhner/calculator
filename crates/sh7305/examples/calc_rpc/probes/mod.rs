//! Live silicon-vs-emulator hardware probe runner and suite builders.

pub(crate) mod deep_parity;
pub(crate) mod dsp;
pub(crate) mod isa_sweep;
pub(crate) mod mmu_mbt;
pub(crate) mod periph;

use std::process;

use sh7305::Machine;

use crate::asm::Asm;
use crate::protocol::*;
use crate::usb_client::UsbRpcClient;

// ---------------------------------------------------------------------------
// Live Silicon-vs-Emulator Hardware Probe Suites (run via USB EXEC!)
// ---------------------------------------------------------------------------

/// Runs a probe snippet (which writes `names.len()` u32 words to `out_buf` @ r4)
/// on both the local `sh7305::Machine` emulator AND the live USB calculator,
/// then prints a side-by-side comparison table.
pub(crate) fn run_live_probe(
    suite_name: &str,
    flags: u32,
    code: &[u8],
    names: &[String],
    emu_only: bool,
) -> (Vec<u32>, Option<Vec<u32>>) {
    let out_len = (names.len() * 4) as u32;
    assert!(out_len <= MAX_OUT);

    // 1. Run in local emulator (always first as safety dry-run!)
    let mut m = Machine::new();
    let code_base: u32 = 0x8802_07C8;
    let out_base: u32 = 0x8801_EFC0;
    let scratch_base: u32 = 0x8801_FFC0;
    let sp_init: u32 = 0x8801_E7B8;
    let ret_sentinel: u32 = 0x8800_0000;

    for (i, &b) in code.iter().enumerate() {
        m.bus
            .write8(code_base + i as u32, b)
            .expect("write emu code");
    }
    // Match Casio OS boot-written 0xA44C latches so non-destructive MMIO reads compare cleanly
    let _ = m.bus.write16(0xA44C_0004, 0xC000);
    let _ = m.bus.write8(0xA44C_0006, 0x20);
    let _ = m.bus.write8(0xA44C_0020, 0x04);
    m.bus.ccr = 0x0000_0105; // match Casio OS live CCR (OCE=1, CB=1, ICE=1)
    let _ = m.bus.write32(0xA415_0030, 0x002A_3086); // match Casio OS live MSTPCR0 (DMAC bit 21 = 1)
    let _ = m.bus.write32(0xA415_0038, 0xF7EF_FF8F); // match Casio OS live MSTPCR2
    let entry = if (flags & EXEC_FLAG_UNCACHED) != 0 {
        code_base | 0x2000_0000
    } else {
        code_base
    };
    m.cpu.pc = entry;
    m.cpu.pr = ret_sentinel;
    m.cpu.r[4] = out_base;
    m.cpu.r[5] = out_len;
    m.cpu.r[6] = scratch_base;
    m.cpu.r[7] = entry;
    m.cpu.r[15] = sp_init;
    m.cpu.sr = 0x4000_00F0; // privileged, IMASK=15, BL=0

    let mut emu_fault: Option<u32> = None;
    let mut returned = false;
    for _ in 0..5_000_000u64 {
        if m.cpu.pc == ret_sentinel {
            returned = true;
            break;
        }
        if m.cpu.last_illegal.is_some() {
            if m.cpu.vbr == 0 {
                emu_fault = Some(0x180);
                break;
            }
            m.cpu.last_illegal = None;
        }
        m.step_instruction();
    }
    if !returned && emu_fault.is_none() {
        panic!(
            "Probe '{suite_name}' DID NOT RETURN in emulator (PC=0x{:08X}, SR=0x{:08X}, VBR=0x{:08X}, sleeping={}) — aborting before touching live silicon!",
            m.cpu.pc, m.cpu.sr, m.cpu.vbr, m.cpu.sleeping
        );
    }

    let mut emu_vals = vec![0u32; names.len()];
    for (i, slot) in emu_vals.iter_mut().enumerate() {
        *slot = m.bus.read32(out_base + (i as u32) * 4).unwrap_or(0);
    }

    if emu_only {
        println!("=== Probe '{suite_name}' (EMU ONLY, fault={emu_fault:X?}) ===");
        for (i, name) in names.iter().enumerate() {
            println!(
                "  [{i:02}] {name:<32} EMU=0x{:08X} ({})",
                emu_vals[i], emu_vals[i]
            );
        }
        return (emu_vals, None);
    }

    // 2. Run on live physical calculator over USB!
    let mut c = UsbRpcClient::open().unwrap_or_else(|e| {
        eprintln!("USB Error: {e}");
        process::exit(1);
    });
    let resp = c.exec(flags, out_len, code).unwrap_or_else(|e| {
        eprintln!("USB EXEC Error: {e}");
        process::exit(1);
    });
    if resp.status == STATUS_EXEC_EXCEPTION {
        let expevt = u32::from_be_bytes(resp.payload[0..4].try_into().unwrap());
        let tea = u32::from_be_bytes(resp.payload[4..8].try_into().unwrap());
        let spc = u32::from_be_bytes(resp.payload[8..12].try_into().unwrap());
        let ssr = u32::from_be_bytes(resp.payload[12..16].try_into().unwrap());
        let tra = u32::from_be_bytes(resp.payload[16..20].try_into().unwrap());
        println!(
            "=== Probe '{suite_name}' CAUGHT SILICON EXCEPTION: EXPEVT=0x{expevt:X} TEA=0x{tea:08X} SPC=0x{spc:08X} SSR=0x{ssr:08X} TRA=0x{tra:X} (emu_fault={emu_fault:X?}) ==="
        );
        return (emu_vals, None);
    }
    assert_eq!(
        resp.status, STATUS_OK,
        "unexpected RPC status {}",
        resp.status
    );

    let mut real_vals = vec![0u32; names.len()];
    for (i, chunk) in resp.payload.as_chunks::<4>().0.iter().enumerate() {
        if i < real_vals.len() {
            real_vals[i] = u32::from_be_bytes(*chunk);
        }
    }

    println!(
        "=== Live Silicon vs Emulator: '{suite_name}' ({} fields) ===",
        names.len()
    );
    let mut matched = 0usize;
    let mut differed = 0usize;
    let verbose_ok = names.len() <= 80;
    for (i, name) in names.iter().enumerate() {
        let r = real_vals[i];
        let e = emu_vals[i];
        if r == e {
            matched += 1;
            if verbose_ok {
                println!("  OK   [{i:02}] {name:<32} 0x{r:08X}");
            }
        } else {
            differed += 1;
            println!(
                "  DIFF [{i:02}] {name:<32} REAL=0x{r:08X} ({r:>10})  EMU=0x{e:08X} ({e:>10})"
            );
        }
    }
    println!("Summary: {matched} matched, {differed} differed\n");
    (emu_vals, Some(real_vals))
}

pub(super) fn emit_probe_rec(a: &mut Asm, names: &mut Vec<String>, name: &str, reg: u16) {
    let idx = names.len();
    names.push(name.to_string());
    if idx < 16 {
        a.mov_l_store_disp(reg, 4, idx as u16);
    } else {
        a.mov_l_lit(3, (idx * 4) as u32);
        a.add_reg(4, 3);
        a.mov_l_store(reg, 3);
    }
}

/// Emits a wait for `ticks` of RTC R64CNT (128 Hz; each tick = 7.8125 ms).
/// Clobbers r0, r1, r2, r3.
pub(super) fn emit_wait_r64_probe(a: &mut Asm, ticks: u8) {
    let l_edge = a.uid("r64_edge");
    let l_wait = a.uid("r64_wait");
    a.mov_l_lit(1, 0xA413_FEC0); // R64CNT
    a.mov_b_load(1, 2);
    a.extu_b(2, 2);
    // Wait for first edge so we start on a clean 1/128s boundary
    a.label(&l_edge);
    a.mov_b_load(1, 0);
    a.extu_b(0, 0);
    a.cmp_eq(2, 0);
    a.bt(&l_edge);
    a.mov_reg(0, 2); // start tick
    a.mov_imm(3, ticks as i8);
    a.label(&l_wait);
    a.mov_b_load(1, 0);
    a.extu_b(0, 0);
    a.sub_reg(2, 0);
    a.mov_l_lit(1, 0x7F);
    a.and_reg(1, 0);
    a.mov_l_lit(1, 0xA413_FEC0);
    a.cmp_hs(3, 0); // T=1 if elapsed >= ticks
    a.bf(&l_wait);
}
