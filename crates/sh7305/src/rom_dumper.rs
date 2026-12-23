//! Clean-room SH-4A read-only RAM ROM dumper stub for Casio Protocol 7.00 `0x56` ("Upload and run").
//!
//! Uploaded into uncached P2 RAM (`0xA803_0000`) and executed directly without writing to NOR
//! flash or storage memory (`fls0`). Uses standard Casio OS communication syscalls at
//! `0x8001_0070` (`Comm_Open(0x0020)` / `Comm_Read1` / `Comm_WriteN` / `Comm_Close`) to stream
//! the entire 4 MiB NOR flash (`0xA000_0000..0xA040_0000`) with a verified IEEE 802.3 CRC32
//! footer, then triggers a clean hardware reset via SH7305 RWDT.

use crate::asm::Asm;

/// Uncached P2 RAM load and execution address (alias of standard `0x8803_0000` OS-update RAM).
pub const DUMPER_LOAD_ADDR: u32 = 0xA803_0000;
/// Execution entry point (identical to load address).
pub const DUMPER_START_ADDR: u32 = DUMPER_LOAD_ADDR;

/// Uncached P2 base address of the fx-9860GII SH7305 4 MiB NOR flash.
pub const DUMPER_FLASH_BASE: u32 = 0xA000_0000;
/// Total NOR flash size on SH7305 fx-9860GII (4 MiB).
pub const DUMPER_FLASH_SIZE: u32 = 0x0040_0000;
/// Transfer chunk size per `Comm_WriteN` call (4 KiB, proven on silicon).
pub const DUMPER_CHUNK_SIZE: u32 = 4096;

/// 4-byte host trigger sent after USB reconnect to start streaming.
pub const DUMPER_HANDSHAKE_REQ: [u8; 4] = *b"DMP?";
/// 4-byte stream header magic (`"SHRM"`, version=1, base, size).
pub const DUMPER_HEADER_MAGIC: [u8; 4] = *b"SHRM";
/// 4-byte stream footer magic (`"DONE"`, crc32, size, 0).
pub const DUMPER_FOOTER_MAGIC: [u8; 4] = *b"DONE";
/// Single-byte host confirmation sent after reading the footer so USB detaches cleanly.
pub const DUMPER_ACK_BYTE: u8 = b'K';

// P1 cached RAM workspace buffers inside the dedicated 0x8803_0000 upload region.
const BUF_CHUNK: u32 = 0x8803_2000; // 4096 bytes
const BUF_HDR: u32 = 0x8803_3000; // 16 bytes
const BUF_RX_BYTE: u32 = 0x8803_3010; // 4 bytes
const BUF_CRC_TAB: u32 = 0x8803_3400; // 1024 bytes (256 x u32)

// SH7305 KEYSC KIUDATA0 register (bit 0 = AC/ON key).
const KIUDATA0_ADDR: u32 = 0xA44B_0000;
// SH7305 RWDT registers for clean hardware power-on reset.
const RWTCNT_ADDR: u32 = 0xA452_0000;
const RWTCSR_ADDR: u32 = 0xA452_0004;

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0E],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        '=' => [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        _ => [0; 7],
    }
}

/// Renders centered text into an 8-row × 128-px monochrome strip (128 bytes).
fn render_strip(text: &str, invert: bool) -> [u8; 128] {
    let mut buf = [if invert { 0xFF } else { 0x00 }; 128];
    let width = text.len() * 6;
    let x0 = (128usize.saturating_sub(width)) / 2;
    for (ci, ch) in text.chars().enumerate() {
        let g = glyph_5x7(ch);
        for (ry, &bits) in g.iter().enumerate() {
            let y = ry + 1;
            if y >= 8 {
                continue;
            }
            for rx in 0..5 {
                if (bits & (0x10 >> rx)) != 0 {
                    let x = x0 + ci * 6 + rx;
                    if x < 128 {
                        let mask = 0x80 >> (x & 7);
                        if invert {
                            buf[y * 16 + (x >> 3)] &= !mask;
                        } else {
                            buf[y * 16 + (x >> 3)] |= mask;
                        }
                    }
                }
            }
        }
    }
    buf
}

