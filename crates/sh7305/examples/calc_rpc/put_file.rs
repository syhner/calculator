//! Safe `Bfile_*`-backed file transfer over live `RPC.g1a` USB RPC (and real-ROM emulator dry-run).
//!
//! Uses only Casio OS's native `Bfile_*` filesystem syscalls (`0x042C..0x0439`), never raw NOR
//! flash registers. Verifies free space before writing and computes a full read-back CRC32
//! directly from `fls0` after closing the file.

use std::fs;
use std::io::{self, Write};

use sh7305::Machine;

use crate::asm::Asm;
use crate::protocol::*;
use crate::rpc_g1a::build_rpc_g1a;
use crate::usb_client::{RpcResponse, UsbRpcClient};

/// Untouched upper RAM region on Casio OS 02.09.0201 (verified on physical SH7305).
const STAGE_BASE: u32 = 0x8804_0000;
const PATH_ADDR: u32 = STAGE_BASE; // 64 bytes: UTF-16BE "\\fls0\\NAME"
const DEV_ADDR: u32 = STAGE_BASE + 0x40; // 32 bytes: UTF-16BE "\\fls0"
const SIZE_ADDR: u32 = STAGE_BASE + 0x60; // 4 bytes:  BE u32 file size / out int
const CHUNK_ADDR: u32 = STAGE_BASE + 0x100; // 12 KiB chunk buffer
const CHUNK_SIZE: usize = 12_288; // fits cleanly inside MAX_PAYLOAD (14,000)

const SYS_BFILE_OPEN: u32 = 0x042C;
const SYS_BFILE_CLOSE: u32 = 0x042D;
const SYS_BFILE_GET_MEDIA_FREE: u32 = 0x042E;
const SYS_BFILE_GET_FILE_SIZE: u32 = 0x042F;
const SYS_BFILE_READ: u32 = 0x0432;
const SYS_BFILE_CREATE: u32 = 0x0434;
const SYS_BFILE_WRITE: u32 = 0x0435;
const SYS_BFILE_DELETE: u32 = 0x0439;

const CREATEMODE_FILE: u32 = 1;
const OPENMODE_READ: u32 = 0;
const OPENMODE_WRITE: u32 = 2;

pub(crate) trait RpcTransport {
    fn ping(&mut self) -> Result<u32, String>;
    fn write_mem(&mut self, addr: u32, width: u16, data: &[u8]) -> Result<(), String>;
    fn exec(&mut self, flags: u32, out_len: u32, code: &[u8]) -> Result<RpcResponse, String>;
}

impl RpcTransport for UsbRpcClient {
    fn ping(&mut self) -> Result<u32, String> {
        UsbRpcClient::ping(self)
    }

    fn write_mem(&mut self, addr: u32, width: u16, data: &[u8]) -> Result<(), String> {
        UsbRpcClient::write_mem(self, addr, width, data)
    }

    fn exec(&mut self, flags: u32, out_len: u32, code: &[u8]) -> Result<RpcResponse, String> {
        UsbRpcClient::exec(self, flags, out_len, code)
    }
}

