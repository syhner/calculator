//! PROBE.g1a assembly orchestration, shared frame layout, and Casio OS epilogue.

mod v1;
mod v2;
mod v3;

use crate::asm::Asm;
use crate::g1a::{G1A_CODE_VADDR, pack_g1a};

pub(crate) const PROBE_MAGIC_HI: u32 = 0x5348_3733; // "SH73"
pub(crate) const PROBE_MAGIC_LO: u32 = 0x3035_5052; // "05PR"
pub(crate) const PROBE_VERSION: u32 = 3;
pub(crate) const PROBE_BUF_SIZE: usize = 0x800; // 2048 bytes (512 u32 words)

// Stack frame layout (size = 0x1200, relative to r14 = sp):
//   0x000..0x7FF : 2048-byte PROBE.BIN output buffer (512 u32 words)
//   0x800..0x803 : GetKey out word
//   0x804..0x807 : Bfile size word (0x0000_0800)
//   0x808..0x827 : Scratchpad (32 bytes) for MAC/MOVUA/MOVLI/TAS/GBR tests
//   0x830..0x85F : UTF-16BE path "\\fls0\PROBE.BIN\0" (copied to RAM)
//   0x860..0x87F : Exception / IRQ output struct (32 bytes)
//   0x880..0x97F : DMA & Store Queue buffers (256 bytes; 64B-aligned dst + src)
//   0x980..0xA7F : P2 uncached Store Queue trampoline (256 bytes)
//   0xB00..0x11FF: Temporary P2 uncached VBR table (+0x100 exc, +0x400 TLB, +0x600 IRQ)
pub(super) const FRAME_SIZE: u32 = 0x1200;
pub(super) const OFF_KEY: u32 = 0x800;
pub(super) const OFF_SIZE: u32 = 0x804;
pub(super) const OFF_SCRATCH: u32 = 0x808;
pub(super) const OFF_PATH: u32 = 0x830;
pub(super) const OFF_EXC_OUT: u32 = 0x860;
pub(super) const OFF_DMA_BUF: u32 = 0x880;
pub(super) const OFF_SQ_TRAMP: u32 = 0x980;
pub(super) const OFF_VBR_BASE: u32 = 0xB00;

// ---- Single source of truth for probe field names & register list ----

#[derive(Clone, Copy)]
pub(super) enum RegWidth {
    U8,
    U16,
    U32,
}

