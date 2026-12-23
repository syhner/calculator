//! Toshiba T6K11 / ML9801 128x64 monochrome LCD controller.
//!
//! Mapped on SH7305 calculators at:
//! - `0xB400_0000`: Register Select (write) / Status (read)
//! - `0xB401_0000`: Register Data / VRAM Read-Write

pub const LCD_WIDTH: usize = 128;
pub const LCD_HEIGHT: usize = 64;
pub const LCD_VISIBLE_COLS: usize = LCD_WIDTH / 8; // 16 bytes per row
pub(crate) const LCD_RAM_COLS: usize = 20; // T6K11 internal RAM is 160x64 (20 bytes/row)

#[derive(Clone)]
pub struct Lcd {
    /// Internal display RAM: 64 rows x 20 column-bytes (16 visible columns = 128 px).
    /// Bit 7 is the leftmost pixel in each byte.
    pub(crate) ram: [u8; LCD_HEIGHT * LCD_RAM_COLS],
    /// Selected command register (written to 0xB400_0000).
    pub(crate) reg_sel: u8,
    /// Current row address (0..63).
    pub(crate) row: u8,
    /// Current column byte address (0..19).
    pub(crate) col: u8,
    /// Counter mode register (reg 0x01):
    /// - bit 0: 1 = increment, 0 = decrement
    /// - bit 1: 0 = column counter active, 1 = row counter active
    pub(crate) counter_mode: u8,
    /// Display ON flag (reg 0x00).
    pub(crate) display_on: bool,
    /// Start display line (Z-address scroll, 0..63).
    pub(crate) start_line: u8,
    /// Raw values written to registers 0..16 for readback/inspection.
    pub(crate) regs: [u8; 16],
    /// Contrast register value (0..63 typical).
    pub(crate) contrast: u8,
    /// Dirty flag set whenever display output changes.
    pub(crate) dirty: bool,
}

impl Default for Lcd {
    fn default() -> Self {
        Self::new()
    }
}

