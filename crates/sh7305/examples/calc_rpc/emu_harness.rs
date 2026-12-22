//! Emulator end-to-end verification of `RPC.g1a` via virtual USB syscall harness.

use std::fs;

use sh7305::Machine;

use crate::asm::Asm;
use crate::protocol::*;
use crate::rpc_g1a::build_rpc_g1a;
use crate::usb_client::RpcResponse;

// ---------------------------------------------------------------------------
// Emulator end-to-end verification of RPC.g1a (virtual USB syscall harness)
// ---------------------------------------------------------------------------

pub(crate) fn build_demo_add_snippet() -> Vec<u8> {
    // Writes 0x1234_5678 and (r5 + 0x1000) to out_buf[0..2], returns 0xCAFE_BABE in r0
    let mut a = Asm::new();
    a.mov_l_lit(0, 0x1234_5678);
    a.mov_l_store_disp(0, 4, 0);
    a.mov_l_lit(1, 0x1000);
    a.add_reg(5, 1);
    a.mov_l_store_disp(1, 4, 1);
    a.mov_l_lit(0, 0xCAFE_BABE);
    a.rts();
    a.nop();
    a.finish(0)
}

pub(crate) fn build_demo_fault_snippet() -> Vec<u8> {
    // Intentionally executes illegal opcode 0xFFFD to verify VBR recovery!
    let mut a = Asm::new();
    a.emit(0xFFFD);
    a.rts();
    a.nop();
    a.finish(0)
}