fn encode_utf16be_padded4(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity((s.len() + 1) * 2 + 4);
    for u in s.encode_utf16() {
        out.extend_from_slice(&u.to_be_bytes());
    }
    out.extend_from_slice(&0u16.to_be_bytes());
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
    out
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

/// Builds a tiny SH-4A snippet calling Casio OS syscall `sys_no(r4, r5, r6, r7)`.
/// Returns syscall's `r0` as `ret_val`, and optionally copies `*out_ptr` into `out_buf[0]`.
fn build_syscall_snippet(sys_no: u32, args: [u32; 4], read_u32_to_out0: Option<u32>) -> Vec<u8> {
    let mut a = Asm::new();
    a.sts_l_pr_push(15);
    a.mov_l_push(8, 15);
    a.mov_reg(4, 8); // r8 = RPC out_buf
    a.mov_l_lit(4, args[0]);
    a.mov_l_lit(5, args[1]);
    a.mov_l_lit(6, args[2]);
    a.mov_l_lit(7, args[3]);
    a.mov_l_lit(0, sys_no);
    a.mov_l_lit(2, 0x8001_0070);
    a.jsr(2);
    a.nop();
    if let Some(ptr) = read_u32_to_out0 {
        a.mov_l_lit(1, ptr);
        a.mov_l_load(1, 2);
        a.mov_l_store_disp(2, 8, 0);
    }
    a.mov_l_load_postinc(15, 8);
    a.lds_l_pr_pop(15);
    a.rts();
    a.nop();
    a.finish(0)
}

/// Builds a self-contained SH-4A snippet that opens `PATH_ADDR` read-only, gets its size,
/// streams the entire file in 8 KiB chunks through `Bfile_ReadFile_OS`, computes IEEE CRC-32,
/// closes the file, writes `[file_size, crc32, bytes_read]` to `out_buf[0..3]`, and returns `0` on success.
fn build_verify_crc_snippet() -> Vec<u8> {
    const READ_CHUNK: u32 = 8192;
    let mut a = Asm::new();
    a.sts_l_pr_push(15);
    for r in 8..=14 {
        a.mov_l_push(r, 15);
    }
    a.mov_reg(4, 8); // r8 = out_buf

    // Open read-only: Bfile_OpenFile_OS(PATH_ADDR, 0)
    a.mov_l_lit(4, PATH_ADDR);
    a.mov_imm(5, OPENMODE_READ as i8);
    a.mov_l_lit(0, SYS_BFILE_OPEN);
    a.mov_l_lit(2, 0x8001_0070);
    a.jsr(2);
    a.nop();
    a.mov_reg(0, 9); // r9 = handle
    a.cmp_pz(9);
    a.bf_far("crc_done");

    // GetFileSize(handle)
    a.mov_reg(9, 4);
    a.mov_l_lit(0, SYS_BFILE_GET_FILE_SIZE);
    a.mov_l_lit(2, 0x8001_0070);
    a.jsr(2);
    a.nop();
    a.mov_reg(0, 10); // r10 = total_size
    a.mov_l_store_disp(10, 8, 0);

    a.mov_imm(11, 0); // r11 = offset
    a.mov_l_lit(12, 0xFFFF_FFFF); // r12 = crc
    a.mov_l_lit(13, 0xEDB8_8320); // r13 = CRC-32 poly
    a.flush_lits();

    a.label("read_loop");
    a.cmp_hs(10, 11); // T=1 if offset >= total_size
    a.bt("read_done");

    // r6 = min(READ_CHUNK, total_size - offset)
    a.mov_reg(10, 6);
    a.sub_reg(11, 6);
    a.mov_l_lit(1, READ_CHUNK);
    a.cmp_hi(1, 6); // T=1 if rem > READ_CHUNK
    a.bf("chunk_ok");
    a.mov_reg(1, 6);
    a.label("chunk_ok");

    // Bfile_ReadFile_OS(handle, CHUNK_ADDR, len, offset)
    a.mov_reg(9, 4);
    a.mov_l_lit(5, CHUNK_ADDR);
    a.mov_reg(11, 7);
    a.mov_l_lit(0, SYS_BFILE_READ);
    a.mov_l_lit(2, 0x8001_0070);
    a.jsr(2);
    a.nop();
    a.mov_reg(0, 14); // r14 = bytes_read
    a.cmp_pz(14);
    a.bf("read_done");
    a.tst_reg(14, 14);
    a.bt("read_done");

    // Update CRC32 over CHUNK_ADDR[0..r14]
    a.mov_l_lit(1, CHUNK_ADDR);
    a.mov_reg(14, 2); // byte counter
    a.label("byte_loop");
    a.mov_b_load_postinc(1, 0);
    a.extu_b(0, 0);
    a.xor_reg(0, 12);
    a.mov_imm(3, 8);
    a.label("bit_loop");
    a.shlr(12); // T = old bit 0
    a.bf("no_xor");
    a.xor_reg(13, 12);
    a.label("no_xor");
    a.dt(3);
    a.bf("bit_loop");
    a.dt(2);
    a.bf("byte_loop");

    a.add_reg(14, 11); // offset += bytes_read
    a.bra("read_loop");
    a.nop();
    a.flush_lits();

    a.label("read_done");
    // Finalize CRC32 (~crc)
    a.not_reg(12, 12);
    a.mov_l_store_disp(12, 8, 1);
    a.mov_l_store_disp(11, 8, 2);

    // Bfile_CloseFile_OS(handle)
    a.mov_reg(9, 4);
    a.mov_l_lit(0, SYS_BFILE_CLOSE);
    a.mov_l_lit(2, 0x8001_0070);
    a.jsr(2);
    a.nop();
    a.mov_imm(0, 0);

    a.label("crc_done");
    for r in (8..=14).rev() {
        a.mov_l_load_postinc(15, r);
    }
    a.lds_l_pr_pop(15);
    a.rts();
    a.nop();
    a.finish(0)
}

fn rpc_syscall(
    rpc: &mut dyn RpcTransport,
    label: &str,
    sys_no: u32,
    args: [u32; 4],
    read_out0: Option<u32>,
) -> Result<(i32, u32), String> {
    let code = build_syscall_snippet(sys_no, args, read_out0);
    let out_len = if read_out0.is_some() { 4 } else { 0 };
    let r = rpc.exec(0, out_len, &code)?;
    if r.status != STATUS_OK {
        return Err(format!("{label}: RPC exec failed with status={}", r.status));
    }
    let out0 = if r.payload.len() >= 4 {
        u32::from_be_bytes([r.payload[0], r.payload[1], r.payload[2], r.payload[3]])
    } else {
        0
    };
    Ok((r.ret_val as i32, out0))
}

fn validate_remote_name(remote_name: &str) -> Result<String, String> {
    let upper = remote_name.trim().to_ascii_uppercase();
    let (stem, ext) = match upper.split_once('.') {
        Some((s, e)) => (s, Some(e)),
        None => (upper.as_str(), None),
    };
    if stem.is_empty()
        || stem.len() > 8
        || !stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(format!("Invalid 8.3 filename stem: '{remote_name}'"));
    }
    if let Some(e) = ext
        && (e.is_empty() || e.len() > 3 || !e.bytes().all(|b| b.is_ascii_alphanumeric()))
    {
        return Err(format!("Invalid 8.3 filename extension: '{remote_name}'"));
    }
    Ok(upper)
}

