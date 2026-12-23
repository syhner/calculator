//! Clean-room SH-4A diagnostic test ROM assembled in Rust.
//!
//! Runs directly on the emulated SH-4A CPU (entry at `0xA000_0000`) and exercises:
//! - T6K11 LCD register/data writes (`0xB400_0000`, `0xB401_0000`)
//! - KEYSC matrix polling (`0xA44B_0000..0xA44B_000B`)
//! - RAM read/write (`0x8800_0000`)
//! - TMU0 down-counter (`0xA449_0000`)
//!
//! Displays a clean header, instructions, a live 10x7 key-matrix visualizer,
//! and an animated timer bar so the full emulator pipeline can be tested
//! without any proprietary ROM.

use std::collections::HashMap;

/// Minimal SH-4A two-pass assembler for building test ROMs in Rust.
struct Asm {
    code: Vec<u16>,
    labels: HashMap<&'static str, usize>,
    fixups: Vec<(usize, Fixup)>,
    literals: Vec<u32>,
    lit_fixups: Vec<(usize, usize)>,
}

enum Fixup {
    Branch8(&'static str),  // BT/BF/BT.S/BF.S
    Branch12(&'static str), // BRA/BSR
}

impl Asm {
    fn new() -> Self {
        Self {
            code: Vec::new(),
            labels: HashMap::new(),
            fixups: Vec::new(),
            literals: Vec::new(),
            lit_fixups: Vec::new(),
        }
    }

    fn label(&mut self, name: &'static str) {
        self.labels.insert(name, self.code.len() * 2);
    }

    fn emit(&mut self, op: u16) {
        self.code.push(op);
    }

    fn nop(&mut self) {
        self.emit(0x0009);
    }

    fn rts(&mut self) {
        self.emit(0x000B);
    }

    fn mov_imm(&mut self, rn: u16, imm: i8) {
        self.emit(0xE000 | (rn << 8) | (imm as u8 as u16));
    }

    fn mov_reg(&mut self, rm: u16, rn: u16) {
        self.emit(0x6003 | (rn << 8) | (rm << 4));
    }

    fn add_imm(&mut self, rn: u16, imm: i8) {
        self.emit(0x7000 | (rn << 8) | (imm as u8 as u16));
    }

    fn add_reg(&mut self, rm: u16, rn: u16) {
        self.emit(0x300C | (rn << 8) | (rm << 4));
    }

    fn or_reg(&mut self, rm: u16, rn: u16) {
        self.emit(0x200B | (rn << 8) | (rm << 4));
    }

    fn and_imm_r0(&mut self, imm: u8) {
        self.emit(0xC900 | (imm as u16));
    }

    fn or_imm_r0(&mut self, imm: u8) {
        self.emit(0xCB00 | (imm as u16));
    }

    fn tst_reg(&mut self, rm: u16, rn: u16) {
        self.emit(0x2008 | (rn << 8) | (rm << 4));
    }

    fn shlr(&mut self, rn: u16) {
        self.emit(0x4001 | (rn << 8));
    }

    fn shll(&mut self, rn: u16) {
        self.emit(0x4000 | (rn << 8));
    }

    fn dt(&mut self, rn: u16) {
        self.emit(0x4010 | (rn << 8));
    }

    fn mov_b_store(&mut self, rm: u16, rn: u16) {
        self.emit(0x2000 | (rn << 8) | (rm << 4));
    }

    fn mov_b_load_inc(&mut self, rm: u16, rn: u16) {
        self.emit(0x6004 | (rn << 8) | (rm << 4));
    }

    fn mov_w_load(&mut self, rm: u16, rn: u16) {
        self.emit(0x6001 | (rn << 8) | (rm << 4));
    }

    fn mov_l_load(&mut self, rm: u16, rn: u16) {
        self.emit(0x6002 | (rn << 8) | (rm << 4));
    }

    fn mov_l_store(&mut self, rm: u16, rn: u16) {
        self.emit(0x2002 | (rn << 8) | (rm << 4));
    }

    fn mov_l_lit(&mut self, rn: u16, val: u32) {
        let lit_idx = match self.literals.iter().position(|&v| v == val) {
            Some(i) => i,
            None => {
                self.literals.push(val);
                self.literals.len() - 1
            }
        };
        let pos = self.code.len();
        self.emit(0xD000 | (rn << 8));
        self.lit_fixups.push((pos, lit_idx));
    }

    fn bra(&mut self, target: &'static str) {
        let pos = self.code.len();
        self.emit(0xA000);
        self.fixups.push((pos, Fixup::Branch12(target)));
    }

    fn bsr(&mut self, target: &'static str) {
        let pos = self.code.len();
        self.emit(0xB000);
        self.fixups.push((pos, Fixup::Branch12(target)));
    }

    fn bt(&mut self, target: &'static str) {
        let pos = self.code.len();
        self.emit(0x8900);
        self.fixups.push((pos, Fixup::Branch8(target)));
    }

    fn bf(&mut self, target: &'static str) {
        let pos = self.code.len();
        self.emit(0x8B00);
        self.fixups.push((pos, Fixup::Branch8(target)));
    }

    fn finish(mut self, base_addr: u32, extra_data: &[u8]) -> (Vec<u8>, u32) {
        // Align literal pool to 4 bytes
        if !(self.code.len() * 2).is_multiple_of(4) {
            self.nop();
        }
        let lit_pool_off = self.code.len() * 2;

        // Resolve branch fixups
        for (pos, fix) in self.fixups {
            let pc = pos * 2;
            match fix {
                Fixup::Branch8(name) => {
                    let target = self.labels[name];
                    let disp = ((target as isize) - (pc as isize) - 4) / 2;
                    assert!((-128..=127).contains(&disp), "Branch8 out of range: {name}");
                    self.code[pos] |= (disp as i8 as u8) as u16;
                }
                Fixup::Branch12(name) => {
                    let target = self.labels[name];
                    let disp = ((target as isize) - (pc as isize) - 4) / 2;
                    assert!(
                        (-2048..=2047).contains(&disp),
                        "Branch12 out of range: {name}"
                    );
                    self.code[pos] |= (disp as u16) & 0x0FFF;
                }
            }
        }

        // Resolve literal pool fixups
        for (pos, lit_idx) in self.lit_fixups {
            let pc = pos * 2;
            let lit_off = lit_pool_off + lit_idx * 4;
            let disp = (lit_off - ((pc + 4) & !3)) / 4;
            assert!(disp <= 255, "Literal pool too far: {disp}");
            self.code[pos] |= disp as u16;
        }

        let mut out = Vec::with_capacity(lit_pool_off + self.literals.len() * 4 + extra_data.len());
        for op in self.code {
            out.extend_from_slice(&op.to_be_bytes());
        }
        for lit in self.literals {
            out.extend_from_slice(&lit.to_be_bytes());
        }
        let data_addr = base_addr + out.len() as u32;
        out.extend_from_slice(extra_data);
        (out, data_addr)
    }
}

/// 5x7 uppercase/digit/symbol bitmap font for rendering the static test screen banner.
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1E],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x13, 0x11, 0x11, 0x0E],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x0A, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '3' => [0x0E, 0x11, 0x01, 0x06, 0x01, 0x11, 0x0E],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        ':' => [0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x00],
        '/' => [0x01, 0x01, 0x02, 0x04, 0x08, 0x10, 0x10],
        _ => [0; 7],
    }
}