pub(crate) fn run_emu_test(rom_path: &str) {
    let mut rom = fs::read(rom_path).unwrap_or_else(|e| panic!("read {rom_path}: {e}"));
    let rpc_g1a = build_rpc_g1a();
    println!("Built RPC.g1a ({} bytes)", rpc_g1a.len());

    // Inject RPC.g1a into @PHYSIUM slot in-memory to boot it via Casio OS MMU
    let needle = b"@PHYSIUM";
    let rel_pos = rom[0x27_0000..]
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("could not find @PHYSIUM in Storage Memory");
    let g1a_off = 0x27_0000 + rel_pos - 0x20;
    let orig_size = u32::from_be_bytes([
        rom[g1a_off + 0x1F0],
        rom[g1a_off + 0x1F1],
        rom[g1a_off + 0x1F2],
        rom[g1a_off + 0x1F3],
    ]) as usize;
    assert!(rpc_g1a.len() <= orig_size);
    let mut padded = rpc_g1a.clone();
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

    // Cold boot to Main Menu
    let mut fb = [0u8; 1024];
    for _ in 0..240 {
        step_frames(&mut m, 1);
        m.copy_framebuffer(&mut fb);
        let lit: u32 = fb.iter().map(|b| b.count_ones()).sum();
        if m.cpu.sleeping && m.bus.lcd.is_on() && lit > 200 {
            break;
        }
    }

    // Launch @PHYSIUM -> RPC.g1a (KEY_I = (5, 4))
    m.set_key(5, 4, true);
    step_frames(&mut m, 3);
    m.set_key(5, 4, false);

    // Prepare a queue of virtual USB requests to feed into Comm_Read1 / Comm_ReadN
    // Start with stray noise bytes to verify magic resync
    let mut host_to_calc: Vec<u8> = vec![0x00, 0xFF, 0x53, 0x00];
    let mut push_req = |cmd: u8, payload: &[u8]| {
        host_to_calc.extend_from_slice(&REQ_MAGIC);
        host_to_calc.push(cmd);
        host_to_calc.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        host_to_calc.extend_from_slice(payload);
    };

    // 1. PING
    push_req(CMD_PING, &[]);
    // 2. INFO
    push_req(CMD_INFO, &[]);
    // 3. READ_MEM: PVR (0xFF00_0030, u32, count=1)
    let mut p = Vec::new();
    p.extend_from_slice(&0xFF00_0030u32.to_be_bytes());
    p.extend_from_slice(&4u16.to_be_bytes());
    p.extend_from_slice(&1u16.to_be_bytes());
    push_req(CMD_READ_MEM, &p);
    // 4. WRITE_MEM + READ_MEM roundtrip to XRAM (0xE500_7000)
    let mut pw = Vec::new();
    pw.extend_from_slice(&0xE500_7000u32.to_be_bytes());
    pw.extend_from_slice(&4u16.to_be_bytes());
    pw.extend_from_slice(&1u16.to_be_bytes());
    pw.extend_from_slice(&0xDEAD_BEEFu32.to_be_bytes());
    push_req(CMD_WRITE_MEM, &pw);
    let mut pr = Vec::new();
    pr.extend_from_slice(&0xE500_7000u32.to_be_bytes());
    pr.extend_from_slice(&4u16.to_be_bytes());
    pr.extend_from_slice(&1u16.to_be_bytes());
    push_req(CMD_READ_MEM, &pr);
    // 5. EXEC: normal arithmetic snippet with CATCH_EXC
    let demo_add = build_demo_add_snippet();
    let mut pe = Vec::new();
    pe.extend_from_slice(&EXEC_FLAG_CATCH_EXC.to_be_bytes());
    pe.extend_from_slice(&8u32.to_be_bytes());
    pe.extend_from_slice(&demo_add);
    push_req(CMD_EXEC, &pe);
    // 6. EXEC: intentional illegal-opcode fault with CATCH_EXC (must recover cleanly!)
    let demo_fault = build_demo_fault_snippet();
    let mut pf = Vec::new();
    pf.extend_from_slice(&EXEC_FLAG_CATCH_EXC.to_be_bytes());
    pf.extend_from_slice(&8u32.to_be_bytes());
    pf.extend_from_slice(&demo_fault);
    push_req(CMD_EXEC, &pf);
    // 7. PING again after fault recovery to prove calculator is completely healthy!
    push_req(CMD_PING, &[]);
    // 8. QUIT
    push_req(CMD_QUIT, &[]);

    let mut rx_cursor = 0usize;
    let mut calc_to_host: Vec<u8> = Vec::new();
    let mut usb_opened = false;
    let mut usb_closed = false;

    // Intercept OS 02.09.0000 Comm_* entry points at the instruction loop:
    //   0x8004_6208 = Comm_Open
    //   0x8004_629C = Comm_Close
    //   0x8004_6462 = Comm_ReadOneByte
    //   0x8004_65BC = Comm_WaitForAndReadNBytes
    //   0x8004_6676 = Comm_WriteNBytes
    for _step in 0..8_000_000u64 {
        let pc = m.cpu.pc;
        match pc {
            0x8004_6208 => {
                assert_eq!(
                    m.cpu.r[4] & 0xF0,
                    0x20,
                    "Comm_Open must be called with USB flag 0x20"
                );
                usb_opened = true;
                m.cpu.r[0] = 0;
                m.cpu.pc = m.cpu.pr;
                continue;
            }
            0x8004_629C => {
                usb_closed = true;
                m.cpu.r[0] = 0;
                m.cpu.pc = m.cpu.pr;
                continue;
            }
            0x8004_6462 => {
                let dst = m.cpu.r[4];
                if rx_cursor < host_to_calc.len() {
                    let b = host_to_calc[rx_cursor];
                    rx_cursor += 1;
                    m.bus.write8(dst, b).expect("write rx byte");
                    m.cpu.r[0] = 0;
                } else {
                    m.cpu.r[0] = 8; // timeout
                }
                m.cpu.pc = m.cpu.pr;
                continue;
            }
            0x8004_65BC => {
                let dst = m.cpu.r[4];
                let n = (m.cpu.r[5] & 0xFFFF) as usize;
                assert!(
                    rx_cursor + n <= host_to_calc.len(),
                    "short virtual USB stream"
                );
                for i in 0..n {
                    m.bus
                        .write8(dst + i as u32, host_to_calc[rx_cursor + i])
                        .expect("write rx chunk");
                }
                rx_cursor += n;
                m.cpu.r[0] = 0;
                m.cpu.pc = m.cpu.pr;
                continue;
            }
            0x8004_6676 => {
                let src = m.cpu.r[4];
                let n = (m.cpu.r[5] & 0xFFFF) as usize;
                for i in 0..n {
                    calc_to_host.push(m.bus.read8(src + i as u32).expect("read tx chunk"));
                }
                m.cpu.r[0] = 0;
                m.cpu.pc = m.cpu.pr;
                continue;
            }
            _ => {}
        }
        m.step_instruction();
        if usb_closed && m.cpu.pc >= 0x8000_0000 && m.cpu.pc != 0x8004_629C {
            // Returned cleanly to OS!
            break;
        }
    }

    assert!(usb_opened, "RPC.g1a did not call Comm_Open(0x20)");
    assert!(usb_closed, "RPC.g1a did not call Comm_Close on QUIT");

    // Parse and verify all 8 responses!
    let mut off = 0usize;
    let mut next_resp = || -> RpcResponse {
        assert!(
            off + 16 <= calc_to_host.len(),
            "truncated response at {off}"
        );
        assert_eq!(&calc_to_host[off..off + 4], &RESP_MAGIC);
        let status = calc_to_host[off + 4];
        let cmd = calc_to_host[off + 5];
        let ret_val = u32::from_be_bytes([
            calc_to_host[off + 8],
            calc_to_host[off + 9],
            calc_to_host[off + 10],
            calc_to_host[off + 11],
        ]);
        let len = u32::from_be_bytes([
            calc_to_host[off + 12],
            calc_to_host[off + 13],
            calc_to_host[off + 14],
            calc_to_host[off + 15],
        ]) as usize;
        let payload = calc_to_host[off + 16..off + 16 + len].to_vec();
        off += 16 + len;
        RpcResponse {
            status,
            cmd,
            ret_val,
            payload,
        }
    };

    let r1 = next_resp();
    assert_eq!(
        (r1.status, r1.cmd, r1.ret_val),
        (STATUS_OK, CMD_PING, u32::from_be_bytes(*b"PONG"))
    );
    let r2 = next_resp();
    assert_eq!(
        (r2.status, r2.cmd, r2.payload.len()),
        (STATUS_OK, CMD_INFO, 24)
    );
    let code_buf = u32::from_be_bytes([r2.payload[4], r2.payload[5], r2.payload[6], r2.payload[7]]);
    let r3 = next_resp();
    assert_eq!((r3.status, r3.cmd), (STATUS_OK, CMD_READ_MEM));
    assert_eq!(
        u32::from_be_bytes(r3.payload.as_slice().try_into().unwrap()),
        0x1030_0B00
    );
    let r4 = next_resp();
    assert_eq!((r4.status, r4.cmd), (STATUS_OK, CMD_WRITE_MEM));
    let r5 = next_resp();
    assert_eq!(
        u32::from_be_bytes(r5.payload.as_slice().try_into().unwrap()),
        0xDEAD_BEEF
    );
    let r6 = next_resp();
    assert_eq!(
        (r6.status, r6.cmd, r6.ret_val),
        (STATUS_OK, CMD_EXEC, 0xCAFE_BABE)
    );
    assert_eq!(
        u32::from_be_bytes(r6.payload[0..4].try_into().unwrap()),
        0x1234_5678
    );
    assert_eq!(
        u32::from_be_bytes(r6.payload[4..8].try_into().unwrap()),
        0x0000_1008
    );
    let r7 = next_resp();
    assert_eq!(
        (r7.status, r7.cmd, r7.ret_val),
        (STATUS_EXEC_EXCEPTION, CMD_EXEC, 0x180)
    );
    let fault_spc = u32::from_be_bytes(r7.payload[8..12].try_into().unwrap());
    assert_eq!(fault_spc, code_buf + 8);
    let r8 = next_resp();
    assert_eq!(
        (r8.status, r8.cmd, r8.ret_val),
        (STATUS_OK, CMD_PING, u32::from_be_bytes(*b"PONG"))
    );
    let r9 = next_resp();
    assert_eq!((r9.status, r9.cmd), (STATUS_OK, CMD_QUIT));
    assert_eq!(off, calc_to_host.len());

    println!(
        "EMU-TEST PASSED! All 9 RPC roundtrips verified (code_buf=0x{code_buf:08X}, caught EXPEVT=0x180 @ SPC=0x{fault_spc:08X}, recovered & exited cleanly)."
    );
}