pub(crate) fn transfer_file(
    rpc: &mut dyn RpcTransport,
    data: &[u8],
    remote_name: &str,
) -> Result<(), String> {
    let name = validate_remote_name(remote_name)?;
    let full_path = format!("\\\\fls0\\{name}");
    let dev_path = "\\\\fls0";
    let expected_crc = crc32_ieee(data);

    let pong = rpc.ping()?;
    println!(
        "Connected to @RPC (0x{pong:08X}). Target: {full_path} ({} bytes / {:.1} KiB, CRC32=0x{expected_crc:08X})",
        data.len(),
        data.len() as f64 / 1024.0
    );

    // Stage UTF-16BE paths + file size into untouched upper RAM
    rpc.write_mem(PATH_ADDR, 4, &encode_utf16be_padded4(&full_path))?;
    rpc.write_mem(DEV_ADDR, 4, &encode_utf16be_padded4(dev_path))?;
    rpc.write_mem(SIZE_ADDR, 4, &(data.len() as u32).to_be_bytes())?;

    // Check free space before modifying anything (Bfile_GetMediaFree_OS writes a 64-bit BE int:
    // high 32 bits at SIZE_ADDR, low 32 bits at SIZE_ADDR + 4)
    let (rc_free, free_before) = rpc_syscall(
        rpc,
        "Bfile_GetMediaFree_OS",
        SYS_BFILE_GET_MEDIA_FREE,
        [DEV_ADDR, SIZE_ADDR, 0, 0],
        Some(SIZE_ADDR + 4),
    )?;
    println!(
        "Storage free before delete: {free_before} bytes ({:.1} KiB) [rc={rc_free}]",
        free_before as f64 / 1024.0
    );

    // Delete any existing copy of the same file first (ignore not-found error)
    let (rc_del, _) = rpc_syscall(
        rpc,
        "Bfile_DeleteEntry",
        SYS_BFILE_DELETE,
        [PATH_ADDR, 0, 0, 0],
        None,
    )?;
    if rc_del >= 0 {
        println!("Removed existing {full_path} (rc={rc_del})");
    }

    // Re-check free space (64-bit BE: low 32 bits at SIZE_ADDR + 4)
    let (rc_free2, free_now) = rpc_syscall(
        rpc,
        "Bfile_GetMediaFree_OS",
        SYS_BFILE_GET_MEDIA_FREE,
        [DEV_ADDR, SIZE_ADDR, 0, 0],
        Some(SIZE_ADDR + 4),
    )?;
    if rc_free2 < 0 {
        return Err(format!("Bfile_GetMediaFree_OS failed: rc={rc_free2}"));
    }
    if (free_now as usize) < data.len() {
        return Err(format!(
            "Not enough free space in fls0: need {} bytes ({:.1} KiB), have {} bytes ({:.1} KiB)",
            data.len(),
            data.len() as f64 / 1024.0,
            free_now,
            free_now as f64 / 1024.0
        ));
    }

    // Restore desired file size at SIZE_ADDR and create entry
    rpc.write_mem(SIZE_ADDR, 4, &(data.len() as u32).to_be_bytes())?;
    let (rc_create, _) = rpc_syscall(
        rpc,
        "Bfile_CreateEntry_OS",
        SYS_BFILE_CREATE,
        [PATH_ADDR, CREATEMODE_FILE, SIZE_ADDR, 0],
        None,
    )?;
    if rc_create < 0 {
        return Err(format!("Bfile_CreateEntry_OS failed: rc={rc_create}"));
    }

    // Open for writing
    let (handle, _) = rpc_syscall(
        rpc,
        "Bfile_OpenFile_OS",
        SYS_BFILE_OPEN,
        [PATH_ADDR, OPENMODE_WRITE, 0, 0],
        None,
    )?;
    if handle < 0 {
        return Err(format!("Bfile_OpenFile_OS(WRITE) failed: rc={handle}"));
    }
    println!(
        "Created & opened {full_path} (handle=0x{:08X})",
        handle as u32
    );

    // Stream chunks to upper RAM + Bfile_WriteFile_OS
    let mut written = 0usize;
    let total = data.len();
    let mut padded = Vec::with_capacity(CHUNK_SIZE + 4);
    for chunk in data.chunks(CHUNK_SIZE) {
        padded.clear();
        padded.extend_from_slice(chunk);
        while !padded.len().is_multiple_of(4) {
            padded.push(0);
        }
        rpc.write_mem(CHUNK_ADDR, 4, &padded)?;
        let (rc_w, _) = rpc_syscall(
            rpc,
            "Bfile_WriteFile_OS",
            SYS_BFILE_WRITE,
            [handle as u32, CHUNK_ADDR, chunk.len() as u32, 0],
            None,
        )?;
        if rc_w < 0 {
            let _ = rpc_syscall(
                rpc,
                "Bfile_CloseFile_OS",
                SYS_BFILE_CLOSE,
                [handle as u32, 0, 0, 0],
                None,
            );
            return Err(format!(
                "Bfile_WriteFile_OS failed at offset {written}: rc={rc_w}"
            ));
        }
        written += chunk.len();
        print!(
            "\rWriting {name}: {:>6.1} / {:.1} KiB ({:3}%)",
            written as f64 / 1024.0,
            total as f64 / 1024.0,
            written * 100 / total.max(1)
        );
        let _ = io::stdout().flush();
    }
    println!();

    // Close written file
    let (rc_close, _) = rpc_syscall(
        rpc,
        "Bfile_CloseFile_OS",
        SYS_BFILE_CLOSE,
        [handle as u32, 0, 0, 0],
        None,
    )?;
    if rc_close < 0 {
        return Err(format!("Bfile_CloseFile_OS failed: rc={rc_close}"));
    }

    // Read back entire file on-calculator and verify size + IEEE CRC-32
    let verify_code = build_verify_crc_snippet();
    let r = rpc.exec(0, 12, &verify_code)?;
    if r.status != STATUS_OK || r.ret_val != 0 || r.payload.len() < 12 {
        return Err(format!(
            "Read-back CRC verification failed: status={} ret=0x{:08X}",
            r.status, r.ret_val
        ));
    }
    let calc_size = u32::from_be_bytes(r.payload[0..4].try_into().unwrap()) as usize;
    let calc_crc = u32::from_be_bytes(r.payload[4..8].try_into().unwrap());
    let calc_read = u32::from_be_bytes(r.payload[8..12].try_into().unwrap()) as usize;
    if calc_size != data.len() || calc_read != data.len() || calc_crc != expected_crc {
        return Err(format!(
            "Verification mismatch! size={calc_size} (exp {}), read={calc_read}, crc=0x{calc_crc:08X} (exp 0x{expected_crc:08X})",
            data.len()
        ));
    }
    println!(
        "VERIFIED OK: {full_path} ({calc_size} bytes, CRC32=0x{calc_crc:08X} bit-exact match!)"
    );
    Ok(())
}

