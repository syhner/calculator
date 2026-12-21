//! SH7305 KEYSC (Key Scan Interface) mapped at `0xA44B_0000`.
//!
//! Six 16-bit data registers (`KIUDATA0..5` at `0xA44B_0000..0xA44B_000B`)
//! expose the 10-row x 7-column physical key matrix:
//!
//! ```text
//! word = row >> 1               (0..5)
//! bit  = col + ((row & 1) << 3) (0..15)
//! ```
//!
//! Row/column coordinates match the standard fx-9860GII `Getkey` matrix:
//! - `row = keycode % 10` (0..9)
//! - `col = keycode / 10 - 1` (0..6)
//! - `AC/ON` sits at `(row = 0, col = 0)` (`KIUDATA0` bit 0).

#[derive(Clone)]
pub struct Keysc {
    /// 6 x 16-bit key matrix words (`KIUDATA0..5`).
    pub(crate) data: [u16; 6],
    /// Control & status registers at `0xA44B_000C..0xA44B_001B`.
    pub(crate) regs: [u16; 8],
    /// Pending interrupt flag when key state changes.
    pub(crate) irq_pending: bool,
    /// Cycle accumulator for periodic scan-complete interrupts while keys are held.
    pub(crate) scan_acc: u32,
}

impl Default for Keysc {
    fn default() -> Self {
        Self::new()
    }
}

impl Keysc {
    pub fn new() -> Self {
        Self {
            data: [0; 6],
            regs: [0; 8],
            irq_pending: false,
            scan_acc: 0,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Sets or clears a key at `(row, col)` where `row` in `0..=9`, `col` in `0..=6`.
    pub fn set_key(&mut self, row: u8, col: u8, pressed: bool) {
        if row > 9 || col > 7 {
            return;
        }
        let word = (row >> 1) as usize;
        let bit = col + ((row & 1) << 3);
        let mask = 1u16 << bit;
        let was_any = self.any_key_pressed();
        let prev = self.data[word];
        if pressed {
            self.data[word] |= mask;
        } else {
            self.data[word] &= !mask;
        }
        if self.data[word] != prev {
            let now_any = self.any_key_pressed();
            // KIUINTREG (offset 0x14 -> regs[4]): low byte status flags:
            //   bit 1 (0x02) = scan complete (while held / rollover)
            //   bit 3 (0x08) = first key down
            //   bit 6 (0x40) = all keys released
            if pressed {
                if !was_any {
                    self.regs[4] |= 0x0008;
                } else {
                    self.regs[4] |= 0x0002;
                }
            } else if !now_any {
                self.regs[4] |= 0x0040;
                self.scan_acc = 0;
            } else {
                self.regs[4] |= 0x0002;
            }
            self.update_irq();
        }
    }

    pub fn any_key_pressed(&self) -> bool {
        self.data.iter().any(|&w| w != 0)
    }

    /// Generates periodic ~20 ms scan-complete interrupts (`0x0002`) while any key is held
    /// so Casio OS key-repeat and rollover scanning work like real SH7305 silicon.
    pub fn tick(&mut self, cpu_cycles: u32) {
        const SCAN_INTERVAL_CYCLES: u32 = 1_180_000; // ~20 ms at 58.98 MHz
        if !self.any_key_pressed() {
            self.scan_acc = 0;
            return;
        }
        if (self.regs[4] & 0x0200) == 0 {
            return;
        }
        self.scan_acc = self.scan_acc.saturating_add(cpu_cycles);
        if self.scan_acc >= SCAN_INTERVAL_CYCLES {
            self.scan_acc -= SCAN_INTERVAL_CYCLES;
            self.regs[4] |= 0x0002;
            self.update_irq();
        }
    }

    fn update_irq(&mut self) {
        let enable = (self.regs[4] >> 8) & 0x00FF;
        let flags = self.regs[4] & 0x00FF;
        // If OS hasn't configured KIUINTREG enables yet (e.g. simple test ROM), default to any flag.
        self.irq_pending = if enable == 0 {
            flags != 0
        } else {
            (flags & enable) != 0
        };
    }

    pub fn is_key_pressed(&self, row: u8, col: u8) -> bool {
        if row > 9 || col > 7 {
            return false;
        }
        let word = (row >> 1) as usize;
        let bit = col + ((row & 1) << 3);
        (self.data[word] & (1u16 << bit)) != 0
    }

    pub fn clear_all(&mut self) {
        let had = self.any_key_pressed();
        self.data.fill(0);
        self.scan_acc = 0;
        if had {
            self.regs[4] |= 0x0040;
            self.update_irq();
        }
    }

    pub fn is_irq_pending(&self) -> bool {
        self.irq_pending
    }

    pub fn take_irq(&mut self) -> bool {
        let p = self.irq_pending;
        self.irq_pending = false;
        p
    }

    pub fn read16(&self, offset: u32) -> u16 {
        let idx = (offset >> 1) as usize;
        if idx < 6 {
            self.data[idx]
        } else if idx - 6 < self.regs.len() {
            // KIUSTATEREG (offset 0x12 -> idx 9 -> regs[3]): return ready/idle bits
            self.regs[idx - 6]
        } else {
            0
        }
    }

    pub fn write16(&mut self, offset: u32, value: u16) {
        let idx = (offset >> 1) as usize;
        if idx >= 6 && idx - 6 < self.regs.len() {
            if offset == 0x14 {
                // KIUINTREG: high byte = interrupt enable mask, low byte = write-1-to-clear status flags.
                let new_flags = (self.regs[4] & 0x00FF) & !(value & 0x00FF);
                self.regs[4] = (value & 0xFF00) | new_flags;
                self.update_irq();
            } else {
                self.regs[idx - 6] = value;
            }
        }
    }

    pub fn read8(&self, offset: u32) -> u8 {
        let word = self.read16(offset & !1);
        if (offset & 1) == 0 {
            (word >> 8) as u8
        } else {
            word as u8
        }
    }

    pub fn write8(&mut self, offset: u32, value: u8) {
        let aligned = offset & !1;
        let mut word = self.read16(aligned);
        if (offset & 1) == 0 {
            word = (word & 0x00FF) | ((value as u16) << 8);
        } else {
            word = (word & 0xFF00) | (value as u16);
        }
        self.write16(aligned, word);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_matrix_word_and_bit_layout() {
        let mut keysc = Keysc::new();
        // F1 = Getkey 79 -> row 9, col 6 -> word 4 (0xA44B_0008), bit 6 + 8 = 14
        keysc.set_key(9, 6, true);
        assert_eq!(keysc.read16(0x08), 1 << 14);
        assert!(keysc.is_key_pressed(9, 6));

        // AC/ON = row 0, col 0 -> word 0 (0xA44B_0000), bit 0
        keysc.set_key(0, 0, true);
        assert_eq!(keysc.read16(0x00), 1);

        keysc.set_key(9, 6, false);
        assert_eq!(keysc.read16(0x08), 0);
    }

    #[test]
    fn kiuintreg_write_one_to_clear_and_enable_mask() {
        let mut keysc = Keysc::new();
        // Enable key-down (bit 3) and key-up (bit 6)
        keysc.write16(0x14, 0x4800);
        assert!(!keysc.is_irq_pending());

        keysc.set_key(1, 2, true);
        assert!(keysc.is_irq_pending());
        assert_eq!(keysc.read16(0x14) & 0x00FF, 0x0008);

        // Write-1-to-clear bit 3 while switching enable mask to 0x76
        keysc.write16(0x14, 0x7608);
        assert_eq!(keysc.read16(0x14), 0x7600);
        assert!(!keysc.is_irq_pending());
    }
}