fn draw_text(fb: &mut [u8; 1024], x0: usize, y0: usize, text: &str, invert: bool) {
    for (ci, ch) in text.chars().enumerate() {
        let g = glyph_5x7(ch);
        let cx = x0 + ci * 6;
        for (dy, &row_bits) in g.iter().enumerate() {
            let y = y0 + dy;
            if y >= 64 {
                continue;
            }
            for dx in 0..5 {
                let x = cx + dx;
                if x >= 128 {
                    continue;
                }
                let on = ((row_bits >> (4 - dx)) & 1) != 0;
                let pix = if invert { !on } else { on };
                let idx = y * 16 + (x >> 3);
                let mask = 0x80 >> (x & 7);
                if pix {
                    fb[idx] |= mask;
                } else {
                    fb[idx] &= !mask;
                }
            }
        }
    }
}

fn build_splash_fb() -> [u8; 1024] {
    let mut fb = [0u8; 1024];
    // Top inverted title bar (rows 0..11)
    for y in 0..11 {
        for col in 0..16 {
            fb[y * 16 + col] = 0xFF;
        }
    }
    draw_text(&mut fb, 4, 2, "SH7305 TEST ROM", true);
    draw_text(&mut fb, 4, 13, "LOAD ROM OR ADD-INS", false);
    draw_text(&mut fb, 4, 23, "KEYS:", false);
    // Inverted pill prompt for quick-launching DOOM from the Test ROM screen (x=39..123, y=22..30)
    for y in 22..=30 {
        for x in 39..=123 {
            fb[y * 16 + (x >> 3)] |= 0x80 >> (x & 7);
        }
    }
    draw_text(&mut fb, 40, 23, "EXE: PLAY DOOM", true);
    draw_text(&mut fb, 4, 54, "TMU0:", false);
    // Border around key-matrix box (rows 33..49, cols 4..123)
    for x in 4..124 {
        fb[33 * 16 + (x >> 3)] |= 0x80 >> (x & 7);
        fb[49 * 16 + (x >> 3)] |= 0x80 >> (x & 7);
    }
    for y in 33..=49 {
        fb[y * 16] |= 0x08; // x = 4
        fb[y * 16 + 15] |= 0x10; // x = 123
    }
    fb
}