/// Interactive virtual-USB RPC transport inside the real-ROM emulator so we can test
/// `put-file` end-to-end against `fx-9860gii-02.09.0201.rom` (including rebooting and
/// launching the written `.g1a` from Casio OS Main Menu!).
struct EmuRpcTransport {
    m: Machine,
}

impl EmuRpcTransport {
    fn boot(rom_path: &str) -> Self {
        let mut rom = fs::read(rom_path).unwrap_or_else(|e| panic!("read {rom_path}: {e}"));
        let rpc_g1a = build_rpc_g1a();

        // Replace @PHYSIUM in-memory with RPC.g1a (keeps all other apps & free space realistic)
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
        let mut padded = rpc_g1a;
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
        assert!(m.boot_to_idle(240), "ROM did not reach Main Menu");

        // Launch @PHYSIUM -> RPC.g1a (KEY_I = (5, 4))
        m.set_key(5, 4, true);
        for _ in 0..3 {
            let cyc = m.cpu_hz() / 60;
            m.step_cycles(cyc);
        }
        m.set_key(5, 4, false);

        // Run until Comm_Open (0x8004_6208)
        let mut opened = false;
        for _ in 0..10_000_000u64 {
            if m.cpu.pc == 0x8004_6208 {
                m.cpu.r[0] = 0;
                m.cpu.pc = m.cpu.pr;
                opened = true;
                break;
            }
            m.step_instruction();
        }
        assert!(opened, "RPC.g1a did not reach Comm_Open");
        Self { m }
    }