/// Builds the standalone SH-4A read-only ROM dumper stub for full 4 MiB SH7305 NOR flash.
pub fn build_rom_dumper_stub() -> Vec<u8> {
    build_rom_dumper_stub_for(DUMPER_FLASH_BASE, DUMPER_FLASH_SIZE)
}

/// Parameterized builder (also used by unit tests to execute the exact stub on smaller flash sizes).
pub(crate) fn build_rom_dumper_stub_for(flash_base: u32, flash_size: u32) -> Vec<u8> {
    assert!(
        flash_size > 0 && flash_size.is_multiple_of(DUMPER_CHUNK_SIZE),
        "flash_size must be a positive multiple of {DUMPER_CHUNK_SIZE}"
    );
    let total_chunks = flash_size / DUMPER_CHUNK_SIZE;
    let chunks_per_pixel = (total_chunks / 128).max(1);

    let mut a = Asm::new_auto_flush();

    // ---- Entry at DUMPER_START_ADDR (0xA803_0000) ----
    // 1. Build 256-entry IEEE 802.3 CRC32 lookup table at BUF_CRC_TAB (0x8803_3400).
    a.mov_l_lit(1, BUF_CRC_TAB);
    a.mov_imm(2, 0);
    a.mov_l_lit(3, 0xEDB8_8320);
    a.mov_l_lit(5, 256);
    a.label("crc_tab_outer");
    a.mov_reg(2, 0);
    a.mov_imm(4, 8);
    a.label("crc_tab_inner");
    a.shlr(0);
    a.bf("crc_tab_no_xor");
    a.xor_reg(3, 0);
    a.label("crc_tab_no_xor");
    a.dt(4);
    a.bf("crc_tab_inner");
    a.mov_l_store(0, 1);
    a.add_imm(1, 4);
    a.add_imm(2, 1);
    a.dt(5);
    a.bf("crc_tab_outer");

    // 2. Initial LCD chrome (title + AC/ON reboot hint).
    a.bsr("sys_all_clr_vram");
    a.nop();
    a.mov_l_label(4, "banner_title");
    a.mov_imm(5, 0);
    a.bsr("draw_banner");
    a.nop();
    a.mov_l_label(4, "banner_hint");
    a.mov_imm(5, 56);
    a.bsr("draw_banner");
    a.nop();

    // ---- USB Connect Loop ----
    a.label("usb_connect");
    a.mov_l_label(4, "banner_wait");
    a.mov_imm(5, 24);
    a.bsr("draw_banner");
    a.nop();
    a.bsr("sys_put_disp_dd");
    a.nop();

    a.mov_imm(4, 0x20); // Comm_Open(0x0020) -> USB CESG502
    a.bsr("sys_comm_open");
    a.nop();
    a.extu_w(0, 0);
    a.cmp_eq_imm(0);
    a.bt("usb_ready");
    a.cmp_eq_imm(10); // AC/ON -> clean reboot
    a.bt_far("clean_reboot");
    a.cmp_eq_imm(4); // already open -> close and retry
    a.bf("usb_connect");
    a.mov_imm(4, 1);
    a.bsr("sys_comm_close");
    a.nop();
    a.bra("usb_connect");
    a.nop();

    // ---- Connected: Wait for 4-byte host trigger "DMP?" ----
    a.label("usb_ready");
    a.mov_l_label(4, "banner_ready");
    a.mov_imm(5, 24);
    a.bsr("draw_banner");
    a.nop();
    a.bsr("sys_put_disp_dd");
    a.nop();

    a.mov_imm(8, 0); // r8 = rolling 4-byte shift register
    a.label("wait_magic_lp");
    a.mov_l_lit(4, BUF_RX_BYTE);
    a.bsr("sys_comm_read1");
    a.nop();
    a.extu_w(0, 0);
    a.cmp_eq_imm(0);
    a.bt("got_magic_byte");
    a.cmp_eq_imm(10); // AC/ON -> reboot
    a.bt_far("clean_reboot");
    // Before the host opens USB and sends CESG502 0x41/0x01, Comm_Read1 returns 5 immediately
    // (and 8 on 1s timeout once claimed). Keep USB steadily open instead of detaching/re-opening,
    // while polling AC/ON (KIUDATA0 bit 0) so the user can always exit cleanly.
    a.mov_l_lit(1, KIUDATA0_ADDR);
    a.mov_w_load(1, 0);
    a.and_imm_r0(1);
    a.tst_reg(0, 0);
    a.bf_far("clean_reboot");
    a.bra("wait_magic_lp");
    a.nop();

    a.label("got_magic_byte");
    a.mov_l_lit(1, BUF_RX_BYTE);
    a.mov_b_load(1, 0);
    a.extu_b(0, 0);
    a.shll8(8);
    a.or_reg(0, 8);
    a.mov_l_lit(1, u32::from_be_bytes(DUMPER_HANDSHAKE_REQ));
    a.cmp_eq(1, 8);
    a.bf("wait_magic_lp");

    // ---- Stream Header + 4 MiB Flash + CRC32 Footer ----
    a.mov_l_label(4, "banner_dump");
    a.mov_imm(5, 24);
    a.bsr("draw_banner");
    a.nop();
    a.bsr("init_progress_bar");
    a.nop();
    a.bsr("sys_put_disp_dd");
    a.nop();

    // Populate 16-byte header at BUF_HDR: "SHRM", version=1, flash_base, flash_size.
    a.mov_l_lit(1, BUF_HDR);
    a.mov_l_lit(0, u32::from_be_bytes(DUMPER_HEADER_MAGIC));
    a.mov_l_store_disp(0, 1, 0);
    a.mov_imm(0, 1);
    a.mov_l_store_disp(0, 1, 1);
    a.mov_l_lit(0, flash_base);
    a.mov_l_store_disp(0, 1, 2);
    a.mov_l_lit(0, flash_size);
    a.mov_l_store_disp(0, 1, 3);

    a.mov_reg(1, 4);
    a.mov_imm(5, 16);
    a.bsr("sys_comm_writen");
    a.nop();
    a.extu_w(0, 0);
    a.cmp_eq_imm(0);
    a.bt("hdr_sent");
    a.cmp_eq_imm(10);
    a.bt_far("clean_reboot");
    a.bra("usb_reconnect");
    a.nop();

    // Initialize dump state in callee-saved registers (preserved across OS syscalls).
    a.label("hdr_sent");
    a.mov_l_lit(8, flash_base); // r8  = source flash cursor (uncached P2)
    a.mov_l_lit(9, total_chunks); // r9  = remaining 4 KiB chunks
    a.mov_imm(10, -1); // r10 = running CRC32 (0xFFFF_FFFF)
    a.mov_l_lit(11, BUF_CRC_TAB); // r11 = CRC32 lookup table base
    a.mov_imm(12, 0); // r12 = progress bar x column (0..127)
    a.mov_l_lit(13, chunks_per_pixel); // r13 = chunks left until next LCD pixel

    a.label("dump_chunk_lp");
    // Copy 4096 bytes from uncached flash (@r8+) to P1 RAM (BUF_CHUNK) while updating CRC32.
    a.mov_l_lit(1, BUF_CHUNK);
    a.mov_l_lit(2, DUMPER_CHUNK_SIZE);
    a.label("copy_crc_lp");
    a.mov_b_load_postinc(8, 3);
    a.mov_b_store(3, 1);
    a.add_imm(1, 1);
    a.extu_b(3, 3);
    a.xor_reg(10, 3);
    a.mov_reg(3, 0);
    a.and_imm_r0(0xFF);
    a.shll2(0);
    a.mov_l_load_r0(11, 4);
    a.shlr8(10);
    a.xor_reg(4, 10);
    a.dt(2);
    a.bf("copy_crc_lp");

    // Transmit the 4 KiB chunk over USB bulk IN.
    a.mov_l_lit(4, BUF_CHUNK);
    a.mov_l_lit(5, DUMPER_CHUNK_SIZE);
    a.bsr("sys_comm_writen");
    a.nop();
    a.extu_w(0, 0);
    a.cmp_eq_imm(0);
    a.bt("chunk_sent");
    a.cmp_eq_imm(10);
    a.bt_far("clean_reboot");
    a.bra("usb_reconnect");
    a.nop();

    // Advance LCD progress bar every chunks_per_pixel chunks.
    a.label("chunk_sent");
    a.dt(13);
    a.bf("skip_progress");
    a.mov_l_lit(13, chunks_per_pixel);
    a.mov_l_lit(0, 128);
    a.cmp_hi(12, 0); // T=1 if 128 > r12
    a.bf("skip_progress");
    a.mov_reg(12, 4);
    a.bsr("draw_progress_col");
    a.nop();
    a.bsr("sys_put_disp_dd");
    a.nop();
    a.add_imm(12, 1);

    a.label("skip_progress");
    a.dt(9);
    a.bf_far("dump_chunk_lp");

    // Finalize CRC32 (!r10) and send 16-byte footer: "DONE", crc32, flash_size, 0.
    a.not_reg(10, 10);
    a.mov_l_lit(1, BUF_HDR);
    a.mov_l_lit(0, u32::from_be_bytes(DUMPER_FOOTER_MAGIC));
    a.mov_l_store_disp(0, 1, 0);
    a.mov_l_store_disp(10, 1, 1);
    a.mov_l_lit(0, flash_size);
    a.mov_l_store_disp(0, 1, 2);
    a.mov_imm(0, 0);
    a.mov_l_store_disp(0, 1, 3);

    a.mov_reg(1, 4);
    a.mov_imm(5, 16);
    a.bsr("sys_comm_writen");
    a.nop();
    a.extu_w(0, 0);
    a.cmp_eq_imm(0);
    a.bt("footer_sent");
    a.cmp_eq_imm(10);
    a.bt_far("clean_reboot");
    a.bra("usb_reconnect");
    a.nop();

    // Display completion banner and briefly await host 'K' confirmation before detaching USB.
    a.label("footer_sent");
    a.mov_l_label(4, "banner_done");
    a.mov_imm(5, 24);
    a.bsr("draw_banner");
    a.nop();
    a.bsr("sys_put_disp_dd");
    a.nop();

    a.mov_imm(8, 3); // up to 3x 1s timeouts
    a.label("wait_ack_lp");
    a.mov_l_lit(4, BUF_RX_BYTE);
    a.bsr("sys_comm_read1");
    a.nop();
    a.extu_w(0, 0);
    a.cmp_eq_imm(0);
    a.bt("got_ack_byte");
    a.cmp_eq_imm(8); // 1s timeout
    a.bf("clean_reboot");
    a.dt(8);
    a.bf("wait_ack_lp");
    a.bra("clean_reboot");
    a.nop();

    a.label("got_ack_byte");
    a.mov_l_lit(1, BUF_RX_BYTE);
    a.mov_b_load(1, 0);
    a.cmp_eq_imm(DUMPER_ACK_BYTE as i8);
    a.bf("wait_ack_lp");
    a.bra("clean_reboot");
    a.nop();

    // ---- USB link error recovery: close channel and wait for host to reconnect ----
    a.label("usb_reconnect");
    a.mov_imm(4, 1);
    a.bsr("sys_comm_close");
    a.nop();
    a.bra("usb_connect");
    a.nop();

    // ---- Clean Hardware Reset ----
    a.label("clean_reboot");
    a.mov_imm(4, 1);
    a.bsr("sys_comm_close");
    a.nop();
    // Trigger SH7305 RWDT power-on reset (RWTCNT=0x5AFF, RWTCSR=0xA5C0 -> ~30 us overflow).
    a.mov_l_lit(1, RWTCNT_ADDR);
    a.mov_l_lit(0, 0x0000_5AFF);
    a.mov_w_store(0, 1);
    a.mov_l_lit(1, RWTCSR_ADDR);
    a.mov_l_lit(0, 0x0000_A5C0);
    a.mov_w_store(0, 1);
    a.mov_l_lit(2, 100_000);
    a.label("wdt_wait_lp");
    a.dt(2);
    a.bf("wdt_wait_lp");
    // Fallback if RWDT did not reset (e.g., emulator): jump to reset vector 0xA000_0000.
    a.mov_l_lit(0, 0xA000_0000);
    a.jmp(0);
    a.nop();

    // ---- Helper: draw_banner(r4=src_128B, r5=y_row) ----
    a.label("draw_banner");
    a.sts_l_pr_push(15);
    a.mov_l_push(4, 15);
    a.mov_l_push(5, 15);
    a.bsr("sys_get_vram");
    a.nop();
    a.mov_l_load_postinc(15, 5);
    a.mov_l_load_postinc(15, 4);
    a.shll2(5);
    a.shll2(5);
    a.add_reg(5, 0);
    a.mov_l_lit(2, 128);
    a.label("draw_banner_lp");
    a.mov_b_load_postinc(4, 1);
    a.mov_b_store(1, 0);
    a.add_imm(0, 1);
    a.dt(2);
    a.bf("draw_banner_lp");
    a.lds_l_pr_pop(15);
    a.rts();
    a.nop();

    // ---- Helper: init_progress_bar() ----
    // Draws top border at y=36, clears y=37..44, draws bottom border at y=45.
    a.label("init_progress_bar");
    a.sts_l_pr_push(15);
    a.bsr("sys_get_vram");
    a.nop();
    a.mov_l_lit(1, 36 * 16);
    a.add_reg(1, 0); // r0 = &vram[36 * 16]
    a.mov_imm(1, -1); // 0xFF
    a.mov_imm(2, 16);
    a.label("pb_top_lp");
    a.mov_b_store(1, 0);
    a.add_imm(0, 1);
    a.dt(2);
    a.bf("pb_top_lp");
    a.mov_imm(1, 0);
    a.mov_l_lit(2, 8 * 16); // clear rows 37..44
    a.label("pb_mid_lp");
    a.mov_b_store(1, 0);
    a.add_imm(0, 1);
    a.dt(2);
    a.bf("pb_mid_lp");
    a.mov_imm(1, -1); // 0xFF
    a.mov_imm(2, 16);
    a.label("pb_bot_lp");
    a.mov_b_store(1, 0);
    a.add_imm(0, 1);
    a.dt(2);
    a.bf("pb_bot_lp");
    a.lds_l_pr_pop(15);
    a.rts();
    a.nop();

    // ---- Helper: draw_progress_col(r4 = x in 0..127) ----
    // Fills rows y=38..43 at pixel column x.
    a.label("draw_progress_col");
    a.sts_l_pr_push(15);
    a.mov_reg(4, 0);
    a.and_imm_r0(7); // r0 = bit index (0..7)
    a.mov_l_lit(2, 0x80);
    a.tst_reg(0, 0);
    a.bt("col_mask_done");
    a.label("col_mask_lp");
    a.shlr(2);
    a.dt(0);
    a.bf("col_mask_lp");
    a.label("col_mask_done");
    a.shlr2(4);
    a.shlr(4); // r4 = byte_col (0..15)
    a.mov_l_push(2, 15); // save bit mask
    a.mov_l_push(4, 15); // save byte_col
    a.bsr("sys_get_vram");
    a.nop();
    a.mov_l_load_postinc(15, 4); // byte_col
    a.mov_l_load_postinc(15, 2); // bit mask
    a.mov_l_lit(1, 38 * 16);
    a.add_reg(4, 1);
    a.add_reg(1, 0); // r0 = &vram[38 * 16 + byte_col]
    a.mov_imm(3, 6); // 6 rows: y=38..43
    a.label("col_fill_lp");
    a.mov_b_load(0, 1);
    a.or_reg(2, 1);
    a.mov_b_store(1, 0);
    a.add_imm(0, 16);
    a.dt(3);
    a.bf("col_fill_lp");
    a.lds_l_pr_pop(15);
    a.rts();
    a.nop();

    // ---- Casio OS Syscall Trampolines (0x8001_0070) ----
    a.flush_lits_raw();
    for &(label, syscall_id) in &[
        ("sys_put_disp_dd", 0x0028u32),
        ("sys_get_vram", 0x0135),
        ("sys_all_clr_vram", 0x0143),
        ("sys_comm_open", 0x028D),
        ("sys_comm_close", 0x028E),
        ("sys_comm_read1", 0x0290),
        ("sys_comm_writen", 0x0293),
    ] {
        a.label(label);
        a.mov_l_lit(2, 0x8001_0070);
        a.mov_l_lit(0, syscall_id);
        a.jmp(2);
        a.nop();
        a.flush_lits_raw();
    }

    // ---- Pre-rendered 128x8 LCD status strips ----
    a.label("banner_title");
    a.emit_bytes_aligned(&render_strip("SH7305 ROM DUMP", true));
    a.label("banner_wait");
    a.emit_bytes_aligned(&render_strip("WAIT USB...", false));
    a.label("banner_ready");
    a.emit_bytes_aligned(&render_strip("READY (USB)", false));
    a.label("banner_dump");
    a.emit_bytes_aligned(&render_strip("DUMPING ROM...", false));
    a.label("banner_done");
    a.emit_bytes_aligned(&render_strip("DONE! REBOOTING", false));
    a.label("banner_hint");
    a.emit_bytes_aligned(&render_strip("AC/ON = REBOOT", false));

    let mut bytes = a.finish(DUMPER_LOAD_ADDR);
    while !bytes.len().is_multiple_of(4) {
        bytes.push(0);
    }
    bytes
}

