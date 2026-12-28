//! Live silicon-vs-emulator hardware probe runner and suite builders.

pub(crate) mod deep_parity;
pub(crate) mod dsp;
pub(crate) mod isa_sweep;
pub(crate) mod mmu_mbt;
pub(crate) mod periph;

use std::fs;
use std::path::Path;
use std::process;

use sh7305::Machine;

use crate::asm::Asm;
use crate::protocol::*;
use crate::usb_client::UsbRpcClient;

pub(crate) const FIXTURE_MAGIC: [u8; 8] = *b"SH73FIX1";

pub(crate) struct ProbeSpec {
    pub(crate) name: &'static str,
    pub(crate) flags: u32,
    pub(crate) code: Vec<u8>,
    pub(crate) fields: Vec<String>,
}

/// Captures a binary fixture file from live SH7305 silicon by running each probe
/// twice on the connected calculator (asserting 100% repeatability) and verifying
/// the local emulator dry-run matches before writing.
pub(crate) fn capture_silicon_fixtures(specs: &[ProbeSpec], out_path: &Path) {
    let mut c = UsbRpcClient::open().unwrap_or_else(|e| {
        eprintln!("USB Error: {e}");
        process::exit(1);
    });
    let pvr_bytes = c.read_mem(0xFF00_0030, 4, 1).expect("read PVR");
    let pvr = u32::from_be_bytes(pvr_bytes.try_into().unwrap());
    println!("Connected to SH7305 silicon (PVR=0x{pvr:08X})");

    let mut blob = Vec::new();
    blob.extend_from_slice(&FIXTURE_MAGIC);
    blob.extend_from_slice(&pvr.to_be_bytes());
    blob.extend_from_slice(&(specs.len() as u32).to_be_bytes());

    let mut total_fields = 0usize;
    for spec in specs {
        let out_len = (spec.fields.len() * 4) as u32;
        assert!(out_len <= MAX_OUT, "probe {} exceeds MAX_OUT", spec.name);

        // Safety dry-run on local emulator first.
        let (emu_vals, emu_fault) =
            run_emu_probe(spec.name, spec.flags, &spec.code, spec.fields.len());

        // Run twice on live physical calculator and require 100% identical outputs.
        let run1 = exec_silicon_probe(&mut c, spec.flags, out_len, &spec.code, spec.fields.len());
        let run2 = exec_silicon_probe(&mut c, spec.flags, out_len, &spec.code, spec.fields.len());
        assert_eq!(
            run1, run2,
            "Probe '{}' was not deterministic across two consecutive silicon runs!",
            spec.name
        );

        let (expected_fault, silicon_vals) = run1;
        assert_eq!(
            emu_fault, expected_fault,
            "Probe '{}' fault mismatch: emu={emu_fault:X?} silicon={expected_fault:X?}",
            spec.name
        );
        if expected_fault == 0 {
            for (i, field) in spec.fields.iter().enumerate() {
                assert_eq!(
                    emu_vals[i], silicon_vals[i],
                    "Probe '{}' field [{i}] {field}: emu=0x{:08X} != silicon=0x{:08X}",
                    spec.name, emu_vals[i], silicon_vals[i]
                );
            }
        }

        let name_bytes = spec.name.as_bytes();
        blob.extend_from_slice(&(name_bytes.len() as u32).to_be_bytes());
        blob.extend_from_slice(name_bytes);
        blob.extend_from_slice(&spec.flags.to_be_bytes());
        blob.extend_from_slice(&expected_fault.to_be_bytes());
        blob.extend_from_slice(&(spec.code.len() as u32).to_be_bytes());
        blob.extend_from_slice(&spec.code);
        blob.extend_from_slice(&(spec.fields.len() as u32).to_be_bytes());
        for (i, field) in spec.fields.iter().enumerate() {
            let fbytes = field.as_bytes();
            blob.extend_from_slice(&(fbytes.len() as u32).to_be_bytes());
            blob.extend_from_slice(fbytes);
            blob.extend_from_slice(&silicon_vals[i].to_be_bytes());
        }

        total_fields += spec.fields.len();
        println!(
            "  CAPTURED {:<18} {:>5}B code, {:>3} fields, fault=0x{:X}",
            spec.name,
            spec.code.len(),
            spec.fields.len(),
            expected_fault
        );
    }

    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).unwrap_or_else(|e| panic!("mkdir {}: {e}", parent.display()));
    }
    fs::write(out_path, &blob).unwrap_or_else(|e| panic!("write {}: {e}", out_path.display()));
    println!(
        "Wrote {} suites ({total_fields} silicon-verified fields, {} bytes) -> {}",
        specs.len(),
        blob.len(),
        out_path.display()
    );
}