    fn call(&mut self, cmd: u8, payload: &[u8]) -> Result<RpcResponse, String> {
        let mut req = Vec::with_capacity(9 + payload.len());
        req.extend_from_slice(&REQ_MAGIC);
        req.push(cmd);
        req.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        req.extend_from_slice(payload);

        let mut rx_cursor = 0usize;
        let mut tx_buf: Vec<u8> = Vec::new();

        for _ in 0..60_000_000u64 {
            match self.m.cpu.pc {
                0x8004_6462 => {
                    // Comm_ReadOneByte
                    let dst = self.m.cpu.r[4];
                    if rx_cursor < req.len() {
                        self.m
                            .bus
                            .write8(dst, req[rx_cursor])
                            .map_err(|e| format!("{e:?}"))?;
                        rx_cursor += 1;
                        self.m.cpu.r[0] = 0;
                    } else {
                        self.m.cpu.r[0] = 8;
                    }
                    self.m.cpu.pc = self.m.cpu.pr;
                    continue;
                }
                0x8004_65BC => {
                    // Comm_WaitForAndReadNBytes
                    let dst = self.m.cpu.r[4];
                    let n = (self.m.cpu.r[5] & 0xFFFF) as usize;
                    if rx_cursor + n > req.len() {
                        return Err(format!("Short emu USB stream: need {n}"));
                    }
                    for i in 0..n {
                        self.m
                            .bus
                            .write8(dst + i as u32, req[rx_cursor + i])
                            .map_err(|e| format!("{e:?}"))?;
                    }
                    rx_cursor += n;
                    self.m.cpu.r[0] = 0;
                    self.m.cpu.pc = self.m.cpu.pr;
                    continue;
                }
                0x8004_6676 => {
                    // Comm_WriteNBytes
                    let src = self.m.cpu.r[4];
                    let n = (self.m.cpu.r[5] & 0xFFFF) as usize;
                    for i in 0..n {
                        tx_buf.push(
                            self.m
                                .bus
                                .read8(src + i as u32)
                                .map_err(|e| format!("{e:?}"))?,
                        );
                    }
                    self.m.cpu.r[0] = 0;
                    self.m.cpu.pc = self.m.cpu.pr;
                    if tx_buf.len() >= 16 {
                        let plen =
                            u32::from_be_bytes([tx_buf[12], tx_buf[13], tx_buf[14], tx_buf[15]])
                                as usize;
                        if tx_buf.len() >= 16 + plen {
                            if tx_buf[0..4] != RESP_MAGIC {
                                return Err(format!("Bad emu magic: {:02X?}", &tx_buf[0..4]));
                            }
                            return Ok(RpcResponse {
                                status: tx_buf[4],
                                cmd: tx_buf[5],
                                ret_val: u32::from_be_bytes([
                                    tx_buf[8], tx_buf[9], tx_buf[10], tx_buf[11],
                                ]),
                                payload: tx_buf[16..16 + plen].to_vec(),
                            });
                        }
                    }
                    continue;
                }
                _ => {}
            }
            self.m.step_instruction();
        }
        Err(format!(
            "Emu RPC timed out (cmd=0x{cmd:02X}, PC=0x{:08X}, tx_len={})",
            self.m.cpu.pc,
            tx_buf.len()
        ))
    }
}

