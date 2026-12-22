//! SH7305 Interrupt Controller (INTC).
//!
//! Tracks interrupt priority registers (`IPRA..IPRL` at `0xA408_0000` / `0xA414_0010`),
//! mask registers (`IMR0..IMR12` at `0xA408_0080`, `IMCR0..IMCR12` at `0xA408_00C0`),
//! and selects the highest-priority pending interrupt above the CPU's `SR.IMASK`.

use std::collections::BTreeMap;

/// Pending interrupt with its INTEVT vector code and priority level (1..=15).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingIrq {
    pub intevt: u32,
    pub level: u8,
}

#[derive(Clone)]
pub struct Intc {
    /// Interrupt Priority Registers indexed by register address (16-bit).
    pub(crate) ipr: BTreeMap<u32, u16>,
    /// Interrupt Mask Registers (`IMR0..IMR12`, bit = 1 means masked).
    pub(crate) imr: [u8; 13],
    /// External IRQ0..3 request (`0xA414_0024`) and mask (`0xA414_0044`/`0x64`) registers.
    pub(crate) intreq00: u8,
    pub(crate) intmsk00: u8,
    /// Misc control registers in `0xA414_0000..0xA414_00FF`.
    pub(crate) ctrl: BTreeMap<u32, u32>,
    /// Active pending interrupt sources: `intevt -> priority level`.
    pub(crate) pending: BTreeMap<u32, u8>,
}

impl Default for Intc {
    fn default() -> Self {
        Self::new()
    }
}

/// Implemented mask bitmasks for `IMR0..IMR12` on SH7305 (unimplemented bits read as 0).
const IMR_VALID_MASK: [u8; 13] = [
    0xFF, 0xFF, 0xFF, 0xFF, 0x70, 0xF7, 0xFF, 0xFF, 0xFF, 0xFF, 0x17, 0xFF, 0xFF,
];
/// Implemented external IRQ mask bits in `INTMSK00` (bits 7..4 = IRQ0..3).
const INTMSK00_VALID_MASK: u8 = 0xF0;

