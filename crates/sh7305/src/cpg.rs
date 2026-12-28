//! SH7305 Clock Pulse Generator (CPG) mapped at `0xA415_0000..0xA415_0064`.
//!
//! Derives live CPU (`Iphi`) and peripheral (`Pphi`) clock frequencies from the
//! hardware FLL/PLL/divider registers (`FLLFRQ`, `PLLCR`, `FRQCR`):
//!
//! - `0xA415_0000` `FRQCR`: bit 31 = `KICK`, bits 29..24 = `STC` (`×(STC+1)`),
//!   bits 23..20 = `IFC`, bits 15..12 = `SFC`, bits 11..8 = `BFC`, bits 3..0 = `PFC`.
//!   Each 4-bit divider code `d` selects division by `2^(d + 1)` (`0=/2, 1=/4, 2=/8, 3=/16, ...`).
//! - `0xA415_0020` `STBCR`: standby control
//! - `0xA415_0024` `PLLCR`: bit 14 = `PLLE`, bit 12 = `FLLE`
//! - `0xA415_0030` `MSTPCR0` / `0xA415_0038` `MSTPCR2`: module stop registers
//! - `0xA415_0050` `FLLFRQ`: bits 15..14 = `SELM` (`1` = `/2`), bits 10..0 = `FLF` (`32768 Hz * FLF`)
//! - `0xA415_0060` `LSTATS`: bit 0 = `0` when frequency change is complete
//!
//! Stock fx-9860GII (Power Graphic 2) defaults:
//! - `FLLFRQ = 0x0000_4384` -> `32,768 * 900 / 2 = 14.7456 MHz`
//! - `FRQCR  = 0x0F21_2213` -> `PLL = 14.7456 * 16 = 235.9296 MHz`,
//!   `Iphi = /8 = 29.4912 MHz`, `Pphi = /16 = 14.7456 MHz`.

use std::collections::BTreeMap;

/// 32.768 kHz RTC/FLL reference crystal frequency.
pub const CRYSTAL_HZ: u64 = 32_768;

/// Default fx-9860GII SH7305 stock CPU frequency: 29.4912 MHz.
pub const DEFAULT_CPU_HZ: u32 = 29_491_200;

/// Upper clamp bound for emulated CPU (`Iphi`) clock frequency (UNPINNED: safety clamp, not a hardware limit).
pub(crate) const MAX_CPU_HZ: u64 = 400_000_000;

/// Upper clamp bound for emulated peripheral (`Pphi`) clock frequency (UNPINNED: safety clamp, not a hardware limit).
pub(crate) const MAX_PPHI_HZ: u64 = 200_000_000;

#[derive(Clone)]
pub struct Cpg {
    pub(crate) frqcr: u32,
    pub(crate) pllcr: u32,
    pub(crate) fllfrq: u32,
    pub(crate) stbcr: u32,
    pub(crate) mstpcr0: u32,
    pub(crate) mstpcr2: u32,
    /// Additional CPG registers (`0xA415_0004..0xA415_005C` such as `FSICLKCR`, `DDCLKCR`, `USBCLKCR`, etc.).
    pub(crate) extra: BTreeMap<u32, u32>,
}

impl Default for Cpg {
    fn default() -> Self {
        Self::new()
    }
}

impl Cpg {
    pub fn new() -> Self {
        Self {
            // fx-9860GII SH7305 stock clock configuration (verified from real silicon probe):
            // FLL = 14.7456 MHz, PLL = x16 (235.9296 MHz), Iphi = /8 (29.4912 MHz), Pphi = /16 (14.7456 MHz)
            frqcr: 0x0F21_2213,
            pllcr: 0x0000_5000,
            fllfrq: 0x0000_4384,
            stbcr: 0,
            mstpcr0: 0,
            mstpcr2: 0,
            extra: BTreeMap::new(),
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    fn divider(code: u32) -> u64 {
        1u64 << ((code & 0x07) + 1)
    }

    /// Computes base oscillator/PLL output frequency in Hz before `IFC`/`PFC` dividers.
    fn pll_hz(&self) -> u64 {
        let flle = (self.pllcr & (1 << 12)) != 0;
        let plle = (self.pllcr & (1 << 14)) != 0;

        let fll_out = if flle {
            let flf = (self.fllfrq & 0x07FF) as u64;
            let selm = (self.fllfrq >> 14) & 3;
            let raw = CRYSTAL_HZ * flf.max(1);
            if selm == 1 { raw / 2 } else { raw }
        } else {
            14_745_600
        };

        if plle {
            let stc = ((self.frqcr >> 24) & 0x3F) as u64 + 1;
            fll_out.saturating_mul(stc)
        } else {
            fll_out
        }
    }

    /// Current CPU core clock (`Iphi`) in Hz.
    pub fn cpu_hz(&self) -> u32 {
        let ifc = (self.frqcr >> 20) & 0xF;
        let hz = self.pll_hz() / Self::divider(ifc);
        hz.clamp(CRYSTAL_HZ, MAX_CPU_HZ) as u32
    }

    /// Current peripheral clock (`Pphi`) in Hz.
    pub fn pphi_hz(&self) -> u32 {
        let pfc = self.frqcr & 0xF;
        let hz = self.pll_hz() / Self::divider(pfc);
        hz.clamp(CRYSTAL_HZ, MAX_PPHI_HZ) as u32
    }

    pub fn read32(&self, addr: u32) -> u32 {
        match addr {
            0xA415_0000 => self.frqcr,
            0xA415_0020 => self.stbcr,
            0xA415_0024 => self.pllcr,
            0xA415_0030 => self.mstpcr0,
            0xA415_0038 => self.mstpcr2,
            0xA415_0050 => self.fllfrq,
            0xA415_0060 => 0, // LSTATS: UNPINNED (instant lock; bit 0 = 0, transition delay not modelled)
            _ => self.extra.get(&addr).copied().unwrap_or(0),
        }
    }

    pub fn write32(&mut self, addr: u32, value: u32) {
        match addr {
            0xA415_0000 => {
                // Bit 31 (KICK) initiates frequency transition and auto-clears upon completion
                self.frqcr = value & !0x8000_0000;
            }
            0xA415_0020 => self.stbcr = value,
            0xA415_0024 => self.pllcr = value,
            0xA415_0030 => self.mstpcr0 = value,
            0xA415_0038 => self.mstpcr2 = value,
            0xA415_0050 => self.fllfrq = value,
            0xA415_0060 => {} // LSTATS is read-only status
            _ => {
                self.extra.insert(addr, value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_fx9860gii_clocks_compute_exact_frequencies() {
        let mut cpg = Cpg::new();
        assert_eq!(cpg.cpu_hz(), 29_491_200);
        assert_eq!(cpg.pphi_hz(), 14_745_600);

        // Casio OS writes FRQCR with KICK=1 (0x8F21_2213); KICK auto-clears and LSTATS reads 0
        cpg.write32(0xA415_0000, 0x8F21_2213);
        assert_eq!(cpg.read32(0xA415_0000), 0x0F21_2213);
        assert_eq!(cpg.read32(0xA415_0060) & 1, 0);
        assert_eq!(cpg.cpu_hz(), 29_491_200);
        assert_eq!(cpg.pphi_hz(), 14_745_600);

        // Doubling IFC divider from /8 (2) to /4 (1) yields 58.9824 MHz (Prizm / Ftune2 boost)
        cpg.write32(0xA415_0000, 0x8F1A_2213);
        assert_eq!(cpg.cpu_hz(), 58_982_400);
        assert_eq!(cpg.pphi_hz(), 14_745_600);
    }
}