impl RpcTransport for EmuRpcTransport {
    fn ping(&mut self) -> Result<u32, String> {
        let r = self.call(CMD_PING, &[])?;
        if r.status != STATUS_OK {
            return Err(format!("PING failed: status={}", r.status));
        }
        Ok(r.ret_val)
    }

    fn write_mem(&mut self, addr: u32, width: u16, data: &[u8]) -> Result<(), String> {
        let count = (data.len() / width as usize) as u16;
        let mut p = Vec::with_capacity(8 + data.len());
        p.extend_from_slice(&addr.to_be_bytes());
        p.extend_from_slice(&width.to_be_bytes());
        p.extend_from_slice(&count.to_be_bytes());
        p.extend_from_slice(data);
        let r = self.call(CMD_WRITE_MEM, &p)?;
        if r.status != STATUS_OK {
            return Err(format!("WRITE_MEM failed: status={}", r.status));
        }
        Ok(())
    }

    fn exec(&mut self, flags: u32, out_len: u32, code: &[u8]) -> Result<RpcResponse, String> {
        let mut p = Vec::with_capacity(8 + code.len());
        p.extend_from_slice(&flags.to_be_bytes());
        p.extend_from_slice(&out_len.to_be_bytes());
        p.extend_from_slice(code);
        self.call(CMD_EXEC, &p)
    }
}