pub(super) const REG_SNAPSHOT: &[(&str, u32, RegWidth)] = &[
    // CCN
    ("CCN_PVR", 0xFF00_0030, RegWidth::U32),
    ("CCN_PRR", 0xFF00_0044, RegWidth::U32),
    ("CCN_CCR", 0xFF00_001C, RegWidth::U32),
    ("CCN_MMUCR", 0xFF00_0010, RegWidth::U32),
    ("CCN_QACR0", 0xFF00_0038, RegWidth::U32),
    ("CCN_QACR1", 0xFF00_003C, RegWidth::U32),
    ("CCN_PASCR", 0xFF00_0070, RegWidth::U32),
    ("CCN_IRMCR", 0xFF00_0078, RegWidth::U32),
    // CPG
    ("CPG_FRQCR", 0xA415_0000, RegWidth::U32),
    ("CPG_FSICLKCR", 0xA415_0008, RegWidth::U32),
    ("CPG_DDCLKCR", 0xA415_0010, RegWidth::U32),
    ("CPG_USBCLKCR", 0xA415_0014, RegWidth::U32),
    ("CPG_STBCR", 0xA415_0020, RegWidth::U32),
    ("CPG_PLLCR", 0xA415_0024, RegWidth::U32),
    ("CPG_PLL2CR", 0xA415_0028, RegWidth::U32),
    ("CPG_MSTPCR0", 0xA415_0030, RegWidth::U32),
    ("CPG_MSTPCR2", 0xA415_0038, RegWidth::U32),
    ("CPG_FLLFRQ", 0xA415_0050, RegWidth::U32),
    ("CPG_LSTATS", 0xA415_0060, RegWidth::U32),
    // BSC
    ("BSC_CMNCR", 0xFEC1_0000, RegWidth::U32),
    ("BSC_CS0BCR", 0xFEC1_0004, RegWidth::U32),
    ("BSC_CS2BCR", 0xFEC1_0008, RegWidth::U32),
    ("BSC_CS4BCR", 0xFEC1_0010, RegWidth::U32),
    ("BSC_CS5ABCR", 0xFEC1_0014, RegWidth::U32),
    ("BSC_CS5BBCR", 0xFEC1_0018, RegWidth::U32),
    ("BSC_CS6ABCR", 0xFEC1_001C, RegWidth::U32),
    ("BSC_CS6BBCR", 0xFEC1_0020, RegWidth::U32),
    ("BSC_CS0WCR", 0xFEC1_0024, RegWidth::U32),
    ("BSC_CS2WCR", 0xFEC1_0028, RegWidth::U32),
    ("BSC_CS4WCR", 0xFEC1_0030, RegWidth::U32),
    ("BSC_CS5AWCR", 0xFEC1_0034, RegWidth::U32),
    ("BSC_CS5BWCR", 0xFEC1_0038, RegWidth::U32),
    ("BSC_CS6AWCR", 0xFEC1_003C, RegWidth::U32),
    ("BSC_CS6BWCR", 0xFEC1_0040, RegWidth::U32),
    ("BSC_SDCR", 0xFEC1_0044, RegWidth::U32),
    // INTC
    ("INTC_IPRA", 0xA408_0000, RegWidth::U16),
    ("INTC_IPRE", 0xA408_0010, RegWidth::U16),
    ("INTC_IPRF", 0xA408_0014, RegWidth::U16),
    ("INTC_IPRG", 0xA408_0018, RegWidth::U16),
    ("INTC_IPRJ", 0xA408_0024, RegWidth::U16),
    ("INTC_IPRK", 0xA408_0028, RegWidth::U16),
    ("INTC_IMR4", 0xA408_0090, RegWidth::U8),
    ("INTC_IMR5", 0xA408_0094, RegWidth::U8),
    ("INTC_IMR10", 0xA408_00A8, RegWidth::U8),
    ("INTC_INTPRI00", 0xA414_0010, RegWidth::U32),
    ("INTC_INTREQ00", 0xA414_0024, RegWidth::U8),
    ("INTC_INTMSK00", 0xA414_0044, RegWidth::U8),
    // KEYSC
    ("KEYSC_KIUCNTREG", 0xA44B_000C, RegWidth::U16),
    ("KEYSC_KIAUTOFIX", 0xA44B_000E, RegWidth::U16),
    ("KEYSC_KIUMODE", 0xA44B_0010, RegWidth::U16),
    ("KEYSC_KIUSTATE", 0xA44B_0012, RegWidth::U16),
    ("KEYSC_KIUINT", 0xA44B_0014, RegWidth::U16),
    ("KEYSC_KIUWSET", 0xA44B_0016, RegWidth::U16),
    ("KEYSC_KIUINTERVAL", 0xA44B_0018, RegWidth::U16),
    ("KEYSC_KOUTPIN", 0xA44B_001A, RegWidth::U16),
    ("KEYSC_KINPIN", 0xA44B_001C, RegWidth::U16),
    // GPIO / PFC
    ("GPIO_PORT_A", 0xA405_0120, RegWidth::U8),
    ("GPIO_PORT_M", 0xA405_0136, RegWidth::U8),
    ("GPIO_PORT_N", 0xA405_0138, RegWidth::U8),
    ("GPIO_PORT_P", 0xA405_013A, RegWidth::U8),
    ("GPIO_0162", 0xA405_0162, RegWidth::U8),
    ("GPIO_01C3", 0xA405_01C3, RegWidth::U8),
    ("GPIO_01C6", 0xA405_01C6, RegWidth::U8),
    ("GPIO_01FA", 0xA405_01FA, RegWidth::U8),
    // ADC / Battery
    ("ADC_0000", 0xA44A_0000, RegWidth::U16),
    ("ADC_0004", 0xA44A_0004, RegWidth::U16),
    ("ADC_0060", 0xA44A_0060, RegWidth::U16),
    ("ADC_0064", 0xA44A_0064, RegWidth::U32),
    ("ADC_0068", 0xA44A_0068, RegWidth::U32),
    ("ADC2_0080", 0xA461_0080, RegWidth::U16),
    ("ADC2_0088", 0xA461_0088, RegWidth::U16),
    // Timers, RTC, LCD status
    ("TMU_TSTR", 0xA449_0004, RegWidth::U8),
    ("TMU0_TCR", 0xA449_0010, RegWidth::U16),
    ("TMU1_TCR", 0xA449_001C, RegWidth::U16),
    ("TMU2_TCR", 0xA449_0028, RegWidth::U16),
    ("ETMU0_TSTR", 0xA44D_0030, RegWidth::U8),
    ("ETMU1_TSTR", 0xA44D_0050, RegWidth::U8),
    ("ETMU2_TSTR", 0xA44D_0070, RegWidth::U8),
    ("ETMU3_TSTR", 0xA44D_0090, RegWidth::U8),
    ("RTC_RCR1", 0xA413_FEDC, RegWidth::U8),
    ("RTC_RCR2", 0xA413_FEDE, RegWidth::U8),
    ("LCD_STATUS", 0xB400_0000, RegWidth::U8),
];