/// Reference IEEE 802.3 CRC32 (used by ROM dumper tests and HLE savestate verification).
pub(crate) fn crc32_ieee(data: &[u8]) -> u32 {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Machine;

    #[test]
    fn stub_assembles_cleanly_within_4kib_and_has_no_flash_writes() {
        let stub = build_rom_dumper_stub();
        assert!(
            stub.len() <= 0x1000,
            "stub exceeded 4 KiB: {} bytes",
            stub.len()
        );
        assert_eq!(stub.len() % 4, 0, "stub must be 4-byte aligned");

        // Verify no CFI flash command addresses (0xA000_0AAA / 0xA000_0554 / 0xA000_0555) appear in literals.
        for &w in stub.as_chunks::<4>().0 {
            let v = u32::from_be_bytes(w);
            assert_ne!(v, 0xA000_0AAA, "unexpected flash CFI unlock literal");
            assert_ne!(v, 0xA000_0554, "unexpected flash CFI unlock literal");
            assert_ne!(v, 0xA000_0555, "unexpected flash CFI unlock literal");
        }
    }

    /// Runs the assembled SH-4A ROM dumper stub inside `sh7305::Machine` with a mock
    /// `0x8001_0070` Casio OS syscall dispatcher to verify the entire protocol end-to-end.
    #[test]
    fn stub_executes_full_dump_and_crc32_in_emulator() {
        const TEST_FLASH_SIZE: u32 = 2 * DUMPER_CHUNK_SIZE; // 8 KiB (2 chunks)
        const MOCK_VRAM_ADDR: u32 = 0x8804_0000;

        let stub = build_rom_dumper_stub_for(DUMPER_FLASH_BASE, TEST_FLASH_SIZE);

        let mut m = Machine::new();
        // Populate first 8 KiB of flash with deterministic non-trivial pattern.
        let mut expected_rom = vec![0u8; TEST_FLASH_SIZE as usize];
        for (i, b) in expected_rom.iter_mut().enumerate() {
            *b = ((i.wrapping_mul(131) ^ (i >> 5) ^ 0xA5) & 0xFF) as u8;
        }
        m.load_rom(&expected_rom);

        // Place stub at P2 uncached load address (backed by RAM at offset 0x0003_0000).
        let ram_off = (DUMPER_LOAD_ADDR & 0x00FF_FFFF) as usize;
        m.bus.ram[ram_off..ram_off + stub.len()].copy_from_slice(&stub);

        // Start CPU directly at DUMPER_START_ADDR with a clean stack in RAM.
        m.cpu.pc = DUMPER_START_ADDR;
        m.cpu.r[15] = 0x8807_F000;
        m.cpu.sr = 0x4000_00F0;

        // Simulated USB host RX queue: "DMP?" followed by final 'K' confirmation.
        let mut rx_queue: Vec<u8> = Vec::new();
        rx_queue.extend_from_slice(&DUMPER_HANDSHAKE_REQ);
        rx_queue.push(DUMPER_ACK_BYTE);
        let mut rx_pos = 0usize;

        let mut tx_stream: Vec<u8> = Vec::new();
        let mut comm_open_count = 0usize;
        let mut comm_close_count = 0usize;
        let mut put_disp_count = 0usize;

        let mut hit_wdt_reset = false;
        for _ in 0..2_000_000 {
            if m.cpu.pc == 0x8001_0070 {
                // Emulate Casio OS syscall dispatch and return via PR.
                let sys_id = m.cpu.r[0];
                let mut ret = 0u32;
                match sys_id {
                    0x0028 => {
                        // PutDisp_DD
                        put_disp_count += 1;
                    }
                    0x0135 => {
                        // GetVRAMAddress
                        ret = MOCK_VRAM_ADDR;
                    }
                    0x0143 => {
                        // Bdisp_AllClr_VRAM
                        let vram_off = (MOCK_VRAM_ADDR & 0x00FF_FFFF) as usize;
                        m.bus.ram[vram_off..vram_off + 1024].fill(0);
                    }
                    0x028D => {
                        // Comm_Open(r4 = 0x20)
                        assert_eq!(m.cpu.r[4] & 0xFFFF, 0x0020);
                        comm_open_count += 1;
                        ret = 0;
                    }
                    0x028E => {
                        // Comm_Close(r4 = 1)
                        comm_close_count += 1;
                        ret = 0;
                    }
                    0x0290 => {
                        // Comm_Read1(r4 = dst_ptr)
                        let dst = m.cpu.r[4];
                        if rx_pos < rx_queue.len() {
                            let b = rx_queue[rx_pos];
                            rx_pos += 1;
                            m.bus.write8(dst, b).unwrap();
                            ret = 0;
                        } else {
                            ret = 8; // timeout
                        }
                    }
                    0x0293 => {
                        // Comm_WriteN(r4 = src_ptr, r5 = len)
                        let src = m.cpu.r[4];
                        let len = m.cpu.r[5] as usize;
                        for i in 0..len {
                            tx_stream.push(m.bus.peek8(src.wrapping_add(i as u32)));
                        }
                        ret = 0;
                    }
                    other => panic!("unexpected syscall 0x{other:04X}"),
                }
                m.cpu.r[0] = ret;
                m.cpu.pc = m.cpu.pr;
                continue;
            }

            m.step_instruction();

            // Stop as soon as stub arms RWDT reset (RWTCNT=0xFF, RWTCSR=0xC0).
            if m.bus.wdt_cnt == 0xFF && m.bus.wdt_csr == 0xC0 {
                hit_wdt_reset = true;
                break;
            }
        }

        assert!(hit_wdt_reset, "stub did not reach RWDT hardware reset");
        assert_eq!(comm_open_count, 1);
        assert_eq!(comm_close_count, 1);
        assert!(put_disp_count >= 5);

        // Verify exact wire stream: 16B header + 8 KiB flash + 16B footer.
        assert_eq!(tx_stream.len(), 16 + TEST_FLASH_SIZE as usize + 16);
        assert_eq!(&tx_stream[0..4], &DUMPER_HEADER_MAGIC);
        assert_eq!(u32::from_be_bytes(tx_stream[4..8].try_into().unwrap()), 1);
        assert_eq!(
            u32::from_be_bytes(tx_stream[8..12].try_into().unwrap()),
            DUMPER_FLASH_BASE
        );
        assert_eq!(
            u32::from_be_bytes(tx_stream[12..16].try_into().unwrap()),
            TEST_FLASH_SIZE
        );

        let dumped = &tx_stream[16..16 + TEST_FLASH_SIZE as usize];
        assert_eq!(dumped, expected_rom.as_slice());

        let ftr = &tx_stream[16 + TEST_FLASH_SIZE as usize..];
        assert_eq!(&ftr[0..4], &DUMPER_FOOTER_MAGIC);
        let got_crc = u32::from_be_bytes(ftr[4..8].try_into().unwrap());
        let expected_crc = crc32_ieee(&expected_rom);
        assert_eq!(got_crc, expected_crc, "CRC32 mismatch");
        assert_eq!(
            u32::from_be_bytes(ftr[8..12].try_into().unwrap()),
            TEST_FLASH_SIZE
        );
        assert_eq!(u32::from_be_bytes(ftr[12..16].try_into().unwrap()), 0);

        // Verify progress bar border + filled pixels were drawn in VRAM.
        let vram_off = (MOCK_VRAM_ADDR & 0x00FF_FFFF) as usize;
        assert_eq!(m.bus.ram[vram_off + 36 * 16], 0xFF); // top bar rule
        assert_eq!(m.bus.ram[vram_off + 45 * 16], 0xFF); // bottom bar rule
        assert_eq!(m.bus.ram[vram_off + 38 * 16], 0xC0); // 2 pixels filled (bits 7 and 6)
    }

    #[test]
    fn stub_keeps_usb_open_on_comm_read1_status_5_and_honors_keysc_ac_on() {
        let stub = build_rom_dumper_stub_for(DUMPER_FLASH_BASE, DUMPER_CHUNK_SIZE);
        let mut m = Machine::new();
        m.load_test_rom();
        let ram_off = (DUMPER_LOAD_ADDR & 0x00FF_FFFF) as usize;
        m.bus.ram[ram_off..ram_off + stub.len()].copy_from_slice(&stub);
        m.cpu.pc = DUMPER_START_ADDR;
        m.cpu.r[15] = 0x8807_F000;
        m.cpu.sr = 0x4000_00F0;

        let mut open_count = 0usize;
        let mut close_count = 0usize;
        let mut read5_count = 0usize;
        let mut hit_wdt_reset = false;
        for _ in 0..500_000 {
            if m.cpu.pc == 0x8001_0070 {
                let sys_id = m.cpu.r[0];
                m.cpu.r[0] = match sys_id {
                    0x0135 => 0x8804_0000,
                    0x028D => {
                        open_count += 1;
                        0
                    }
                    0x0290 => {
                        read5_count += 1;
                        // After 5 polls returning status 5 (waiting for host 0x41/0x01), press AC/ON.
                        if read5_count == 5 {
                            m.set_key(0, 0, true);
                        }
                        5
                    }
                    0x028E => {
                        close_count += 1;
                        0
                    }
                    _ => 0,
                };
                m.cpu.pc = m.cpu.pr;
                continue;
            }
            m.step_instruction();
            if m.bus.wdt_cnt == 0xFF && m.bus.wdt_csr == 0xC0 {
                hit_wdt_reset = true;
                break;
            }
        }
        assert_eq!(
            open_count, 1,
            "must not repeatedly reopen USB while waiting for host"
        );
        assert_eq!(close_count, 1, "Comm_Close should only run once on exit");
        assert!(read5_count >= 5);
        assert!(
            hit_wdt_reset,
            "AC/ON via KIUDATA0 must trigger clean RWDT reset"
        );
    }

    #[test]
    fn stub_aborts_cleanly_on_ac_on_during_wait() {
        let stub = build_rom_dumper_stub_for(DUMPER_FLASH_BASE, DUMPER_CHUNK_SIZE);
        let mut m = Machine::new();
        m.load_test_rom();
        let ram_off = (DUMPER_LOAD_ADDR & 0x00FF_FFFF) as usize;
        m.bus.ram[ram_off..ram_off + stub.len()].copy_from_slice(&stub);
        m.cpu.pc = DUMPER_START_ADDR;
        m.cpu.r[15] = 0x8807_F000;
        m.cpu.sr = 0x4000_00F0;

        let mut closed = false;
        let mut hit_wdt_reset = false;
        for _ in 0..500_000 {
            if m.cpu.pc == 0x8001_0070 {
                let sys_id = m.cpu.r[0];
                m.cpu.r[0] = match sys_id {
                    0x0135 => 0x8804_0000,
                    0x028D => 0,  // Comm_Open OK
                    0x0290 => 10, // Comm_Read1 -> AC/ON pressed
                    0x028E => {
                        closed = true;
                        0
                    }
                    _ => 0,
                };
                m.cpu.pc = m.cpu.pr;
                continue;
            }
            m.step_instruction();
            if m.bus.wdt_cnt == 0xFF && m.bus.wdt_csr == 0xC0 {
                hit_wdt_reset = true;
                break;
            }
        }
        assert!(closed, "Comm_Close not called on AC/ON abort");
        assert!(hit_wdt_reset, "RWDT reset not triggered on AC/ON abort");
    }
}