pub(crate) fn run_put_file_emu(local_path: &str, remote_name: &str, rom_path: &str) {
    let data = fs::read(local_path).unwrap_or_else(|e| panic!("read {local_path}: {e}"));
    let mut emu = EmuRpcTransport::boot(rom_path);
    transfer_file(&mut emu, &data, remote_name).unwrap_or_else(|e| {
        eprintln!("EMU put-file failed: {e}");
        std::process::exit(1);
    });

    // Verify fls0 listing after Casio OS Bfile_* wrote the file
    let listing = emu.m.fls0_list();
    println!(
        "Post-write fls0: free={} KiB, files={:?}",
        listing.free_bytes / 1024,
        listing
            .files
            .iter()
            .map(|f| (&f.name, f.size, f.addin.as_ref().map(|a| &a.internal_name)))
            .collect::<Vec<_>>()
    );
    let norm = validate_remote_name(remote_name).unwrap();
    let stored = emu
        .m
        .fls0_read_file(&norm)
        .unwrap_or_else(|e| panic!("fls0_read_file({norm}) failed: {e}"));
    assert_eq!(
        stored, data,
        "Stored bytes in fls0 differ from source file!"
    );

    // If it's a .G1A, cold-reboot emulated Casio OS, navigate to the add-in icon, launch it,
    // and verify it renders non-blank pixels without crashing!
    if norm.ends_with(".G1A") {
        let addin_idx = listing
            .files
            .iter()
            .filter(|f| f.addin.is_some())
            .position(|f| f.name.eq_ignore_ascii_case(&norm))
            .expect("Written .G1A not recognized as an Add-in by fls0!");
        println!("Rebooting emulated Casio OS to launch {norm} at add-in slot #{addin_idx}...");

        emu.m.reset();
        assert!(
            emu.m.boot_to_idle(240),
            "ROM did not reach Main Menu after reboot"
        );
        let step_frames = |m: &mut Machine, frames: usize| {
            for _ in 0..frames {
                let cyc = m.cpu_hz() / 60;
                m.step_cycles(cyc);
            }
        };
        let tap = |m: &mut Machine, row: u8, col: u8| {
            m.set_key(row, col, true);
            step_frames(m, 3);
            m.set_key(row, col, false);
            step_frames(m, 12);
        };
        step_frames(&mut emu.m, 10);
        let slot = 16 + addin_idx;
        for _ in 0..(slot / 4) {
            tap(&mut emu.m, 7, 2); // DOWN
        }
        for _ in 0..(slot % 4) {
            tap(&mut emu.m, 7, 1); // RIGHT
        }
        tap(&mut emu.m, 1, 2); // EXE
        step_frames(&mut emu.m, 120);

        let mut fb = [0u8; 1024];
        emu.m.copy_framebuffer(&mut fb);
        let lit: u32 = fb.iter().map(|b| b.count_ones()).sum();
        println!(
            "Post-reboot launch of {norm}: PC=0x{:08X} lit={lit}",
            emu.m.cpu.pc
        );
        assert!(
            emu.m.cpu.pc >= 0x0030_0000 && emu.m.cpu.pc < 0x0040_0000 && lit > 1000,
            "Written {norm} failed to boot cleanly after Casio OS reboot (PC=0x{:08X}, lit={lit})!",
            emu.m.cpu.pc
        );
        println!("EMU POST-REBOOT LAUNCH PASSED!");
    }
}

pub(crate) fn run_put_file_usb(local_path: &str, remote_name: &str) {
    let data = fs::read(local_path).unwrap_or_else(|e| {
        eprintln!("Failed to read {local_path}: {e}");
        std::process::exit(1);
    });
    let mut client = UsbRpcClient::open().unwrap_or_else(|e| {
        eprintln!("Error: {e}");
        std::process::exit(1);
    });
    if let Err(e) = transfer_file(&mut client, &data, remote_name) {
        eprintln!("Error: {e}");
        std::process::exit(1);
    }
}