/// Records a field name and emits `mov.l reg, @r12; add #4, r12`.
pub(super) fn emit_record(a: &mut Asm, names: &mut Vec<String>, name: &str, src_reg: u16) {
    names.push(name.to_string());
    a.mov_l_store(src_reg, 12);
    a.add_imm(12, 4);
}

/// Helper: wait for `ticks` edges on R64CNT (r10 = 0xA413_FEC0; clobbers r0, r3, r6, r7).
pub(super) fn emit_wait_r64(a: &mut Asm, ticks: i8) {
    let l_edge = a.uid("r64_edge");
    let l_wait = a.uid("r64_wait");
    a.mov_b_load(10, 6);
    a.extu_b(6, 6);
    a.label(&l_edge);
    a.mov_b_load(10, 7);
    a.extu_b(7, 7);
    a.cmp_eq(6, 7);
    a.bt(&l_edge);
    a.mov_imm(3, ticks);
    a.label(&l_wait);
    a.mov_b_load(10, 0);
    a.extu_b(0, 0);
    a.sub_reg(7, 0);
    a.and_imm_r0(0x7F);
    a.cmp_hs(3, 0);
    a.bf(&l_wait);
}

/// Pre-touches all 4 KiB code pages of PROBE.g1a while Casio OS VBR is active
/// so every code page is resident in UTLB before any custom VBR is installed.
pub(super) fn emit_pretouch_code_pages(a: &mut Asm) {
    for &page in &[0x0030_0000u32, 0x0030_1000, 0x0030_2000] {
        a.mov_l_lit(0, page);
        a.mov_b_load(0, 1);
    }
}

/// Clears `exc_p2[0..5]` and sets `RESUME_PC = resume_lbl`.
pub(super) fn emit_exc_prep(a: &mut Asm, resume_lbl: &str) {
    a.mov_imm(0, 0);
    for i in 0..5u16 {
        a.mov_l_store_disp(0, 9, i);
    }
    a.mov_l_store_disp(0, 9, 6);
    a.mov_l_label(0, resume_lbl);
    a.mov_l_store_disp(0, 9, 5); // RESUME_PC
}

