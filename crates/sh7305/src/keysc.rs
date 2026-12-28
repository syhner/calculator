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
    /// Control & status registers at `0xA44B_000C..0xA44B_001D`:
    /// `[0]=KIUCNTREG, [1]=KIAUTOFIXREG, [2]=KIUMODEREG, [3]=KIUSTATEREG,
    ///  [4]=KIUINTREG, [5]=KIUWSETREG, [6]=KIUINTERVALREG, [7]=KOUTPINSET, [8]=KINPINSET`.
    pub(crate) regs: [u16; 9],
    /// Pending interrupt flag when an enabled `KIUINTREG` status flag is set.
    pub(crate) irq_pending: bool,
    /// Cycle accumulator for periodic scan-complete events while keys are held.
    pub(crate) scan_acc: u32,
    /// Remaining cycles until a software-triggered single scan (`KIUMODEREG = 0x0800`) completes.
    pub(crate) manual_scan_rem: u32,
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
            regs: [0; 9],
            irq_pending: false,
            scan_acc: 0,
            manual_scan_rem: 0,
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

    /// Advances KEYSC scan timers.
    ///
    /// - Completes software-initiated polled scans (`KIUMODEREG = 0x0800`) by setting
    ///   `KIUINTREG` bit 1 (`0x02`) regardless of whether the interrupt enable bit (`0x0200`) is set.
    /// - Periodically raises scan-complete (`0x02`) while keys remain held so Casio OS
    ///   key-repeat and rollover scanning match SH7305 silicon.
    pub fn tick(&mut self, cpu_cycles: u32, cpu_hz: u32) {
        if self.manual_scan_rem > 0 {
            if cpu_cycles >= self.manual_scan_rem {
                self.manual_scan_rem = 0;
                self.regs[2] &= !0x0800; // Auto-clear KIUMODEREG forced-scan bit
                self.regs[4] |= 0x0002;
                self.update_irq();
            } else {
                self.manual_scan_rem -= cpu_cycles;
            }
        }

        if !self.any_key_pressed() {
            self.scan_acc = 0;
            return;
        }
        // Only run continuous hardware scanning when KIUCNTREG bit 15 (enable) is set
        if (self.regs[0] & 0x8000) == 0 {
            return;
        }
        // UNPINNED: ~20 ms nominal scan interval (scales dynamically with CPU clock)
        let interval_cycles = (cpu_hz / 50).max(1) as u64;
        let total = (self.scan_acc as u64) + (cpu_cycles as u64);
        if total >= interval_cycles {
            self.scan_acc = (total % interval_cycles) as u32;
            self.regs[4] |= 0x0002;
            self.update_irq();
        } else {
            self.scan_acc = total as u32;
        }
    }

    pub(crate) fn update_irq(&mut self) {
        let enable = (self.regs[4] >> 8) & 0x00FF;
        let flags = self.regs[4] & 0x00FF;
        self.irq_pending = (flags & enable) != 0;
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

    /// Exact number of CPU cycles until KEYSC can next assert an enabled interrupt during `tick`
    /// (`0` if one is already pending, `None` if no timed scan IRQ is scheduled).
    pub fn cycles_until_irq(&self, cpu_hz: u32) -> Option<u32> {
        if self.irq_pending {
            return Some(0);
        }
        // `tick` only ever sets status flag bit 1 (0x0002), gated by enable bit 9 (0x0200).
        if (self.regs[4] & 0x0200) == 0 {
            return None;
        }
        let mut best: Option<u32> = None;
        if self.manual_scan_rem > 0 {
            best = Some(self.manual_scan_rem);
        }
        if self.any_key_pressed() && (self.regs[0] & 0x8000) != 0 {
            let interval_cycles = (cpu_hz / 50).max(1);
            let rem = interval_cycles.saturating_sub(self.scan_acc).max(1);
            best = Some(best.map_or(rem, |b| b.min(rem)));
        }
        best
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
            // KIUSTATEREG (offset 0x12 -> regs[3]): read-only; returns 2 while manual scan active,
            // 1 (waiting/idle) when KEYSC enabled, 0 when disabled (matching SH7305 silicon).
            if offset == 0x12 {
                if self.manual_scan_rem > 0 {
                    2
                } else if (self.regs[0] & 0x8000) != 0 {
                    1
                } else {
                    0
                }
            } else {
                self.regs[idx - 6]
            }
        } else {
            0
        }
    }

    pub fn write16(&mut self, offset: u32, value: u16) {
        let idx = (offset >> 1) as usize;
        if idx >= 6 && idx - 6 < self.regs.len() {
            if offset == 0x12 {
                return; // KIUSTATEREG is read-only
            }
            if offset == 0x14 {
                // KIUINTREG: high byte = interrupt enable mask, low byte = write-1-to-clear status flags.
                let new_flags = (self.regs[4] & 0x00FF) & !(value & 0x00FF);
                self.regs[4] = (value & 0xFF00) | new_flags;
                self.update_irq();
            } else {
                // KIUMODEREG (offset 0x10): verified on SH7305 silicon — only bits 11:9 (0x0E00) are writable.
                let stored = if offset == 0x10 {
                    value & 0x0E00
                } else {
                    value
                };
                self.regs[idx - 6] = stored;
                // KIUMODEREG (offset 0x10): writing 0x0800 while KIUCNTREG.EN (bit 15) is set
                // initiates a forced key-matrix scan (polled via KIUINTREG bit 1 = 0x02).
                // UNPINNED: 512-cycle forced-scan duration is approximate, not silicon-measured.
                if offset == 0x10 && (stored & 0x0800) != 0 && (self.regs[0] & 0x8000) != 0 {
                    self.manual_scan_rem = 512;
                }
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
        match offset {
            // KIUINTREG high byte (interrupt enable mask): do NOT RMW through W1C low byte!
            0x14 => {
                self.regs[4] = (self.regs[4] & 0x00FF) | ((value as u16) << 8);
                self.update_irq();
            }
            // KIUINTREG low byte (W1C status flags): preserve enable mask in high byte.
            0x15 => {
                self.regs[4] &= !(value as u16);
                self.update_irq();
            }
            // KIUMODEREG low byte is read-only zero (only bits 11:9 are writable).
            0x11 => {}
            0x12 | 0x13 => {} // KIUSTATEREG is read-only
            _ => {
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

    #[test]
    fn manual_polled_scan_sets_status_bit_without_irq_enable() {
        let mut keysc = Keysc::new();
        // Enable KEYSC, disable all IRQ enables (high byte = 0), trigger forced scan (0x0800)
        keysc.write16(0x0C, 0x8000);
        keysc.write16(0x14, 0x00FF);
        keysc.write16(0x10, 0x0800);
        assert_eq!(keysc.read16(0x14) & 0x0002, 0);

        keysc.tick(1024, 29_491_200);
        // Scan-complete flag (bit 1) must be set for polling, without firing masked IRQ
        assert_eq!(keysc.read16(0x14) & 0x0002, 0x0002);
        assert!(!keysc.is_irq_pending());
        // Forced-scan bit (0x0800) auto-clears on completion
        assert_eq!(keysc.read16(0x10) & 0x0800, 0);

        // Byte write to KIUINTREG high byte (0x14) must NOT wipe pending W1C low-byte flags
        keysc.write8(0x14, 0x02);
        assert_eq!(keysc.read16(0x14), 0x0202);
        assert!(keysc.is_irq_pending());

        // KIUMODEREG (0x10) only exposes writable bits 11:9 (0x0E00); low byte is RAZ/WI
        keysc.write16(0x10, 0xF7FF);
        assert_eq!(keysc.read16(0x10), 0x0600);
        keysc.write8(0x11, 0xFF);
        assert_eq!(keysc.read16(0x10), 0x0600);

        // KIUSTATEREG (0x12) is read-only and reports 2 during active manual scan, 1 when idle
        keysc.write16(0x12, 0xFFFF);
        assert_eq!(keysc.read16(0x12), 1);
        keysc.write16(0x10, 0x0800);
        assert_eq!(keysc.read16(0x12), 2);
    }
}
