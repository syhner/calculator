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
pub(crate) const IMR_VALID_MASK: [u8; 13] = [
    0xFF, 0xFF, 0xFF, 0xFF, 0x70, 0xF7, 0xFF, 0xFF, 0xFF, 0xFF, 0x17, 0xFF, 0xFF,
];
/// Implemented external IRQ mask bits in `INTMSK00` (bits 7..4 = IRQ0..3).
pub(crate) const INTMSK00_VALID_MASK: u8 = 0xF0;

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

    /// Pure priority arbitration fold: selects the highest-priority unmasked interrupt
    /// strictly greater than `imask` (first candidate wins on equal priority).
    #[inline]
    fn arbitrate_irqs<I>(candidates: I, imask: u8) -> Option<PendingIrq>
    where
        I: IntoIterator<Item = (u32, u8, bool)>,
    {
        let mut best: Option<PendingIrq> = None;
        for (intevt, level, masked) in candidates {
            if masked {
                continue;
            }
            if level > imask && best.is_none_or(|b| level > b.level) {
                best = Some(PendingIrq { intevt, level });
            }
        }
        best
    }

    /// Returns the highest-priority unmasked pending interrupt strictly greater than `imask`.
    pub fn highest_pending(&self, imask: u8) -> Option<PendingIrq> {
        Self::arbitrate_irqs(
            self.pending
                .keys()
                .map(|&intevt| (intevt, self.priority_for(intevt), self.is_masked(intevt))),
            imask,
        )
    }

    /// Returns true if `intevt` is unmasked in INTC and has priority strictly greater than `imask`.
    pub fn can_wake(&self, intevt: u32, imask: u8) -> bool {
        !self.is_masked(intevt) && self.priority_for(intevt) > imask
    }

    /// Returns human-readable SH7305 interrupt source name for an `INTEVT` code.
    pub fn vector_name(intevt: u32) -> &'static str {
        match intevt {
            0x400 => "TMU0",
            0x420 => "TMU1",
            0x440 => "TMU2",
            0x600 => "IRQ0",
            0x620 => "IRQ1 (AC/ON)",
            0x640 => "IRQ2",
            0x660 => "IRQ3",
            0x800 => "DMAC0",
            0x820 => "DMAC1",
            0x840 => "DMAC2",
            0x860 => "DMAC3",
            0x900 => "ETMU3",
            0x9E0 => "ETMU0",
            0xA20 => "USB",
            0xA80 => "RTC_ATI",
            0xAA0 => "RTC_PRI",
            0xAC0 => "RTC_CUI",
            0xB80 => "DMAC4",
            0xBA0 => "DMAC5",
            0xBC0 => "DADERR",
            0xBE0 => "KEYSC",
            0xC00 => "SCIF0",
            0xC20 => "ETMU1",
            0xC40 => "ETMU2",
            0xD00 => "ETMU4",
            0xFA0 => "ETMU5",
            _ => "IRQ",
        }
    }

    /// Returns all currently pending interrupts as `(intevt, name, priority, masked)`.
    pub fn inspect_pending(&self) -> Vec<(u32, &'static str, u8, bool)> {
        self.pending
            .keys()
            .map(|&intevt| {
                (
                    intevt,
                    Self::vector_name(intevt),
                    self.priority_for(intevt),
                    self.is_masked(intevt),
                )
            })
            .collect()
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
        // IPRF = 0xA408_0014: KEYSC (bits 15..12), DMAC4..5/DADERR (11..8), USB (7..4)
        // IPRK = 0xA408_0028: RTC (bits 15..12)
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
            // DMAC0..5 transfer-end & DADERR interrupts (SH7305)
            0x800 | 0x820 | 0x840 | 0x860 => {
                ((self.ipr.get(&0xA408_0010).copied().unwrap_or(0) >> 12) & 0xF) as u8
            }
            0xB80 | 0xBA0 | 0xBC0 => {
                ((self.ipr.get(&0xA408_0014).copied().unwrap_or(0) >> 8) & 0xF) as u8
            }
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
            // DMAC0..5 & DADERR masks: IMR1 bits 0..3, IMR5 bits 4..6
            0x800 => (self.imr[1] & (1 << 0)) != 0,
            0x820 => (self.imr[1] & (1 << 1)) != 0,
            0x840 => (self.imr[1] & (1 << 2)) != 0,
            0x860 => (self.imr[1] & (1 << 3)) != 0,
            0xB80 => (self.imr[5] & (1 << 4)) != 0,
            0xBA0 => (self.imr[5] & (1 << 5)) != 0,
            0xBC0 => (self.imr[5] & (1 << 6)) != 0,
            // ETMU0..5 masks: IMR6.3, IMR5.1, IMR5.2, IMR2.0, IMR6.4, IMR8.1
            0x900 => (self.imr[2] & (1 << 0)) != 0,
            0x9E0 => (self.imr[6] & (1 << 3)) != 0,
            0xC20 => (self.imr[5] & (1 << 1)) != 0,
            0xC40 => (self.imr[5] & (1 << 2)) != 0,
            0xD00 => (self.imr[6] & (1 << 4)) != 0,
            0xFA0 => (self.imr[8] & (1 << 1)) != 0,
            // IMR5 (0xA408_0094): bit 0 = SCIF0, bit 7 = KEYSC
            0xC00 => (self.imr[5] & (1 << 0)) != 0,
            0xBE0 => (self.imr[5] & (1 << 7)) != 0,
            // IMR9 (0xA408_00A4): bit 1 = USB 2.0 Function (0xA20)
            0xA20 => (self.imr[9] & (1 << 1)) != 0,
            // IMR10 (0xA408_00A8): bit 2 = ATI (0xA80), bit 1 = PRI (0xAA0), bit 0 = CUI (0xAC0)
            0xA80 => (self.imr[10] & (1 << 2)) != 0,
            0xAA0 => (self.imr[10] & (1 << 1)) != 0,
            0xAC0 => (self.imr[10] & (1 << 0)) != 0,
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
                // INTREQ00: writing 0 clears bits (bits 7..4 = IRQ0..3)
                self.intreq00 &= value;
                if (self.intreq00 & 0x80) == 0 {
                    self.clear(0x600);
                }
                if (self.intreq00 & 0x40) == 0 {
                    self.clear(0x620);
                }
                if (self.intreq00 & 0x20) == 0 {
                    self.clear(0x640);
                }
                if (self.intreq00 & 0x10) == 0 {
                    self.clear(0x660);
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
        match addr {
            0xA414_0024 => (self.intreq00 as u16) << 8,
            0xA414_0044 => (self.intmsk00 as u16) << 8,
            0xA414_0064 => 0,
            0xA414_0000..=0xA414_00FF => {
                let word = self.ctrl.get(&(addr & !3)).copied().unwrap_or(0);
                if (addr & 2) == 0 {
                    (word >> 16) as u16
                } else {
                    word as u16
                }
            }
            _ => self.ipr.get(&addr).copied().unwrap_or(0),
        }
    }

    pub fn write16(&mut self, addr: u32, value: u16) {
        match addr {
            0xA414_0024 | 0xA414_0044 | 0xA414_0064 => {
                self.write8(addr, (value >> 8) as u8);
            }
            0xA414_0000..=0xA414_00FF => {
                let aligned = addr & !3;
                let entry = self.ctrl.entry(aligned).or_insert(0);
                if (addr & 2) == 0 {
                    *entry = (*entry & 0x0000_FFFF) | ((value as u32) << 16);
                } else {
                    *entry = (*entry & 0xFFFF_0000) | (value as u32);
                }
            }
            _ => {
                self.ipr.insert(addr, value);
            }
        }
    }

    pub fn read32(&self, addr: u32) -> u32 {
        match addr {
            0xA414_0024 => (self.intreq00 as u32) << 24,
            0xA414_0044 => (self.intmsk00 as u32) << 24,
            0xA414_0064 => 0,
            _ => self.ctrl.get(&addr).copied().unwrap_or(0),
        }
    }

    pub fn write32(&mut self, addr: u32, value: u32) {
        match addr {
            0xA414_0024 | 0xA414_0044 | 0xA414_0064 => {
                self.write8(addr, (value >> 24) as u8);
            }
            _ => {
                self.ctrl.insert(addr, value);
            }
        }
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

    #[test]
    fn etmu5_uses_imr8_bit1_and_iprl_high_nibble() {
        let mut intc = Intc::new();
        intc.write16(0xA408_002C, 0x7000); // IPRL ETMU5 = priority 7
        intc.raise(0xFA0);
        // Masked by default
        assert_eq!(intc.highest_pending(0), None);
        // Clearing IMR9 bit 0 must not unmask ETMU5
        intc.write8(0xA408_00E4, 0x01);
        assert_eq!(intc.highest_pending(0), None);
        // Unmask IMR8 bit 1 via IMCR8 (0xA408_00E0)
        intc.write8(0xA408_00E0, 0x02);
        assert_eq!(
            intc.highest_pending(0),
            Some(PendingIrq {
                intevt: 0xFA0,
                level: 7
            })
        );
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    fn verify_imr_writes_enforce_valid_masks_and_no_panic() {
        let mut intc = Intc::new();
        let addr: u32 = kani::any();
        let val: u8 = kani::any();

        intc.write8(addr, val);
        let _ = intc.read8(addr);

        for i in 0..13 {
            assert_eq!(intc.imr[i] & !IMR_VALID_MASK[i], 0);
        }
        assert_eq!(intc.intmsk00 & !INTMSK00_VALID_MASK, 0);
    }

    #[kani::proof]
    fn verify_imr_mask_set_clear_and_readback() {
        let mut intc = Intc::new();
        // Every implemented IMR bit starts masked (1) after reset.
        let known_irqs: [u32; 22] = [
            0x400, 0x420, 0x440, 0x600, 0x620, 0x640, 0x660, 0x800, 0x820, 0x840, 0x860, 0xB80,
            0xBA0, 0x900, 0x9E0, 0xC20, 0xC40, 0xD00, 0xFA0, 0xBE0, 0xA20, 0xA80,
        ];
        let idx: usize = kani::any();
        kani::assume(idx < known_irqs.len());
        assert!(intc.is_masked(known_irqs[idx]));

        // Clearing all IMR/INTMSK00 bits via IMCR/INTMSKCLR unmasks every known IRQ.
        for i in 0..13u32 {
            intc.write8(0xA408_00C0 + i * 4, 0xFF);
        }
        intc.write8(0xA414_0064, 0xFF);
        assert!(!intc.is_masked(known_irqs[idx]));

        // Setting all IMR/INTMSK00 bits back re-masks every known IRQ and keeps invalid bits 0.
        for i in 0..13u32 {
            intc.write8(0xA408_0080 + i * 4, 0xFF);
            assert_eq!(intc.read8(0xA408_0080 + i * 4), IMR_VALID_MASK[i as usize]);
        }
        intc.write8(0xA414_0044, 0xFF);
        assert_eq!(intc.read8(0xA414_0044), INTMSK00_VALID_MASK);
        assert!(intc.is_masked(known_irqs[idx]));
    }

    #[kani::proof]
    fn verify_intc_priority_arbitration_totality() {
        // Verify arbitration across 6 symbolic pending sources in ascending INTEVT order
        // (matching BTreeMap::keys() iteration order in highest_pending).
        let evts: [u32; 6] = [0x400, 0x420, 0x620, 0xA20, 0xA80, 0xBE0];
        let mut levels = [0u8; 6];
        let mut masked = [false; 6];
        let mut candidates = [(0u32, 0u8, false); 6];
        for i in 0..6 {
            let lvl: u8 = kani::any();
            kani::assume(lvl <= 15);
            let m: bool = kani::any();
            levels[i] = lvl;
            masked[i] = m;
            candidates[i] = (evts[i], lvl, m);
        }

        let imask: u8 = kani::any();
        kani::assume(imask <= 15);
        let got = Intc::arbitrate_irqs(candidates, imask);

        // IMASK == 15 masks every maskable interrupt (max priority is 15, requires strict >).
        if imask == 15 {
            assert!(got.is_none());
        }

        match got {
            Some(best) => {
                assert!(best.level > imask && best.level <= 15);
                let mut found = false;
                for i in 0..6 {
                    if evts[i] == best.intevt {
                        assert!(!masked[i]);
                        assert_eq!(levels[i], best.level);
                        found = true;
                    }
                    if !masked[i] {
                        assert!(best.level >= levels[i]);
                        // Deterministic tie-breaking: smallest INTEVT wins equal max priority.
                        if levels[i] == best.level {
                            assert!(best.intevt <= evts[i]);
                        }
                    }
                }
                assert!(found);
            }
            None => {
                for i in 0..6 {
                    if !masked[i] {
                        assert!(levels[i] <= imask);
                    }
                }
            }
        }
    }
}
