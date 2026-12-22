//! Resident USB RPC add-in (`RPC.g1a`) builder and 5x7 LCD status banner generator.

use crate::asm::Asm;
use crate::g1a::{G1A_CODE_VADDR, pack_g1a};
use crate::protocol::*;

// ---------------------------------------------------------------------------
// 5x7 monochrome bitmap banner generator (128x8 = 128 bytes per status strip)
// ---------------------------------------------------------------------------

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0E],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        '=' => [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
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

// ---------------------------------------------------------------------------
// Build RPC.g1a
// ---------------------------------------------------------------------------

/// Builds the standalone SH-4A `RPC.g1a` add-in image.
pub(crate) fn build_rpc_g1a() -> Vec<u8> {
    // Workspace frame layout (FRAME_SIZE = 0x5800 allocated on SP, r14 = 64B-aligned base):
    //   0x0000..0x007F : exc_out & saved regs (accessed via P2 uncached exc_p2 = r14 | 0x2000_0000)
    //     [0..5]  : EXPEVT, TEA, SPC, SSR, TRA
    //     [5]     : RESUME_PC (exec_fault_ret)
    //     [6]     : CLEAN_SR (MD=1, RB=0, BL=0, IMASK=15)
    //     [7]     : FAULT_FLAG (0=ok, 1=fault)
    //     [8..16] : saved r15, r14, r13, r12, r11, r10, r9, r8
    //     [16..20]: saved pr, gbr, vbr, sr
    //   0x0080..0x008F : req_hdr (5 bytes: cmd + payload_len_be)
    //   0x0090..0x009F : resp_hdr (16 bytes: "SHOK", status, cmd, 0, 0, ret, len)
    //   0x00A0..0x00A3 : rx_byte scratch
    //   0x00A4..0x00A7 : saved out_len for EXEC
    //   0x00A8..0x00AB : saved flags for EXEC
    //   0x0100..0x07FF : P2 uncached VBR table (vbr_p2 = (r14 + 0x0100) | 0x2000_0000)
    //   0x0800..0x17FF : out_buf (4096 bytes)
    //   0x1800..0x1FFF : scratch_buf (2048 bytes, passed in r6 to EXEC snippets)
    //   0x2000..0x56FF : code_buf / rx_buf (14080 bytes)
    const FRAME_SIZE: u32 = 0x5800;
    const OFF_REQ_HDR: u32 = 0x0080;
    const OFF_RESP_HDR: u32 = 0x0090;
    const OFF_RX_BYTE: u32 = 0x00A0;
    const OFF_OUT_LEN: u32 = 0x00A4;
    const OFF_FLAGS: u32 = 0x00A8;
    const OFF_VBR_BASE: u32 = 0x0100;
    const OFF_OUT_BUF: u32 = 0x0800;
    const OFF_SCRATCH_BUF: u32 = 0x1800;
    const OFF_CODE_BUF: u32 = 0x2000;

    // Tiny P2 uncached exception handler copied to vbr_p2 + 0x100 and vbr_p2 + 0x400.
    // Runs in Bank 1 with GBR = exc_p2; zero stack use, restores clean privileged SR & jumps to RESUME_PC.
    let exc_handler_bytes: Vec<u8> = {
        let mut h = Asm::new();
        h.mov_l_lit(1, 0xFF00_0024); // EXPEVT
        h.mov_l_load(1, 0);
        h.mov_l_store_gbr(0);
        h.mov_l_lit(1, 0xFF00_000C); // TEA
        h.mov_l_load(1, 0);
        h.mov_l_store_gbr(1);
        h.stc_spc(0);
        h.mov_l_store_gbr(2);
        h.stc_ssr(0);
        h.mov_l_store_gbr(3);
        h.mov_l_lit(1, 0xFF00_0020); // TRA
        h.mov_l_load(1, 0);
        h.mov_l_store_gbr(4);
        h.mov_imm(0, 1);
        h.mov_l_store_gbr(7); // FAULT_FLAG = 1
        h.mov_l_load_gbr(5); // RESUME_PC
        h.ldc_spc(0);
        h.mov_l_load_gbr(6); // CLEAN_SR
        h.ldc_ssr(0);
        h.rte();
        h.nop();
        let mut bytes = h.finish(0);
        while !bytes.len().is_multiple_of(4) {
            bytes.push(0);
        }
        bytes
    };

    let mut a = Asm::new();

    // ---- Entry at 0x0030_0200 ----
    a.sts_l_pr_push(15);
    for r in 8..=14 {
        a.mov_l_push(r, 15);
    }
    a.mov_l_lit(0, FRAME_SIZE);
    a.sub_reg(0, 15);
    // r14 = (r15 + 0x3F) & !0x3F  (64-byte aligned workspace base inside our stack frame)
    a.mov_reg(15, 14);
    a.add_imm(14, 0x3F);
    a.mov_l_lit(0, !0x3Fu32);
    a.and_reg(0, 14);

    // Flush D-cache over 0x0000..0x0800 (exc_out + VBR table) so P2 writes never alias dirty cache lines
    a.mov_reg(14, 1);
    a.mov_l_lit(2, 0x0800 / 32);
    a.label("ocbp_init");
    a.ocbp(1);
    a.add_imm(1, 32);
    a.dt(2);
    a.bf("ocbp_init");
    a.synco();

    // Copy exception handler to vbr_p2 + 0x100 and vbr_p2 + 0x400
    a.mov_l_lit(8, OFF_VBR_BASE);
    a.add_reg(14, 8);
    a.mov_l_lit(0, 0x2000_0000);
    a.or_reg(0, 8); // r8 = vbr_p2
    a.flush_lits();

    for &vec_off in &[0x100u32, 0x400u32] {
        a.mov_l_lit(1, vec_off);
        a.add_reg(8, 1);
        a.mov_l_label(2, "exc_handler_blob");
        a.mov_l_lit(3, (exc_handler_bytes.len() / 4) as u32);
        let lp = a.uid("cp_exc");
        a.label(&lp);
        a.mov_l_load_postinc(2, 0);
        a.mov_l_store(0, 1);
        a.add_imm(1, 4);
        a.dt(3);
        a.bf(&lp);
    }
    a.flush_lits();

    // Initial LCD chrome: clear VRAM, draw top title + bottom exit hint
    a.bsr("sys_all_clr_vram");
    a.nop();
    a.mov_l_label(4, "banner_title");
    a.mov_imm(5, 0); // row 0 (y=0..7)
    a.bsr("draw_banner");
    a.nop();
    a.mov_l_label(4, "banner_hint");
    a.mov_imm(5, 56); // row 56 (y=56..63)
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
    a.bt("rpc_connected");
    a.cmp_eq_imm(10); // AC/ON pressed
    a.bt_far("rpc_exit");
    a.cmp_eq_imm(4); // already open
    a.bf("usb_connect");
    a.mov_imm(4, 1);
    a.bsr("sys_comm_close");
    a.nop();
    a.bra("usb_connect");
    a.nop();
    a.flush_lits();

    // ---- Connected & Ready ----
    a.label("rpc_connected");
    a.mov_l_label(4, "banner_ready");
    a.mov_imm(5, 24);
    a.bsr("draw_banner");
    a.nop();
    a.bsr("sys_put_disp_dd");
    a.nop();

    // ---- Command Sync Loop (scan for 4-byte magic "SHRP") ----
    a.label("rpc_sync");
    a.mov_imm(8, 0); // r8 = rolling 4-byte magic shift register

    a.label("sync_byte");
    a.mov_l_lit(4, OFF_RX_BYTE);
    a.add_reg(14, 4);
    a.bsr("sys_comm_read1");
    a.nop();
    a.extu_w(0, 0);
    a.cmp_eq_imm(0);
    a.bt("sync_got_byte");
    a.cmp_eq_imm(8); // 1s timeout -> keep waiting
    a.bt("sync_byte");
    a.cmp_eq_imm(10); // AC/ON -> exit cleanly
    a.bt_far("rpc_close_and_exit");
    // Disconnected or link error -> close & reconnect
    a.mov_imm(4, 1);
    a.bsr("sys_comm_close");
    a.nop();
    a.bra("usb_connect");
    a.nop();

    a.label("sync_got_byte");
    a.mov_l_lit(1, OFF_RX_BYTE);
    a.add_reg(14, 1);
    a.mov_b_load(1, 0);
    a.extu_b(0, 0);
    a.shll8(8);
    a.or_reg(0, 8);
    a.mov_l_lit(1, u32::from_be_bytes(REQ_MAGIC));
    a.cmp_eq(1, 8);
    a.bf("sync_byte");

    // ---- Read 5-byte header: cmd(u8), payload_len(u32 BE) ----
    a.mov_l_lit(4, OFF_REQ_HDR);
    a.add_reg(14, 4);
    a.mov_imm(5, 5);
    a.bsr("sys_comm_readn");
    a.nop();
    a.extu_w(0, 0);
    a.cmp_eq_imm(0);
    a.bt("hdr_ok");
    a.cmp_eq_imm(10);
    a.bt_far("rpc_close_and_exit");
    a.mov_imm(4, 1);
    a.bsr("sys_comm_close");
    a.nop();
    a.bra("usb_connect");
    a.nop();
    a.flush_lits();

    a.label("hdr_ok");
    // r9 = cmd (u8), r10 = payload_len (u32 BE from bytes 1..5 of req_hdr)
    a.mov_l_lit(1, OFF_REQ_HDR);
    a.add_reg(14, 1);
    a.mov_b_load_postinc(1, 9);
    a.extu_b(9, 9);
    a.mov_imm(10, 0);
    for _ in 0..4 {
        a.mov_b_load_postinc(1, 0);
        a.extu_b(0, 0);
        a.shll8(10);
        a.or_reg(0, 10);
    }

    // Validate payload_len <= MAX_PAYLOAD
    a.mov_l_lit(1, MAX_PAYLOAD);
    a.cmp_hi(1, 10); // T=1 if r10 > MAX_PAYLOAD
    a.bf("payload_len_ok");
    a.mov_imm(4, STATUS_ERR as i8);
    a.mov_reg(9, 5);
    a.mov_imm(6, 0);
    a.mov_imm(7, 0);
    a.bsr("send_resp");
    a.nop();
    a.bra("rpc_sync");
    a.nop();

    a.label("payload_len_ok");
    a.tst_reg(10, 10);
    a.bt("dispatch_cmd");
    // Read r10 payload bytes into code_buf (r14 + OFF_CODE_BUF)
    a.mov_l_lit(4, OFF_CODE_BUF);
    a.add_reg(14, 4);
    a.mov_reg(10, 5);
    a.bsr("sys_comm_readn");
    a.nop();
    a.extu_w(0, 0);
    a.cmp_eq_imm(0);
    a.bt("dispatch_cmd");
    a.cmp_eq_imm(10);
    a.bt_far("rpc_close_and_exit");
    a.mov_imm(4, 1);
    a.bsr("sys_comm_close");
    a.nop();
    a.bra("usb_connect");
    a.nop();
    a.flush_lits();

    // ---- Command Dispatch (r9 = cmd, r10 = payload_len) ----
    a.label("dispatch_cmd");
    a.mov_reg(9, 0);
    a.cmp_eq_imm(CMD_PING as i8);
    a.bt_far("cmd_ping");
    a.cmp_eq_imm(CMD_READ_MEM as i8);
    a.bt_far("cmd_read_mem");
    a.cmp_eq_imm(CMD_WRITE_MEM as i8);
    a.bt_far("cmd_write_mem");
    a.cmp_eq_imm(CMD_EXEC as i8);
    a.bt_far("cmd_exec");
    a.cmp_eq_imm(CMD_INFO as i8);
    a.bt_far("cmd_info");
    a.mov_l_lit(1, CMD_QUIT as u32);
    a.cmp_eq(1, 9);
    a.bt_far("cmd_quit");

    // Unknown command
    a.mov_imm(4, STATUS_ERR as i8);
    a.mov_reg(9, 5);
    a.mov_imm(6, 0);
    a.mov_imm(7, 0);
    a.bsr("send_resp");
    a.nop();
    a.bra("rpc_sync");
    a.nop();

    // ---- CMD_PING (0x01) ----
    a.label("cmd_ping");
    a.mov_imm(4, STATUS_OK as i8);
    a.mov_imm(5, CMD_PING as i8);
    a.mov_l_lit(6, u32::from_be_bytes(*b"PONG"));
    a.mov_imm(7, 0);
    a.bsr("send_resp");
    a.nop();
    a.bra("rpc_sync");
    a.nop();

    // ---- CMD_QUIT (0xFF) ----
    a.label("cmd_quit");
    a.mov_imm(4, STATUS_OK as i8);
    a.mov_l_lit(5, CMD_QUIT as u32);
    a.mov_imm(6, 0);
    a.mov_imm(7, 0);
    a.bsr("send_resp");
    a.nop();
    a.bra("rpc_close_and_exit");
    a.nop();

    // ---- CMD_INFO (0x05) ----
    a.label("cmd_info");
    a.mov_l_lit(1, OFF_OUT_BUF);
    a.add_reg(14, 1);
    a.mov_imm(0, 1); // version = 1
    a.mov_l_store_disp(0, 1, 0);
    a.mov_l_lit(0, OFF_CODE_BUF);
    a.add_reg(14, 0);
    a.mov_l_store_disp(0, 1, 1); // code_buf
    a.mov_l_lit(0, OFF_OUT_BUF);
    a.add_reg(14, 0);
    a.mov_l_store_disp(0, 1, 2); // out_buf
    a.mov_l_lit(0, OFF_SCRATCH_BUF);
    a.add_reg(14, 0);
    a.mov_l_store_disp(0, 1, 3); // scratch_buf
    a.mov_l_store_disp(15, 1, 4); // current sp
    a.stc_vbr(0);
    a.mov_l_store_disp(0, 1, 5); // current vbr
    a.mov_imm(4, STATUS_OK as i8);
    a.mov_imm(5, CMD_INFO as i8);
    a.mov_imm(6, 0);
    a.mov_imm(7, 24);
    a.bsr("send_resp");
    a.nop();
    a.bra("rpc_sync");
    a.nop();
    a.flush_lits();

    // ---- CMD_READ_MEM (0x02): payload = addr(u32), width(u16), count(u16) ----
    a.label("cmd_read_mem");
    a.mov_l_lit(1, OFF_CODE_BUF);
    a.add_reg(14, 1);
    a.mov_l_load_disp(1, 0, 2); // r2 = addr
    a.add_imm(1, 4);
    a.mov_w_load_postinc(1, 3);
    a.extu_w(3, 3); // r3 = width (1/2/4)
    a.mov_w_load_postinc(1, 8);
    a.extu_w(8, 8); // r8 = count
    a.mov_l_lit(11, OFF_OUT_BUF);
    a.add_reg(14, 11); // r11 = dst cursor
    a.mov_imm(12, 0); // r12 = total bytes

    a.tst_reg(8, 8);
    a.bt("read_mem_done");

    a.mov_reg(3, 0);
    a.cmp_eq_imm(1);
    a.bt("read_mem_1");
    a.cmp_eq_imm(2);
    a.bt("read_mem_2");
    a.cmp_eq_imm(4);
    a.bt("read_mem_4");
    // Bad width
    a.mov_imm(4, STATUS_ERR as i8);
    a.mov_imm(5, CMD_READ_MEM as i8);
    a.mov_imm(6, 0);
    a.mov_imm(7, 0);
    a.bsr("send_resp");
    a.nop();
    a.bra("rpc_sync");
    a.nop();

    a.label("read_mem_1");
    a.mov_reg(8, 12);
    a.label("read_mem_1_lp");
    a.mov_b_load_postinc(2, 0);
    a.mov_b_store(0, 11);
    a.add_imm(11, 1);
    a.dt(8);
    a.bf("read_mem_1_lp");
    a.bra("read_mem_done");
    a.nop();

    a.label("read_mem_2");
    a.mov_reg(8, 12);
    a.shll(12);
    a.label("read_mem_2_lp");
    a.mov_w_load_postinc(2, 0);
    a.mov_w_store(0, 11);
    a.add_imm(11, 2);
    a.dt(8);
    a.bf("read_mem_2_lp");
    a.bra("read_mem_done");
    a.nop();

    a.label("read_mem_4");
    a.mov_reg(8, 12);
    a.shll2(12);
    a.label("read_mem_4_lp");
    a.mov_l_load_postinc(2, 0);
    a.mov_l_store(0, 11);
    a.add_imm(11, 4);
    a.dt(8);
    a.bf("read_mem_4_lp");

    a.label("read_mem_done");
    a.mov_imm(4, STATUS_OK as i8);
    a.mov_imm(5, CMD_READ_MEM as i8);
    a.mov_imm(6, 0);
    a.mov_reg(12, 7);
    a.bsr("send_resp");
    a.nop();
    a.bra("rpc_sync");
    a.nop();
    a.flush_lits();

    // ---- CMD_WRITE_MEM (0x03): payload = addr(u32), width(u16), count(u16), data... ----
    a.label("cmd_write_mem");
    a.mov_l_lit(1, OFF_CODE_BUF);
    a.add_reg(14, 1);
    a.mov_l_load_disp(1, 0, 2); // r2 = addr
    a.add_imm(1, 4);
    a.mov_w_load_postinc(1, 3);
    a.extu_w(3, 3); // r3 = width
    a.mov_w_load_postinc(1, 8);
    a.extu_w(8, 8); // r8 = count, r1 now points at data

    a.tst_reg(8, 8);
    a.bt("write_mem_done");
    a.mov_reg(3, 0);
    a.cmp_eq_imm(1);
    a.bt("write_mem_1");
    a.cmp_eq_imm(2);
    a.bt("write_mem_2");
    a.cmp_eq_imm(4);
    a.bt("write_mem_4");
    a.mov_imm(4, STATUS_ERR as i8);
    a.mov_imm(5, CMD_WRITE_MEM as i8);
    a.mov_imm(6, 0);
    a.mov_imm(7, 0);
    a.bsr("send_resp");
    a.nop();
    a.bra("rpc_sync");
    a.nop();

    a.label("write_mem_1");
    a.mov_b_load_postinc(1, 0);
    a.mov_b_store(0, 2);
    a.add_imm(2, 1);
    a.dt(8);
    a.bf("write_mem_1");
    a.bra("write_mem_done");
    a.nop();

    a.label("write_mem_2");
    a.mov_w_load_postinc(1, 0);
    a.mov_w_store(0, 2);
    a.add_imm(2, 2);
    a.dt(8);
    a.bf("write_mem_2");
    a.bra("write_mem_done");
    a.nop();

    a.label("write_mem_4");
    a.mov_l_load_postinc(1, 0);
    a.mov_l_store(0, 2);
    a.add_imm(2, 4);
    a.dt(8);
    a.bf("write_mem_4");

    a.label("write_mem_done");
    a.mov_imm(4, STATUS_OK as i8);
    a.mov_imm(5, CMD_WRITE_MEM as i8);
    a.mov_imm(6, 0);
    a.mov_imm(7, 0);
    a.bsr("send_resp");
    a.nop();
    a.bra("rpc_sync");
    a.nop();
    a.flush_lits();

    // ---- CMD_EXEC (0x04): payload = flags(u32), out_len(u32), code... ----
    a.label("cmd_exec");
    a.mov_l_label(4, "banner_exec");
    a.mov_imm(5, 24);
    a.bsr("draw_banner");
    a.nop();
    a.bsr("sys_put_disp_dd");
    a.nop();

    // Load flags and out_len (clamp out_len <= MAX_OUT)
    a.mov_l_lit(1, OFF_CODE_BUF);
    a.add_reg(14, 1);
    a.mov_l_load_disp(1, 0, 8); // r8 = flags
    a.mov_l_load_disp(1, 1, 9); // r9 = out_len
    a.mov_l_lit(2, MAX_OUT);
    a.cmp_hi(2, 9);
    a.bf("exec_outlen_ok");
    a.mov_reg(2, 9);
    a.label("exec_outlen_ok");
    // Save out_len and flags in workspace
    a.mov_l_lit(1, OFF_OUT_LEN);
    a.add_reg(14, 1);
    a.mov_l_store(9, 1);
    a.mov_l_lit(1, OFF_FLAGS);
    a.add_reg(14, 1);
    a.mov_l_store(8, 1);

    // Zero out_buf (4096 bytes = 1024 u32 words)
    a.mov_l_lit(1, OFF_OUT_BUF);
    a.add_reg(14, 1);
    a.mov_l_lit(2, MAX_OUT / 4);
    a.mov_imm(0, 0);
    a.label("exec_zero_out");
    a.mov_l_store(0, 1);
    a.add_imm(1, 4);
    a.dt(2);
    a.bf("exec_zero_out");

    // Flush D-cache (OCBP) over out_buf + scratch_buf + code_buf (0x0800..0x5700)
    // and invalidate I-cache (ICBI) over code_buf (0x2000..0x5700)
    a.mov_l_lit(1, OFF_OUT_BUF);
    a.add_reg(14, 1);
    a.mov_l_lit(2, (0x5700 - OFF_OUT_BUF) / 32);
    a.label("exec_ocbp");
    a.ocbp(1);
    a.add_imm(1, 32);
    a.dt(2);
    a.bf("exec_ocbp");

    a.mov_l_lit(1, OFF_CODE_BUF);
    a.add_reg(14, 1);
    a.mov_l_lit(2, (0x5700 - OFF_CODE_BUF) / 32);
    a.label("exec_icbi");
    a.icbi(1);
    a.add_imm(1, 32);
    a.dt(2);
    a.bf("exec_icbi");
    a.synco();

    // Pre-touch RPC.g1a's code page (0x0030_0000; entire add-in fits within 1x 4 KiB page)
    a.mov_l_lit(0, 0x0030_0000u32);
    a.mov_b_load(0, 1);
    a.flush_lits();

    // r11 = exc_p2 = r14 | 0x2000_0000
    a.mov_reg(14, 11);
    a.mov_l_lit(0, 0x2000_0000);
    a.or_reg(0, 11);

    // Clear exc_p2[0..5] and exc_p2[7] (FAULT_FLAG = 0)
    a.mov_imm(0, 0);
    for i in 0..5u16 {
        a.mov_l_store_disp(0, 11, i);
    }
    a.mov_l_store_disp(0, 11, 7);

    // Set exc_p2[5] = exec_fault_ret, exc_p2[6] = CLEAN_SR ((sr & !0x3000_0000) | 0x4000_00F0)
    a.mov_l_label(0, "exec_fault_ret");
    a.mov_l_store_disp(0, 11, 5);
    a.stc_sr(0);
    a.mov_l_lit(1, !0x3000_0000u32);
    a.and_reg(1, 0);
    a.mov_l_lit(1, 0x4000_00F0);
    a.or_reg(1, 0);
    a.mov_l_store_disp(0, 11, 6);

    // Save r15, r14..r8 into exc_p2[8..16], and pr, gbr, vbr, sr into exc_p2[16..20]
    a.mov_l_store_disp(15, 11, 8);
    a.mov_l_store_disp(14, 11, 9);
    a.mov_l_store_disp(13, 11, 10);
    a.mov_l_store_disp(12, 11, 11);
    a.mov_l_store_disp(11, 11, 12);
    a.mov_l_store_disp(10, 11, 13);
    a.mov_l_store_disp(9, 11, 14);
    a.mov_l_store_disp(8, 11, 15);
    // Use r1 = exc_p2 + 64 for [16..20]
    a.mov_reg(11, 1);
    a.add_imm(1, 64);
    a.sts_pr(0);
    a.mov_l_store_disp(0, 1, 0);
    a.stc_gbr(0);
    a.mov_l_store_disp(0, 1, 1);
    a.stc_vbr(0);
    a.mov_l_store_disp(0, 1, 2);
    a.stc_sr(0);
    a.mov_l_store_disp(0, 1, 3);
    a.flush_lits();

    // Compute code_entry in r7 = (r14 + OFF_CODE_BUF + 8) | (uncached ? 0x2000_0000 : 0)
    a.mov_l_lit(7, OFF_CODE_BUF + 8);
    a.add_reg(14, 7);
    a.mov_imm(0, EXEC_FLAG_UNCACHED as i8);
    a.tst_reg(8, 0);
    a.bt("exec_cached");
    a.mov_l_lit(0, 0x2000_0000);
    a.or_reg(0, 7);
    a.label("exec_cached");

    // Prepare call arguments: r4 = out_buf, r5 = out_len, r6 = scratch_buf, r7 = code_entry
    a.mov_l_lit(4, OFF_OUT_BUF);
    a.add_reg(14, 4);
    a.mov_reg(9, 5);
    a.mov_l_lit(6, OFF_SCRATCH_BUF);
    a.add_reg(14, 6);

    // If EXEC_FLAG_CATCH_EXC is set, install VBR = vbr_p2, GBR = exc_p2, SR = CLEAN_SR
    a.mov_imm(0, EXEC_FLAG_CATCH_EXC as i8);
    a.tst_reg(8, 0);
    a.bt("exec_call_now");
    a.mov_l_lit(2, OFF_VBR_BASE);
    a.add_reg(14, 2);
    a.mov_l_lit(0, 0x2000_0000);
    a.or_reg(0, 2); // r2 = vbr_p2
    a.mov_l_load_disp(11, 6, 3); // r3 = CLEAN_SR
    a.ldc_sr(3);
    a.ldc_vbr(2);
    a.ldc_gbr(11);

    a.label("exec_call_now");
    a.jsr(7);
    a.nop();

    // Normal return! Save r0 (snippet return value) in r2, locate exc_p2 via r11 (callee-saved)
    a.mov_reg(0, 2);
    a.mov_reg(11, 1);
    a.bra("exec_restore");
    a.nop();

    // Fault return via RTE! Only reachable when CATCH_EXC was active, so GBR == exc_p2!
    a.label("exec_fault_ret");
    a.stc_gbr(1); // r1 = exc_p2
    a.mov_imm(2, 0);

    // Restore SP, r8..r14, pr, gbr, vbr, sr from exc_p2 (r1)
    a.label("exec_restore");
    a.mov_l_load_disp(1, 8, 15);
    a.mov_l_load_disp(1, 9, 14);
    a.mov_l_load_disp(1, 10, 13);
    a.mov_l_load_disp(1, 11, 12);
    a.mov_l_load_disp(1, 12, 11);
    a.mov_l_load_disp(1, 13, 10);
    a.mov_l_load_disp(1, 14, 9);
    a.mov_l_load_disp(1, 15, 8);
    a.mov_reg(1, 3);
    a.add_imm(3, 64);
    a.mov_l_load_disp(3, 0, 0);
    a.lds_pr(0);
    a.mov_l_load_disp(3, 1, 0);
    a.ldc_gbr(0);
    a.mov_l_load_disp(3, 2, 0);
    a.ldc_vbr(0);
    a.mov_l_load_disp(3, 3, 0);
    a.ldc_sr(0);
    a.flush_lits();

    // Check FAULT_FLAG = exc_p2[7] (r1 still = exc_p2, r2 = snippet return value)
    a.mov_l_load_disp(1, 7, 0);
    a.tst_reg(0, 0);
    a.bf("exec_send_fault");

    // Normal EXEC completion: send out_buf[0..out_len]
    a.mov_reg(2, 12); // preserve ret_val across draw_banner/put_disp
    a.mov_l_label(4, "banner_ready");
    a.mov_imm(5, 24);
    a.bsr("draw_banner");
    a.nop();
    a.bsr("sys_put_disp_dd");
    a.nop();

    a.mov_l_lit(1, OFF_OUT_LEN);
    a.add_reg(14, 1);
    a.mov_l_load(1, 7); // r7 = out_len
    a.mov_imm(4, STATUS_OK as i8);
    a.mov_imm(5, CMD_EXEC as i8);
    a.mov_reg(12, 6); // ret_val
    a.bsr("send_resp");
    a.nop();
    a.bra("rpc_sync");
    a.nop();

    // Fault caught during EXEC: copy exc_p2[0..5] (20 bytes) to out_buf[0..20] and send STATUS_EXEC_EXCEPTION
    a.label("exec_send_fault");
    a.mov_l_lit(3, OFF_OUT_BUF);
    a.add_reg(14, 3);
    for i in 0..5u16 {
        a.mov_l_load_disp(1, i, 0);
        a.mov_l_store_disp(0, 3, i);
    }
    a.mov_l_load_disp(1, 0, 12); // r12 = EXPEVT
    a.mov_l_label(4, "banner_fault");
    a.mov_imm(5, 24);
    a.bsr("draw_banner");
    a.nop();
    a.bsr("sys_put_disp_dd");
    a.nop();

    a.mov_imm(4, STATUS_EXEC_EXCEPTION as i8);
    a.mov_imm(5, CMD_EXEC as i8);
    a.mov_reg(12, 6); // ret_val = EXPEVT
    a.mov_imm(7, 20); // 5 u32 words: EXPEVT, TEA, SPC, SSR, TRA
    a.bsr("send_resp");
    a.nop();
    a.bra("rpc_sync");
    a.nop();
    a.flush_lits();

    // ---- Clean Exit ----
    a.label("rpc_close_and_exit");
    a.mov_imm(4, 1);
    a.bsr("sys_comm_close");
    a.nop();

    a.label("rpc_exit");
    a.mov_l_lit(0, FRAME_SIZE);
    a.add_reg(0, 15);
    for r in (8..=14).rev() {
        a.mov_l_load_postinc(15, r);
    }
    a.lds_l_pr_pop(15);
    a.rts();
    a.nop();
    a.flush_lits();

    // ---- Helper: send_resp(r4=status, r5=cmd, r6=ret_val, r7=payload_len) ----
    // Sends 16-byte response header from r14+OFF_RESP_HDR, then payload_len bytes from r14+OFF_OUT_BUF.
    a.label("send_resp");
    a.sts_l_pr_push(15);
    a.mov_l_push(7, 15);
    a.mov_l_lit(1, OFF_RESP_HDR);
    a.add_reg(14, 1);
    a.mov_l_lit(0, u32::from_be_bytes(RESP_MAGIC));
    a.mov_l_store_disp(0, 1, 0); // "SHOK"
    a.mov_reg(4, 0);
    a.mov_b_store_disp_r0(1, 4); // status
    a.mov_reg(5, 0);
    a.mov_b_store_disp_r0(1, 5); // cmd
    a.mov_imm(0, 0);
    a.mov_w_store_disp_r0(1, 3); // reserved u16 at offset +6 (disp=3*2)
    a.mov_l_store_disp(6, 1, 2); // ret_val at +8
    a.mov_l_store_disp(7, 1, 3); // payload_len at +12
    a.mov_reg(1, 4);
    a.mov_imm(5, 16);
    a.bsr("sys_comm_writen");
    a.nop();
    a.mov_l_load_postinc(15, 7);
    a.tst_reg(7, 7);
    a.bt("send_resp_done");
    a.mov_l_lit(4, OFF_OUT_BUF);
    a.add_reg(14, 4);
    a.mov_reg(7, 5);
    a.bsr("sys_comm_writen");
    a.nop();
    a.label("send_resp_done");
    a.lds_l_pr_pop(15);
    a.rts();
    a.nop();
    a.flush_lits();

    // ---- Helper: draw_banner(r4=src_128B, r5=y_row) ----
    a.label("draw_banner");
    a.sts_l_pr_push(15);
    a.mov_l_push(4, 15);
    a.mov_l_push(5, 15);
    a.bsr("sys_get_vram");
    a.nop();
    a.mov_l_load_postinc(15, 5);
    a.mov_l_load_postinc(15, 4);
    // dst = vram + y_row * 16
    a.shll2(5);
    a.shll2(5);
    a.add_reg(5, 0); // r0 = dst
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
    a.flush_lits();

    // ---- Casio OS Syscall Trampolines (OS 02.09.0000 verified) ----
    a.flush_lits_raw();
    for &(label, syscall_id) in &[
        ("sys_put_disp_dd", 0x0028u32),
        ("sys_get_vram", 0x0135),
        ("sys_all_clr_vram", 0x0143),
        ("sys_comm_open", 0x028D),
        ("sys_comm_close", 0x028E),
        ("sys_comm_read1", 0x0290),
        ("sys_comm_readn", 0x0292),
        ("sys_comm_writen", 0x0293),
    ] {
        a.label(label);
        a.mov_l_lit(2, 0x8001_0070);
        a.mov_l_lit(0, syscall_id);
        a.jmp(2);
        a.nop();
        a.flush_lits_raw();
    }

    // ---- Static data blobs (exception handler + pre-rendered LCD status banners) ----
    a.label("exc_handler_blob");
    a.emit_bytes_aligned(&exc_handler_bytes);

    a.label("banner_title");
    a.emit_bytes_aligned(&render_strip("SH7305 USB RPC V1", true));
    a.label("banner_wait");
    a.emit_bytes_aligned(&render_strip("WAIT USB...", false));
    a.label("banner_ready");
    a.emit_bytes_aligned(&render_strip("READY (USB)", false));
    a.label("banner_exec");
    a.emit_bytes_aligned(&render_strip("EXECUTING...", false));
    a.label("banner_fault");
    a.emit_bytes_aligned(&render_strip("FAULT CAUGHT", false));
    a.label("banner_hint");
    a.emit_bytes_aligned(&render_strip("AC/ON = EXIT", false));

    let code = a.finish(G1A_CODE_VADDR);
    assert!(
        0x200 + code.len() <= 0x1000,
        "RPC.g1a exceeded 1x 4 KiB page ({} bytes); update page pre-touch loop",
        0x200 + code.len()
    );

    // Crisp 30x18 icon (bordered "R" box)
    let icon: [u32; 18] = std::array::from_fn(|row| match row {
        0 | 17 => 0xFFFF_FFFC,
        1 | 16 => 0x8000_0004,
        4 | 5 => 0x83FF_0004,
        6..=8 => 0x8303_0004,
        9 | 10 => 0x83FF_0004,
        11 => 0x8330_0004,
        12 => 0x8318_0004,
        13 => 0x830C_0004,
        14 => 0x8306_0004,
        _ => 0x8000_0004,
    });
    pack_g1a(b"@RPC", &icon, &code)
}