/// Builds `(g1a_bytes, field_names)` for `PROBE.g1a`.
pub(crate) fn build_probe_g1a() -> (Vec<u8>, Vec<String>) {
    let mut a = Asm::new_auto_flush();
    let mut names: Vec<String> = Vec::new();

    // ---- Entry at 0x0030_0200 ----
    a.sts_l_pr_push(15);
    for r in 8..=14 {
        a.mov_l_push(r, 15);
    }
    a.mov_l_lit(0, FRAME_SIZE);
    a.sub_reg(0, 15);
    a.mov_reg(15, 14); // r14 = frame base
    a.mov_reg(14, 12); // r12 = output cursor inside PROBE.BIN buffer

    // Zero-fill the 2048-byte output buffer (512 u32 words)
    a.mov_reg(14, 1);
    a.mov_l_lit(2, (PROBE_BUF_SIZE / 4) as u32);
    a.mov_imm(0, 0);
    a.label("zero_buf");
    a.mov_l_store(0, 1);
    a.add_imm(1, 4);
    a.dt(2);
    a.bf("zero_buf");

    // Write-back and invalidate D-cache lines covering our P2 scratch/DMA/trampoline/VBR
    // stack region (0x800..FRAME_SIZE) so stale copy-back lines can never alias P2 writes.
    a.mov_l_lit(1, 0x800);
    a.add_reg(14, 1);
    a.mov_l_lit(2, (FRAME_SIZE - 0x800) / 32);
    a.label("ocbp_scratch");
    a.ocbp(1);
    a.add_imm(1, 32);
    a.dt(2);
    a.bf("ocbp_scratch");

    // Header: MAGIC_HI, MAGIC_LO, VERSION, COUNT (placeholder filled at end)
    a.mov_l_lit(0, PROBE_MAGIC_HI);
    emit_record(&mut a, &mut names, "MAGIC_HI", 0);
    a.mov_l_lit(0, PROBE_MAGIC_LO);
    emit_record(&mut a, &mut names, "MAGIC_LO", 0);
    a.mov_l_lit(0, PROBE_VERSION);
    emit_record(&mut a, &mut names, "VERSION", 0);
    a.mov_imm(0, 0);
    emit_record(&mut a, &mut names, "FIELD_COUNT", 0);

    v1::emit_sections(&mut a, &mut names);
    v2::emit_sections(&mut a, &mut names);
    v3::emit_sections(&mut a, &mut names);

    // Patch FIELD_COUNT at buffer[12..16]
    let total_fields = names.len() as u32;
    assert!(
        (total_fields as usize) * 4 <= PROBE_BUF_SIZE,
        "probe buffer overflow: {total_fields} words"
    );
    a.mov_reg(14, 1);
    a.add_imm(1, 12);
    a.mov_l_lit(0, total_fields);
    a.mov_l_store(0, 1);

    // ---- Section 6: Write \\fls0\PROBE.BIN (2048 bytes) via Bfile syscalls ----
    // Copy UTF-16BE path string from code/data pool into stack RAM at r14 + OFF_PATH
    let path_vaddr_placeholder = a.uid("path_data");
    a.mov_l_lit(1, OFF_PATH);
    a.add_reg(14, 1); // r1 = dst path in RAM
    // Load address of path_data via literal (computed after we know code size; simpler: use a small helper!)
    // Actually we can write the 17 UTF-16BE code units directly as 9 u32 words to RAM! Zero relocation!
    let path_str = "\\\\fls0\\PROBE.BIN";
    let mut path_u16: Vec<u16> = path_str.encode_utf16().collect();
    path_u16.push(0); // null terminator
    if !path_u16.len().is_multiple_of(2) {
        path_u16.push(0);
    }
    for &pair in path_u16.as_chunks::<2>().0 {
        let word = ((pair[0] as u32) << 16) | (pair[1] as u32);
        a.mov_l_lit(0, word);
        a.mov_l_store(0, 1);
        a.add_imm(1, 4);
    }
    let _ = path_vaddr_placeholder;

    // Store file size (PROBE_BUF_SIZE = 0x800) at r14 + OFF_SIZE
    a.mov_l_lit(6, OFF_SIZE);
    a.add_reg(14, 6);
    a.mov_l_lit(0, PROBE_BUF_SIZE as u32);
    a.mov_l_store(0, 6);

    // r11 = path ptr in RAM (r14 + OFF_PATH)
    a.mov_l_lit(11, OFF_PATH);
    a.add_reg(14, 11);

    // 1) Bfile_DeleteEntry(path) (ignore error if file doesn't exist)
    a.mov_reg(11, 4);
    a.bsr("sys_bfile_delete");
    a.nop();

    // 2) Bfile_CreateEntry(path, 1, &size)
    a.mov_reg(11, 4);
    a.mov_imm(5, 1);
    a.mov_l_lit(6, OFF_SIZE);
    a.add_reg(14, 6);
    a.bsr("sys_bfile_create");
    a.nop();
    a.mov_reg(0, 10);
    a.cmp_pz(10);
    a.bf("show_status");

    // 3) handle = Bfile_OpenFile(path, 2, 0)
    a.mov_reg(11, 4);
    a.mov_imm(5, 2);
    a.mov_imm(6, 0);
    a.bsr("sys_bfile_open");
    a.nop();
    a.mov_reg(0, 10);
    a.cmp_pz(10);
    a.bf("show_status");

    // 4) Bfile_WriteFile(handle, r14, PROBE_BUF_SIZE)
    a.mov_reg(10, 4);
    a.mov_reg(14, 5);
    a.mov_l_lit(6, PROBE_BUF_SIZE as u32);
    a.bsr("sys_bfile_write");
    a.nop();
    a.mov_reg(0, 9); // save write result

    // 5) Bfile_CloseFile(handle)
    a.mov_reg(10, 4);
    a.bsr("sys_bfile_close");
    a.nop();
    a.mov_reg(9, 10); // r10 = final status (>= 0 means OK)

    // ---- Section 7: Display simple visual status on VRAM and wait for key ----
    a.label("show_status");
    // GetVRAMAddress() -> r13
    a.bsr("sys_get_vram");
    a.nop();
    a.mov_reg(0, 13);

    // Clear 1024-byte VRAM using byte stores (GetVRAMAddress() can be unaligned!)
    a.mov_reg(13, 1);
    a.mov_l_lit(2, 1024);
    a.mov_imm(0, 0);
    a.label("clr_vram");
    a.mov_b_store(0, 1);
    a.add_imm(1, 1);
    a.dt(2);
    a.bf("clr_vram");

    // Draw horizontal banner: solid bar (0xFF) if r10 >= 0 (OK), striped (0xAA) if Bfile error!
    a.cmp_pz(10);
    a.bf("draw_err");
    a.mov_imm(0, -1); // 0xFF
    a.bra("draw_pattern");
    a.nop();
    a.label("draw_err");
    a.mov_imm(0, 0xAAu8 as i8);
    a.label("draw_pattern");
    a.mov_reg(13, 1);
    a.mov_l_lit(3, 20 * 16);
    a.add_reg(3, 1);
    a.mov_l_lit(2, 24 * 16); // 24 rows * 16 bytes/row
    a.label("draw_box");
    a.mov_b_store(0, 1);
    a.add_imm(1, 1);
    a.dt(2);
    a.bf("draw_box");

    // Wait for GetKey(&key) loop (GetKey automatically flushes VRAM to LCD and handles [MENU] exit!)
    a.label("wait_key");
    a.mov_l_lit(4, OFF_KEY);
    a.add_reg(14, 4);
    a.bsr("sys_get_key");
    a.nop();
    a.bra("wait_key");
    a.nop();

    // ---- Casio OS Syscall Trampolines (exact IDs verified from ROMDUMP.g1a) ----
    a.flush_lits_raw();
    for &(label, syscall_id) in &[
        ("sys_get_vram", 0x0135u32),
        ("sys_get_key", 0x090F),
        ("sys_bfile_open", 0x042C),
        ("sys_bfile_close", 0x042D),
        ("sys_bfile_create", 0x0434),
        ("sys_bfile_write", 0x0435),
        ("sys_bfile_delete", 0x0439),
    ] {
        a.label(label);
        a.mov_l_lit(2, 0x8001_0070);
        a.mov_l_lit(0, syscall_id);
        a.jmp(2);
        a.nop();
        a.flush_lits_raw();
    }

    let code = a.finish(G1A_CODE_VADDR);

    // Simple crisp 30x18 icon (bordered "P" box)
    let icon: [u32; 18] = std::array::from_fn(|row| match row {
        0 | 17 => 0xFFFF_FFFC,
        1 | 16 => 0x8000_0004,
        4 | 5 => 0x83FF_0004,
        6..=8 => 0x8303_0004,
        9 | 10 => 0x83FF_0004,
        11..=14 => 0x8300_0004,
        _ => 0x8000_0004,
    });
    let g1a = pack_g1a(b"@PROBE", &icon, &code);
    (g1a, names)
}