impl Lcd {
    pub fn new() -> Self {
        Self {
            ram: [0; LCD_HEIGHT * LCD_RAM_COLS],
            reg_sel: 0,
            row: 0,
            col: 0,
            counter_mode: 0x01, // increment column by default
            display_on: true,
            start_line: 0,
            regs: [0; 16],
            contrast: 39,
            dirty: true,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub fn write_select(&mut self, value: u8) {
        self.reg_sel = value & 0x0F;
    }

    pub fn read_status(&self) -> u8 {
        // Verified on real fx-9860GII PG2 silicon: status reads 0xFD when display ON (bit 5 = ON).
        if self.display_on { 0xFD } else { 0xDD }
    }

    pub fn write_data(&mut self, value: u8) {
        let sel = self.reg_sel as usize;
        if sel < self.regs.len() {
            self.regs[sel] = value;
        }

        match self.reg_sel {
            // R0: Display mode (bit 0 or bit 7 indicates ON on T6K11 / ML9801 variants)
            0x00 => {
                // T6K11 R0: bit 0 = DP (display ON/OFF), or non-zero mode setup
                self.display_on = (value & 0x01) != 0 || (value & 0x80) != 0;
                self.dirty = true;
            }
            // R1: Counter mode (bit 1: 0=col/Y-addr, 1=row/X-addr; bit 0: 1=inc, 0=dec)
            0x01 => {
                self.counter_mode = value;
            }
            // R2: Analog control / power
            0x02 => {}
            // R4: Set row / column address (verified against Casio OS PG2 ROM: uses 0x80..=0xFF for row)
            0x04 => {
                if (value & 0x80) != 0 {
                    self.row = value & 0x3F;
                } else {
                    self.col = (value & 0x1F).min((LCD_RAM_COLS - 1) as u8);
                }
            }
            // R5: Display start line (scroll): T6K11/PG2 uses 0xC0..=0xFF (0x00..=0x3F is non-scroll control)
            0x05 => {
                if (value & 0xC0) == 0xC0 {
                    self.start_line = value & 0x3F;
                    self.dirty = true;
                }
            }
            // R7: Write pixel byte to VRAM and advance counter.
            // Verified on real fx-9860GII PG2 silicon: only columns 0..16 are backed by VRAM;
            // columns 16..19 ignore writes and read back as 0x00 while still advancing the address counter.
            0x07 => {
                if (self.col as usize) < LCD_VISIBLE_COLS {
                    let idx = (self.row as usize) * LCD_RAM_COLS + (self.col as usize);
                    if self.ram[idx] != value {
                        self.ram[idx] = value;
                        self.dirty = true;
                    }
                }
                self.step_counter();
            }
            // R6 / R8: Contrast (T6K11 uses R6 0xA0..0xBF centered ~0xA7; ML9801 uses R8)
            0x06 | 0x08 => {
                self.contrast = value & 0x3F;
                self.dirty = true;
            }
            _ => {}
        }
    }

    pub fn read_data(&mut self) -> u8 {
        match self.reg_sel {
            0x07 => {
                let out = if (self.col as usize) < LCD_VISIBLE_COLS {
                    let idx = (self.row as usize) * LCD_RAM_COLS + (self.col as usize);
                    self.ram[idx]
                } else {
                    0
                };
                self.step_counter();
                out
            }
            // Verified on real fx-9860GII PG2 silicon: control registers R0..R6/R8 are write-only (read 0).
            _ => 0,
        }
    }

    fn step_counter(&mut self) {
        let inc = (self.counter_mode & 0x01) != 0;
        let row_axis = (self.counter_mode & 0x02) != 0;
        if row_axis {
            self.row = if inc {
                (self.row + 1) & 0x3F
            } else {
                self.row.wrapping_sub(1) & 0x3F
            };
        } else if inc {
            self.col = if (self.col as usize) + 1 >= LCD_RAM_COLS {
                0
            } else {
                self.col + 1
            };
        } else {
            self.col = if self.col == 0 {
                (LCD_RAM_COLS - 1) as u8
            } else {
                self.col - 1
            };
        }
    }

    pub fn is_on(&self) -> bool {
        self.display_on
    }

    pub fn regs(&self) -> &[u8; 16] {
        &self.regs
    }

    pub fn raw_ram_non_zero(&self) -> usize {
        self.ram.iter().filter(|&&b| b != 0).count()
    }

    pub fn contrast(&self) -> u8 {
        self.contrast
    }

    pub fn take_dirty(&mut self) -> bool {
        let d = self.dirty;
        self.dirty = false;
        d
    }

    /// Exports visible 128x64 monochrome framebuffer as 1024 packed bytes (MSB = leftmost pixel).
    pub fn copy_packed_framebuffer(&self, out: &mut [u8; LCD_HEIGHT * LCD_VISIBLE_COLS]) {
        if !self.display_on {
            out.fill(0);
            return;
        }
        for y in 0..LCD_HEIGHT {
            let src_row = (y + self.start_line as usize) & 0x3F;
            let src_off = src_row * LCD_RAM_COLS;
            let dst_off = y * LCD_VISIBLE_COLS;
            out[dst_off..dst_off + LCD_VISIBLE_COLS]
                .copy_from_slice(&self.ram[src_off..src_off + LCD_VISIBLE_COLS]);
        }
    }

    /// Writes a 1024-byte packed 128x64 monochrome framebuffer directly into LCD display RAM
    /// (used by HLE `Bdisp_PutDisp_DD` / `GetKey` flushes).
    pub fn blit_packed_framebuffer(&mut self, fb: &[u8; LCD_HEIGHT * LCD_VISIBLE_COLS]) {
        for y in 0..LCD_HEIGHT {
            let dst_off = y * LCD_RAM_COLS;
            let src_off = y * LCD_VISIBLE_COLS;
            self.ram[dst_off..dst_off + LCD_VISIBLE_COLS]
                .copy_from_slice(&fb[src_off..src_off + LCD_VISIBLE_COLS]);
        }
        self.display_on = true;
        self.start_line = 0;
        self.dirty = true;
    }

    /// Reads a single visible pixel (true = dark/on, false = light/off).
    pub fn pixel(&self, x: usize, y: usize) -> bool {
        if !self.display_on || x >= LCD_WIDTH || y >= LCD_HEIGHT {
            return false;
        }
        let src_row = (y + self.start_line as usize) & 0x3F;
        let byte = self.ram[src_row * LCD_RAM_COLS + (x >> 3)];
        (byte & (0x80 >> (x & 7))) != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_reads_pixels_with_auto_increment() {
        let mut lcd = Lcd::new();
        // Set row 3, col 2
        lcd.write_select(0x04);
        lcd.write_data(0x80 | 3);
        lcd.write_data(0x02);
        // Write 2 bytes of pixel data
        lcd.write_select(0x07);
        lcd.write_data(0b1010_0000);
        lcd.write_data(0b0000_0001);

        assert!(lcd.pixel(16, 3));
        assert!(!lcd.pixel(17, 3));
        assert!(lcd.pixel(18, 3));
        assert!(lcd.pixel(31, 3));

        // Direct readback (no dummy read) returns written bytes immediately
        lcd.write_select(0x04);
        lcd.write_data(0x80 | 3);
        lcd.write_data(0x02);
        lcd.write_select(0x07);
        assert_eq!(lcd.read_data(), 0b1010_0000);
        assert_eq!(lcd.read_data(), 0b0000_0001);

        // Status byte matches real fx-9860GII PG2 silicon (0xFD when ON, 0xDD when OFF)
        assert_eq!(lcd.read_status(), 0xFD);
        lcd.write_select(0x00);
        lcd.write_data(0x00);
        assert_eq!(lcd.read_status(), 0xDD);

        // Offscreen columns 16..19 ignore writes and read back as 0x00
        lcd.write_select(0x04);
        lcd.write_data(0x80 | 3);
        lcd.write_data(16);
        lcd.write_select(0x07);
        lcd.write_data(0xFF);
        lcd.write_select(0x04);
        lcd.write_data(0x80 | 3);
        lcd.write_data(16);
        lcd.write_select(0x07);
        assert_eq!(lcd.read_data(), 0x00);
        // Control registers R0..R6/R8 are write-only (read back as 0x00 on real silicon)
        lcd.write_select(0x01);
        assert_eq!(lcd.read_data(), 0x00);
    }
}