impl Intc {
    pub fn new() -> Self {
        Self {
            ipr: BTreeMap::new(),
            imr: IMR_VALID_MASK,
            intreq00: 0,
            intmsk00: INTMSK00_VALID_MASK,
            ctrl: BTreeMap::new(),
            pending: BTreeMap::new(),
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Raises an interrupt source with its INTEVT code.
    pub fn raise(&mut self, intevt: u32) {
        self.pending.insert(intevt, 1);
    }

    pub fn clear(&mut self, intevt: u32) {
        self.pending.remove(&intevt);
    }

    /// Returns the highest-priority unmasked pending interrupt strictly greater than `imask`.
    pub fn highest_pending(&self, imask: u8) -> Option<PendingIrq> {
        let mut best: Option<PendingIrq> = None;
        for &intevt in self.pending.keys() {
            if self.is_masked(intevt) {
                continue;
            }
            let level = self.priority_for(intevt);
            if level > imask && best.is_none_or(|b| level > b.level) {
                best = Some(PendingIrq { intevt, level });
            }
        }
        best
    }

    /// Signals external IRQ1 (bit 6 = 0x40 in INTREQ00, used by AC/ON wakeup).
    pub fn trigger_irq1(&mut self) {
        self.intreq00 |= 0x40;
        self.raise(0x620);
    }

    /// Maps key SH7305 INTEVT codes to their IPR priority nibble.
    fn priority_for(&self, intevt: u32) -> u8 {
        // SH7305 IPR addresses:
        // IPRA = 0xA408_0000: TMU0 (bits 15..12), TMU1 (11..8), TMU2 (7..4)
        // IPRF = 0xA408_0014: KEYSC (bits 15..12)
        // IPRK = 0xA408_0034: RTC (bits 15..12)
        // INTPRI00 = 0xA414_0010: IRQ0 (31..28), IRQ1 (27..24)
        match intevt {
            0x400 => ((self.ipr.get(&0xA408_0000).copied().unwrap_or(0) >> 12) & 0xF) as u8,
            0x420 => ((self.ipr.get(&0xA408_0000).copied().unwrap_or(0) >> 8) & 0xF) as u8,
            0x440 => ((self.ipr.get(&0xA408_0000).copied().unwrap_or(0) >> 4) & 0xF) as u8,
            0x600 => ((self.intpri00() >> 28) & 0xF) as u8,
            0x620 => {
                let p = ((self.intpri00() >> 24) & 0xF) as u8;
                if p == 0 { 15 } else { p }
            }
            0x640 => ((self.intpri00() >> 20) & 0xF) as u8,
            0x660 => ((self.intpri00() >> 16) & 0xF) as u8,
            // DMAC0..5 transfer-end interrupts (SH7305)
            0x800 | 0x820 | 0x840 | 0x860 => {
                ((self.ipr.get(&0xA408_0010).copied().unwrap_or(0) >> 12) & 0xF) as u8
            }
            0xB80 | 0xBA0 => ((self.ipr.get(&0xA408_0014).copied().unwrap_or(0) >> 8) & 0xF) as u8,
            // ETMU0..5 priorities (SH7305)
            0x900 => ((self.ipr.get(&0xA408_0010).copied().unwrap_or(0) >> 4) & 0xF) as u8,
            0x9E0 => ((self.ipr.get(&0xA408_0024).copied().unwrap_or(0) >> 12) & 0xF) as u8,
            0xC20 => ((self.ipr.get(&0xA408_0018).copied().unwrap_or(0) >> 8) & 0xF) as u8,
            0xC40 => ((self.ipr.get(&0xA408_0018).copied().unwrap_or(0) >> 4) & 0xF) as u8,
            0xD00 => ((self.ipr.get(&0xA408_0020).copied().unwrap_or(0) >> 12) & 0xF) as u8,
            0xFA0 => ((self.ipr.get(&0xA408_002C).copied().unwrap_or(0) >> 12) & 0xF) as u8,
            // KEYSC, USB, SCIF0, RTC
            0xBE0 => ((self.ipr.get(&0xA408_0014).copied().unwrap_or(0) >> 12) & 0xF) as u8,
            0xA20 => ((self.ipr.get(&0xA408_0014).copied().unwrap_or(0) >> 4) & 0xF) as u8,
            0xC00 => ((self.ipr.get(&0xA408_0018).copied().unwrap_or(0) >> 12) & 0xF) as u8,
            0xA80 | 0xAA0 | 0xAC0 => {
                // IPRK (0xA408_0028) bits 15..12 = RTC (ATI/PRI/CUI)
                ((self.ipr.get(&0xA408_0028).copied().unwrap_or(0) >> 12) & 0xF) as u8
            }
            _ => 0,
        }
    }

    fn intpri00(&self) -> u32 {
        self.ctrl.get(&0xA414_0010).copied().unwrap_or(0)
    }

    fn is_masked(&self, intevt: u32) -> bool {
        match intevt {
            // IMR4 (0xA408_0090): bit 4 = TMU0, bit 5 = TMU1, bit 6 = TMU2
            0x400 => (self.imr[4] & (1 << 4)) != 0,
            0x420 => (self.imr[4] & (1 << 5)) != 0,
            0x440 => (self.imr[4] & (1 << 6)) != 0,
            // INTMSK00 (0xA414_0044): bits 7..4 = IRQ0..3
            0x600 => (self.intmsk00 & 0x80) != 0,
            0x620 => (self.intmsk00 & 0x40) != 0,
            0x640 => (self.intmsk00 & 0x20) != 0,
            0x660 => (self.intmsk00 & 0x10) != 0,
            // DMAC0..5 masks: IMR1 bits 0..3, IMR5 bits 4..5
            0x800 => (self.imr[1] & (1 << 0)) != 0,
            0x820 => (self.imr[1] & (1 << 1)) != 0,
            0x840 => (self.imr[1] & (1 << 2)) != 0,
            0x860 => (self.imr[1] & (1 << 3)) != 0,
            0xB80 => (self.imr[5] & (1 << 4)) != 0,
            0xBA0 => (self.imr[5] & (1 << 5)) != 0,
            // ETMU0..5 masks: IMR6.3, IMR5.1, IMR5.2, IMR2.0, IMR6.4, IMR9.0
            0x900 => (self.imr[2] & (1 << 0)) != 0,
            0x9E0 => (self.imr[6] & (1 << 3)) != 0,
            0xC20 => (self.imr[5] & (1 << 1)) != 0,
            0xC40 => (self.imr[5] & (1 << 2)) != 0,
            0xD00 => (self.imr[6] & (1 << 4)) != 0,
            0xFA0 => (self.imr[9] & (1 << 0)) != 0,
            // IMR5 (0xA408_0094): bit 7 = KEYSC
            0xBE0 => (self.imr[5] & (1 << 7)) != 0,
            // IMR9 (0xA408_00A4): bit 1 = USB 2.0 Function (0xA20)
            0xA20 => (self.imr[9] & (1 << 1)) != 0,
            // IMR10 (0xA408_00A8): bit 0 = ATI (0xA80), bit 1 = PRI (0xAA0), bit 2 = CUI (0xAC0)
            0xA80 => (self.imr[10] & (1 << 0)) != 0,
            0xAA0 => (self.imr[10] & (1 << 1)) != 0,
            0xAC0 => (self.imr[10] & (1 << 2)) != 0,
            _ => false,
        }
    }

    pub fn read8(&self, addr: u32) -> u8 {
        match addr {
            0xA414_0024 => self.intreq00,
            0xA414_0044 => self.intmsk00,
            0xA408_0080..0xA408_00B4 if (addr & 3) == 0 => {
                let idx = ((addr - 0xA408_0080) >> 2) as usize;
                self.imr.get(idx).copied().unwrap_or(0)
            }
            _ => 0,
        }
    }

    pub fn write8(&mut self, addr: u32, value: u8) {
        match addr {
            0xA414_0024 => {
                // INTREQ00: writing 0 clears bits
                self.intreq00 &= value;
                if (self.intreq00 & 0x40) == 0 {
                    self.clear(0x620);
                }
            }
            0xA414_0044 => self.intmsk00 = (self.intmsk00 | value) & INTMSK00_VALID_MASK,
            0xA414_0064 => self.intmsk00 &= !value,
            // IMR0..12 (set mask bits)
            0xA408_0080..0xA408_00B4 if (addr & 3) == 0 => {
                let idx = ((addr - 0xA408_0080) >> 2) as usize;
                if idx < self.imr.len() {
                    self.imr[idx] = (self.imr[idx] | value) & IMR_VALID_MASK[idx];
                }
            }
            // IMCR0..12 (clear mask bits)
            0xA408_00C0..0xA408_00F4 if (addr & 3) == 0 => {
                let idx = ((addr - 0xA408_00C0) >> 2) as usize;
                if idx < self.imr.len() {
                    self.imr[idx] &= !value;
                }
            }
            _ => {}
        }
    }

    pub fn read16(&self, addr: u32) -> u16 {
        if (0xA414_0000..=0xA414_00FF).contains(&addr) {
            let word = self.ctrl.get(&(addr & !3)).copied().unwrap_or(0);
            return if (addr & 2) == 0 {
                (word >> 16) as u16
            } else {
                word as u16
            };
        }
        self.ipr.get(&addr).copied().unwrap_or(0)
    }

    pub fn write16(&mut self, addr: u32, value: u16) {
        if (0xA414_0000..=0xA414_00FF).contains(&addr) {
            let aligned = addr & !3;
            let entry = self.ctrl.entry(aligned).or_insert(0);
            if (addr & 2) == 0 {
                *entry = (*entry & 0x0000_FFFF) | ((value as u32) << 16);
            } else {
                *entry = (*entry & 0xFFFF_0000) | (value as u32);
            }
            return;
        }
        self.ipr.insert(addr, value);
    }

    pub fn read32(&self, addr: u32) -> u32 {
        self.ctrl.get(&addr).copied().unwrap_or(0)
    }

    pub fn write32(&mut self, addr: u32, value: u32) {
        self.ctrl.insert(addr, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn respects_dynamic_imr_and_irq1_masking() {
        let mut intc = Intc::new();
        intc.write16(0xA408_0014, 0xA000); // IPRF KEYSC = priority 10
        intc.raise(0xBE0);
        // Masked by default (IMR5 = 0xFF)
        assert_eq!(intc.highest_pending(0), None);
        // Unmask IMR5 bit 7 via IMCR5 (0xA408_00D4)
        intc.write8(0xA408_00D4, 0x80);
        assert_eq!(
            intc.highest_pending(0),
            Some(PendingIrq {
                intevt: 0xBE0,
                level: 10
            })
        );
        // Respects CPU SR.IMASK
        assert_eq!(intc.highest_pending(10), None);

        // External IRQ1 (AC/ON)
        intc.write8(0xA414_0064, 0x40); // unmask IRQ1
        intc.trigger_irq1();
        assert_eq!(
            intc.highest_pending(10),
            Some(PendingIrq {
                intevt: 0x620,
                level: 15
            })
        );
        intc.write8(0xA414_0024, 0x00); // clear INTREQ00
        assert_eq!(intc.highest_pending(10), None);
    }
}