/// Builds a complete SH-4A test ROM image ready to load at physical `0x0000_0000`.
pub fn build_test_rom() -> Vec<u8> {
    let splash = build_splash_fb();

    // Reserve fixed splash offset at 0x0200 so our literal can point to 0xA000_0200 directly.
    const SPLASH_ADDR: u32 = 0xA000_0200;

    let mut a = Asm::new();

    // ---- Entry at 0xA000_0000 ----
    // Initialize LCD: R0 = 0x01 (display ON), R1 = 0x01 (X-inc)
    a.mov_l_lit(10, 0xB400_0000); // R10 = LCD select
    a.mov_l_lit(11, 0xB401_0000); // R11 = LCD data

    a.mov_imm(0, 0x00);
    a.mov_b_store(0, 10);
    a.mov_imm(0, 0x01);
    a.mov_b_store(0, 11);

    a.mov_imm(0, 0x01);
    a.mov_b_store(0, 10);
    a.mov_imm(0, 0x01);
    a.mov_b_store(0, 11);

    // Start TMU0 free-running counter (TCOR0 = 0xFFFF_FFFF, TCNT0 = 0xFFFF_FFFF, TSTR = 1)
    a.mov_l_lit(12, 0xA449_0000); // R12 = TMU base
    a.mov_imm(0, 0x01);
    a.mov_reg(12, 1);
    a.add_imm(1, 0x04);
    a.mov_b_store(0, 1); // TSTR = 1

    // Copy 1024-byte splash screen from SPLASH_ADDR to LCD rows 0..63
    a.mov_l_lit(4, SPLASH_ADDR); // R4 = src ptr
    a.mov_imm(5, 0); // R5 = row (0..63)

    a.label("splash_row");
    // Set row & col = 0
    a.mov_imm(0, 0x04);
    a.mov_b_store(0, 10);
    a.mov_reg(5, 0);
    a.or_imm_r0(0x80);
    a.mov_b_store(0, 11); // row
    a.mov_imm(0, 0x00);
    a.mov_b_store(0, 11); // col = 0
    // Select VRAM write (R7)
    a.mov_imm(0, 0x07);
    a.mov_b_store(0, 10);

    a.mov_imm(6, 16); // 16 bytes per row
    a.label("splash_col");
    a.mov_b_load_inc(4, 0);
    a.mov_b_store(0, 11);
    a.dt(6);
    a.bf("splash_col");

    a.add_imm(5, 1);
    a.mov_reg(5, 0);
    a.and_imm_r0(0x3F);
    a.mov_imm(1, 0x3F);
    a.tst_reg(1, 0);
    a.bf("splash_row");

    // ---- Main interactive loop ----
    // Reads KEYSC 6 words (0xA44B_0000..0xA44B_000A) and draws live key bits into rows 36..46,
    // and draws live TMU0 counter bits into rows 55..59!
    a.mov_l_lit(13, 0xA44B_0000); // R13 = KEYSC base
    a.mov_l_lit(14, 0x8800_0000); // R14 = RAM scratchpad

    a.label("main_loop");

    // Increment frame counter in RAM[0]
    a.mov_l_load(14, 0);
    a.add_imm(0, 1);
    a.mov_l_store(0, 14);

    // Draw rows 36..45 (each row shows one KEYSC byte expanded cleanly into columns 1..14)
    a.mov_imm(5, 0); // R5 = key row 0..9
    a.label("key_row_loop");
    // Read word = keysc[row >> 1]
    a.mov_reg(5, 1);
    a.shlr(1);
    a.shll(1); // word byte offset = (row & ~1)
    a.add_reg(13, 1);
    a.mov_w_load(1, 2); // R2 = 16-bit word
    // If row is odd, shift right 8 bits
    a.mov_reg(5, 0);
    a.and_imm_r0(0x01);
    a.tst_reg(0, 0);
    a.bt("key_even");
    a.shlr(2);
    a.shlr(2);
    a.shlr(2);
    a.shlr(2);
    a.shlr(2);
    a.shlr(2);
    a.shlr(2);
    a.shlr(2);
    a.label("key_even");
    // R2 low byte now has pressed bits (cols 0..6). Write to LCD row (36 + R5), col 2..9
    a.mov_imm(0, 0x04);
    a.mov_b_store(0, 10);
    a.mov_reg(5, 0);
    a.add_imm(0, 36);
    a.or_imm_r0(0x80);
    a.mov_b_store(0, 11);
    a.mov_imm(0, 2);
    a.mov_b_store(0, 11);
    a.mov_imm(0, 0x07);
    a.mov_b_store(0, 10);

    // Expand bits 0..7 into 8 bytes (0x7E if pressed, 0x00 if not)
    a.mov_imm(6, 8);
    a.label("key_bit_loop");
    a.mov_imm(3, 0x01);
    a.tst_reg(3, 2);
    a.bt("key_bit_zero");
    a.mov_imm(0, 0x7E);
    a.bra("key_bit_write");
    a.nop();
    a.label("key_bit_zero");
    a.mov_imm(0, 0x00);
    a.label("key_bit_write");
    a.mov_b_store(0, 11);
    a.shlr(2);
    a.dt(6);
    a.bf("key_bit_loop");

    a.add_imm(5, 1);
    a.mov_reg(5, 0);
    a.mov_imm(1, 10);
    a.add_imm(1, -10); // unused, compare via sub
    // Check R5 == 10
    a.mov_imm(1, 10);
    a.emit(0x3010); // CMP/EQ R1, R0
    a.bf("key_row_loop");

    // Draw animated TMU0 progress bar on rows 55..59, cols 5..14
    a.mov_reg(12, 1);
    a.add_imm(1, 0x0C); // TCNT0
    a.mov_l_load(1, 2); // R2 = current TCNT0
    a.bsr("draw_tmu_bar");
    a.nop();

    a.bra("main_loop");
    a.nop();

    // ---- Subroutine: draw_tmu_bar (R2 = counter value) ----
    a.label("draw_tmu_bar");
    // Use bits 19..12 of !TCNT0 as moving bar byte
    a.mov_reg(2, 3);
    a.shlr(3);
    a.shlr(3);
    a.shlr(3);
    a.shlr(3);
    a.shlr(3);
    a.shlr(3);
    a.shlr(3);
    a.shlr(3);
    a.shlr(3);
    a.shlr(3);
    a.shlr(3);
    a.shlr(3);
    a.mov_imm(5, 55);
    a.label("tmu_row");
    a.mov_imm(0, 0x04);
    a.mov_b_store(0, 10);
    a.mov_reg(5, 0);
    a.or_imm_r0(0x80);
    a.mov_b_store(0, 11);
    a.mov_imm(0, 5);
    a.mov_b_store(0, 11);
    a.mov_imm(0, 0x07);
    a.mov_b_store(0, 10);

    a.mov_imm(6, 10);
    a.mov_reg(3, 7);
    a.label("tmu_col");
    a.mov_reg(7, 0);
    a.or_reg(0, 0);
    a.mov_b_store(0, 11);
    a.add_imm(7, 0x1F);
    a.dt(6);
    a.bf("tmu_col");

    a.add_imm(5, 1);
    a.mov_reg(5, 0);
    a.mov_imm(1, 60);
    a.emit(0x3010); // CMP/EQ R1, R0
    a.bf("tmu_row");

    a.rts();
    a.nop();

    let (mut rom, _) = a.finish(0xA000_0000, &[]);
    assert!(
        rom.len() <= 0x0200,
        "test ROM code exceeded 0x0200 bytes: {}",
        rom.len()
    );
    rom.resize(0x0200, 0x00);
    rom.extend_from_slice(&splash);
    rom
}

#[cfg(test)]
mod tests {
    use crate::Machine;

    #[test]
    fn test_rom_renders_splash_and_tracks_keys() {
        let mut m = Machine::new();
        m.load_test_rom();
        // Test ROM executes uncached from P2 Flash (0xA000_0000) with real SH7305 wait states
        m.step_cycles(1_200_000);

        // Top banner pixel (0, 0) should be ON (inverted title bar)
        assert!(m.bus.lcd.pixel(0, 0));

        // Press F1 (row 9, col 6) and advance enough cycles for main_loop to refresh
        m.set_key(9, 6, true);
        m.step_cycles(600_000);

        // Row 36 + 9 = 45, col byte = 2 + 6 = 8 -> x = 8*8 + 1 = 65 should be lit (0x7E)
        assert!(m.bus.lcd.pixel(65, 45));

        // Release F1 and verify it clears
        m.set_key(9, 6, false);
        m.step_cycles(600_000);
        assert!(!m.bus.lcd.pixel(65, 45));
    }
}