fn exec_silicon_probe(
    c: &mut UsbRpcClient,
    flags: u32,
    out_len: u32,
    code: &[u8],
    field_count: usize,
) -> (u32, Vec<u32>) {
    let resp = c.exec(flags, out_len, code).unwrap_or_else(|e| {
        eprintln!("USB EXEC Error: {e}");
        process::exit(1);
    });
    if resp.status == STATUS_EXEC_EXCEPTION {
        let expevt = u32::from_be_bytes(resp.payload[0..4].try_into().unwrap());
        return (expevt, vec![0u32; field_count]);
    }
    assert_eq!(
        resp.status, STATUS_OK,
        "unexpected RPC status {}",
        resp.status
    );
    let mut vals = vec![0u32; field_count];
    for (i, chunk) in resp.payload.as_chunks::<4>().0.iter().enumerate() {
        if i < vals.len() {
            vals[i] = u32::from_be_bytes(*chunk);
        }
    }
    (0, vals)
}

fn run_emu_probe(suite_name: &str, flags: u32, code: &[u8], field_count: usize) -> (Vec<u32>, u32) {
    let mut m = Machine::new();
    let code_base: u32 = 0x8802_07C8;
    let out_base: u32 = 0x8801_EFC0;
    let scratch_base: u32 = 0x8801_FFC0;
    let sp_init: u32 = 0x8801_E7B8;
    let ret_sentinel: u32 = 0x8800_0000;
    let out_len = (field_count * 4) as u32;

    for (i, &b) in code.iter().enumerate() {
        m.bus
            .write8(code_base + i as u32, b)
            .expect("write emu code");
    }
    let _ = m.bus.write16(0xA44C_0004, 0xC000);
    let _ = m.bus.write8(0xA44C_0006, 0x20);
    let _ = m.bus.write8(0xA44C_0020, 0x04);
    m.bus.ccr = 0x0000_0105;
    let _ = m.bus.write32(0xA415_0030, 0x002A_3086);
    let _ = m.bus.write32(0xA415_0038, 0xF7EF_FF8F);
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
    m.cpu.sr = 0x4000_00F0;

    let mut emu_fault: u32 = 0;
    let mut returned = false;
    for _ in 0..5_000_000u64 {
        if m.cpu.pc == ret_sentinel {
            returned = true;
            break;
        }
        if m.cpu.last_illegal.is_some() {
            if m.cpu.vbr == 0 {
                emu_fault = 0x180;
                break;
            }
            m.cpu.last_illegal = None;
        }
        m.step_instruction();
    }
    if !returned && emu_fault == 0 {
        panic!(
            "Probe '{suite_name}' DID NOT RETURN in emulator (PC=0x{:08X}, SR=0x{:08X}, VBR=0x{:08X}, sleeping={})",
            m.cpu.pc, m.cpu.sr, m.cpu.vbr, m.cpu.sleeping
        );
    }

    let mut emu_vals = vec![0u32; field_count];
    for (i, slot) in emu_vals.iter_mut().enumerate() {
        *slot = m.bus.read32(out_base + (i as u32) * 4).unwrap_or(0);
    }
    (emu_vals, emu_fault)
}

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
    let (emu_vals, emu_fault_code) = run_emu_probe(suite_name, flags, code, names.len());
    let emu_fault = (emu_fault_code != 0).then_some(emu_fault_code);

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
