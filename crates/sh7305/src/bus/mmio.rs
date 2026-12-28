//! SH7305 MMIO peripheral dispatch (`0xA4xx_xxxx`), DMAC (`0xFE00_8000`), ADC, and RWDT.

use crate::etmu::ETMU_INT_EVENTS;
use crate::tmu::TMU_INT_EVENTS;

use super::Bus;

impl Bus {
    /// Ticks the SH7305 RWDT (`0xA452_0000`) at 32.768 kHz `RCLK` divided by `RWTCSR.CKS[2:0]`.
    pub fn tick_wdt(&mut self, cpu_cycles: u32, cpu_hz: u32) {
        // RWTCSR bit 7 (TME = 0x80) enables counting.
        if (self.wdt_csr & 0x80) == 0 || cpu_hz == 0 {
            return;
        }
        const RCLK_HZ: u64 = 32_768;
        const DIVS: [u64; 8] = [1, 64, 128, 256, 512, 1024, 4096, 8192];
        let div = DIVS[(self.wdt_csr & 7) as usize];
        self.wdt_acc += (cpu_cycles as u64) * RCLK_HZ;
        let denom = (cpu_hz as u64) * div;
        let ticks = self.wdt_acc / denom;
        self.wdt_acc %= denom;
        if ticks > 0 {
            let sum = (self.wdt_cnt as u64) + ticks;
            if sum >= 256 {
                // Set IOVF (bit 4) in interval timer mode or WOVF (bit 5) in watchdog mode
                if (self.wdt_csr & 0x40) != 0 {
                    self.wdt_csr |= 0x20;
                } else {
                    self.wdt_csr |= 0x10;
                }
            }
            self.wdt_cnt = (sum & 0xFF) as u8;
        }
    }

    pub(super) fn read8_mmio(&mut self, addr: u32) -> u8 {
        self.flush_pending_peripherals();
        self.periph_sync_needed = true;
        match addr {
            // Unimplemented SH-3 PFC/port space (`0xA400_0000..=0xA400_01FF`): RAZ/WI on SH7305
            // (probed at `0xA400_0114` by `gint` / dual-target add-ins to distinguish SH3 vs SH4).
            0xA400_0000..=0xA400_01FF => 0,
            0xA405_0100..=0xA405_01FF => self.gpio.read8(addr),
            0xA415_0000..=0xA415_0064 => {
                let w = self.cpg.read32(addr & !3);
                let shift = (3 - (addr & 3)) * 8;
                (w >> shift) as u8
            }
            0xA441_0000..=0xA441_002F => {
                if (self.cpg.mstpcr0 & (1 << 7)) == 0 {
                    let v = self.scif.read8(addr - 0xA441_0000);
                    self.sync_scif_irq();
                    v
                } else {
                    0
                }
            }
            0xA449_0000..=0xA449_002F => self.tmu.read8(addr - 0xA449_0000),
            0xA44D_0030..=0xA44D_00EF => self.etmu.read8(addr),
            0xA44B_0000..=0xA44B_001F => self.keysc.read8(addr - 0xA44B_0000),
            0xA44C_0000..=0xA44C_002F => match addr - 0xA44C_0000 {
                0x00 => (self.pmu_ctrl0 >> 8) as u8,
                0x01 => self.pmu_ctrl0 as u8,
                0x04 => (self.pmu_ctrl4 >> 8) as u8,
                0x05 => self.pmu_ctrl4 as u8,
                0x06 => self.pmu_ctrl6,
                0x20 => self.pmu_mode,
                _ => 0,
            },
            0xA4CF_0000..=0xA4CF_00FF => {
                if (self.cpg.mstpcr2 & (1 << 17)) == 0 {
                    let w = self.sdhi_regs[((addr - 0xA4CF_0000) >> 1) as usize & 0x7F];
                    if (addr & 1) == 0 {
                        (w >> 8) as u8
                    } else {
                        w as u8
                    }
                } else {
                    0
                }
            }
            0xA4D8_0000..=0xA4D8_00FF => {
                let v = self.usb.read8(addr - 0xA4D8_0000);
                if self.usb.is_irq_pending() {
                    self.intc.raise(0xA20);
                } else {
                    self.intc.clear(0xA20);
                }
                v
            }
            // Verified live on physical SH7305 silicon: 0xA452_0000..0xA452_0007 (RWDT) always reads 0
            // across all MSTPCR0/MSTPCR2 states and widths (RAZ/WI on SH7305).
            0xA452_0000 | 0xA452_0004 => 0,
            0xA413_FEC0..=0xA413_FEE7 => self.rtc.read8(addr - 0xA413_FEC0),
            0xA408_0080..=0xA408_00FF | 0xA414_0024 | 0xA414_0044 | 0xA414_0064 => {
                self.intc.read8(addr)
            }
            _ => {
                let word = self.mmio_fallback.get(&(addr & !3)).copied().unwrap_or(0);
                let shift = (3 - (addr & 3)) * 8;
                let v = (word >> shift) as u8;
                if let Some(a) = &mut self.audit {
                    a.record_unhandled(false, 1, addr, v as u32);
                }
                self.log_mmio(false, 1, addr, v as u32);
                v
            }
        }
    }

    pub(super) fn read16_mmio(&mut self, addr: u32) -> u16 {
        self.flush_pending_peripherals();
        self.periph_sync_needed = true;
        match addr {
            0xA400_0000..=0xA400_01FF => 0,
            0xA405_0100..=0xA405_01FF => self.gpio.read16(addr),
            0xA415_0000..=0xA415_0064 => {
                let w = self.cpg.read32(addr & !3);
                if (addr & 2) == 0 {
                    (w >> 16) as u16
                } else {
                    w as u16
                }
            }
            0xA441_0000..=0xA441_002F => {
                if (self.cpg.mstpcr0 & (1 << 7)) == 0 {
                    self.scif.read16(addr - 0xA441_0000)
                } else {
                    0
                }
            }
            0xA449_0000..=0xA449_002F => self.tmu.read16(addr - 0xA449_0000),
            0xA44A_0000..=0xA44A_007F => self.cmt.read16(addr),
            0xA44B_0000..=0xA44B_001F => self.keysc.read16(addr - 0xA44B_0000),
            0xA44C_0000..=0xA44C_002F => match addr - 0xA44C_0000 {
                0x00 => self.pmu_ctrl0,
                0x04 => self.pmu_ctrl4,
                0x20 => (self.pmu_mode as u16) << 8,
                _ => 0,
            },
            0xA452_0000 | 0xA452_0004 => 0,
            0xA461_0080..=0xA461_009F => self.read16_adc(addr),
            0xA413_FEC0..=0xA413_FEE7 => self.rtc.read16(addr - 0xA413_FEC0),
            0xA4CB_0010..=0xA4CB_001F => self.bcd.read16(addr),
            0xA4CF_0000..=0xA4CF_00FF => {
                if (self.cpg.mstpcr2 & (1 << 17)) == 0 {
                    let off = (addr - 0xA4CF_0000) & 0xFE;
                    match off {
                        // SD_INFO2 (+0x1E): bit 13 (SCLKDIVEN) ready when idle
                        0x1E => self.sdhi_regs[(off >> 1) as usize] | 0x2000,
                        _ => self.sdhi_regs[(off >> 1) as usize],
                    }
                } else {
                    0
                }
            }
            0xA4D8_0000..=0xA4D8_00FF => {
                let v = self.usb.read16(addr - 0xA4D8_0000);
                if self.usb.is_irq_pending() {
                    self.intc.raise(0xA20);
                } else {
                    self.intc.clear(0xA20);
                }
                v
            }
            0xA408_0000..=0xA408_007F | 0xA414_0000..=0xA414_00FF => self.intc.read16(addr),
            _ => {
                let word = self.mmio_fallback.get(&(addr & !3)).copied().unwrap_or(0);
                let v = if (addr & 2) == 0 {
                    (word >> 16) as u16
                } else {
                    word as u16
                };
                if let Some(a) = &mut self.audit {
                    a.record_unhandled(false, 2, addr, v as u32);
                }
                self.log_mmio(false, 2, addr, v as u32);
                v
            }
        }
    }

    pub(super) fn read32_mmio(&mut self, addr: u32) -> u32 {
        self.flush_pending_peripherals();
        self.periph_sync_needed = true;
        match addr {
            0xA400_0000..=0xA400_01FF => 0,
            0xA405_0100..=0xA405_01FF => {
                let hi = self.gpio.read16(addr) as u32;
                let lo = self.gpio.read16(addr + 2) as u32;
                (hi << 16) | lo
            }
            0xA415_0000..=0xA415_0064 => self.cpg.read32(addr),
            0xA452_0000 | 0xA452_0004 => 0,
            0xA449_0000..=0xA449_002F => self.tmu.read32(addr - 0xA449_0000),
            0xA44A_0000..=0xA44A_007F => self.cmt.read32(addr),
            0xA44D_0030..=0xA44D_00EF => self.etmu.read32(addr),
            0xA4CB_0010..=0xA4CB_001F => self.bcd.read32(addr),
            0xA4CF_0000..=0xA4CF_00FF => {
                let hi = self.read16_mmio(addr) as u32;
                let lo = self.read16_mmio(addr + 2) as u32;
                (hi << 16) | lo
            }
            0xA4D8_0000..=0xA4D8_00FF => {
                let v = self.usb.read32(addr - 0xA4D8_0000);
                if self.usb.is_irq_pending() {
                    self.intc.raise(0xA20);
                } else {
                    self.intc.clear(0xA20);
                }
                v
            }
            0xA414_0000..=0xA414_00FF => self.intc.read32(addr),
            _ => {
                let v = self.mmio_fallback.get(&addr).copied().unwrap_or(0);
                if let Some(a) = &mut self.audit {
                    a.record_unhandled(false, 4, addr, v);
                }
                self.log_mmio(false, 4, addr, v);
                v
            }
        }
    }

    /// SH7305 ADC (`0xA461_0080..0xA461_009F`): `ADDRA..ADDRD` (+0x80..+0x86) and `ADCSR` (+0x88).
    /// UNPINNED: conversion completes immediately with synthetic full-battery reading (`0xFFC0`).
    fn read16_adc(&self, addr: u32) -> u16 {
        let aligned = addr & !3;
        let word = self.mmio_fallback.get(&aligned).copied().unwrap_or(0);
        if (addr & 2) == 0 {
            (word >> 16) as u16
        } else {
            word as u16
        }
    }

    fn write16_adc(&mut self, addr: u32, value: u16) {
        let mut v = value;
        // Starting conversion (ADST bit 13 = 0x2000) completes immediately:
        // populate selected channel ADDRA..ADDRD with healthy battery voltage, set ADF (bit 15), and clear ADST.
        if addr == 0xA461_0088 && (v & 0x2000) != 0 {
            let ch = (v & 0x0003) as u32;
            let data_addr = 0xA461_0080 + ch * 2;
            let data_word = self.mmio_fallback.entry(data_addr & !3).or_insert(0);
            if (data_addr & 2) == 0 {
                *data_word = (*data_word & 0x0000_FFFF) | (0xFFC0u32 << 16);
            } else {
                *data_word = (*data_word & 0xFFFF_0000) | 0xFFC0u32;
            }
            v = (v & !0x2000) | 0x8000;
        }
        let aligned = addr & !3;
        let entry = self.mmio_fallback.entry(aligned).or_insert(0);
        if (addr & 2) == 0 {
            *entry = (*entry & 0x0000_FFFF) | ((v as u32) << 16);
        } else {
            *entry = (*entry & 0xFFFF_0000) | (v as u32);
        }
    }

    #[inline]
    pub(super) fn dmac_ch_from_chcr(addr: u32) -> Option<u8> {
        match addr.wrapping_sub(0xFE00_8000) {
            0x2C => Some(0),
            0x3C => Some(1),
            0x4C => Some(2),
            0x5C => Some(3),
            0x7C => Some(4),
            0x8C => Some(5),
            _ => None,
        }
    }

    /// Handles 16-bit writes to `DMAOR` (`0xFE00_8060`): enforces read-before-clear on `AE` (bit 2),
    /// keeps `AE`/`NMIF` hardware-set-only, syncs `DADERR` (`0xBC0`), and triggers armed channels.
    pub(super) fn write16_dmaor(&mut self, value: u16) {
        let aligned = 0xFE00_8060u32;
        let prev = (self.mmio_fallback.get(&aligned).copied().unwrap_or(0) >> 16) as u16;
        let mut val = value;
        // Hardware-set-only AE (bit 2): cannot be set 0->1 by software; 1->0 requires prior AE read.
        if (prev & 0x0004) == 0 {
            val &= !0x0004;
        } else if (val & 0x0004) == 0 {
            if (self.dmac_te_read & 0x40) != 0 {
                self.dmac_te_read &= !0x40;
            } else {
                val |= 0x0004;
            }
        }
        // Hardware-set-only NMIF (bit 1): cannot be set 0->1 by software.
        if (prev & 0x0002) == 0 {
            val &= !0x0002;
        }
        let entry = self.mmio_fallback.entry(aligned).or_insert(0);
        *entry = (*entry & 0x0000_FFFF) | ((val as u32) << 16);
        if (val & 0x0004) != 0 {
            self.intc.raise(0xBC0);
        } else {
            self.intc.clear(0xBC0);
        }
        // Enabling DMAOR.DME (0xFE00_8060 bit 0) runs any already-armed DMAC channels
        if (val & 0x0007) == 0x0001 {
            for chcr_off in [0x2Cu32, 0x3C, 0x4C, 0x5C, 0x7C, 0x8C] {
                let chcr_addr = 0xFE00_8000 + chcr_off;
                if let Some(&chcr) = self.mmio_fallback.get(&chcr_addr)
                    && (chcr & 3) == 1
                {
                    self.write32_dmac(chcr_addr, chcr);
                }
            }
        }
    }

    /// SH7305 DMAC (`0xFE00_8000..0xFE00_80FF`): channels at +0x20, +0x30, +0x40, +0x50, +0x70, +0x80.
    /// Executes synchronous DMA copy when `CHCR.DE` (bit 0) is enabled and `TE` (bit 1) is clear.
    pub(super) fn write32_dmac(&mut self, addr: u32, mut value: u32) {
        if addr == 0xFE00_8060 {
            self.write16_dmaor((value >> 16) as u16);
            return;
        }
        let Some(ch) = Self::dmac_ch_from_chcr(addr) else {
            self.mmio_fallback.insert(addr, value);
            return;
        };
        // Verified live on physical SH7305 silicon: CHCR.TE (bit 1) is hardware-set-only and
        // can only be cleared by writing 0 AFTER reading TE == 1.
        let prev = self.mmio_fallback.get(&addr).copied().unwrap_or(0);
        if (prev & 2) == 0 {
            value &= !2;
        } else if (value & 2) == 0 {
            if (self.dmac_te_read & (1 << ch)) != 0 {
                self.dmac_te_read &= !(1 << ch);
            } else {
                value |= 2;
            }
        }
        self.mmio_fallback.insert(addr, value);
        let intevt = match ch {
            0 => 0x800u32,
            1 => 0x820,
            2 => 0x840,
            3 => 0x860,
            4 => 0xB80,
            _ => 0xBA0,
        };
        let de = (value & 1) != 0;
        let te = (value & 2) != 0;
        let ie = (value & 4) != 0;
        if te && ie {
            self.intc.raise(intevt);
        } else {
            self.intc.clear(intevt);
        }
        // Verified on real SH7305 silicon: DMAOR (0xFE00_8060, 16-bit) must have DME=1 and AE=NMIF=0.
        let dmaor = (self.mmio_fallback.get(&0xFE00_8060).copied().unwrap_or(0) >> 16) as u16;
        if !de || te || (dmaor & 0x0007) != 0x0001 {
            return;
        }
        let base = addr - 0x0C;
        let mut sar = self.mmio_fallback.get(&base).copied().unwrap_or(0);
        let mut dar = self.mmio_fallback.get(&(base + 4)).copied().unwrap_or(0);
        let count = self.mmio_fallback.get(&(base + 8)).copied().unwrap_or(0) & 0x00FF_FFFF;

        // TS bits: (bit 20 << 2) | bits 4..3 -> 0=1B, 1=2B, 2=4B, 3=16B, 4=32B, 7=8B
        let ts = (((value >> 20) & 1) << 2) | ((value >> 3) & 3);
        let unit: u32 = match ts {
            0 => 1,
            1 => 2,
            2 => 4,
            3 => 16,
            4 => 32,
            7 => 8,
            _ => 1,
        };
        let sm = (value >> 12) & 3; // 1=inc, 2=dec, 0=fixed
        let dm = (value >> 14) & 3; // 1=inc, 2=dec, 0=fixed
        // Verified live on SH7305 silicon (`probe silicon-mbt` + `fuzz dmac`):
        // - TS=4 (32B burst): decrement mode (SM/DM == 2) leaves SAR/DAR fixed (no AE).
        // - TS=3 (16B burst): decrement mode steps by -4 per beat; any beat with misaligned
        //   SAR/DAR (bits 3..0 != 0) latches DMAOR.AE (bit 2) and skips that beat's transfer.
        let eff_sm = if ts == 4 && sm == 2 { 0 } else { sm };
        let eff_dm = if ts == 4 && dm == 2 { 0 } else { dm };
        let sm_dec_step = if ts == 3 { 4 } else { unit };
        let dm_dec_step = if ts == 3 { 4 } else { unit };

        let total_transfers = count.min(0x40000);
        if let Some(a) = &mut self.audit
            && a.dmac_ops.len() < 128
        {
            a.dmac_ops.push((addr, sar, dar, count, value));
        }
        for _ in 0..total_transfers {
            // Preserve P4 on-chip RAM addresses (XRAM/YRAM/ILRAM/RSRAM >= 0xE000_0000);
            // mask P1/P2/physical addresses into 29-bit physical space.
            let src_p = if sar >= 0xE000_0000 {
                sar
            } else {
                sar & 0x1FFF_FFFF
            };
            let dst_p = if dar >= 0xE000_0000 {
                dar
            } else {
                dar & 0x1FFF_FFFF
            };
            if ts == 3 && ((src_p & 0xF) != 0 || (dst_p & 0xF) != 0) {
                let dmaor_entry = self.mmio_fallback.entry(0xFE00_8060).or_insert(0);
                *dmaor_entry |= 0x0004 << 16;
                self.intc.raise(0xBC0);
            } else {
                match unit {
                    1 => {
                        let b = self.read8_phys(src_p);
                        self.write8_phys(dst_p, b);
                    }
                    2 => {
                        let w = self.read16_phys(src_p);
                        self.write16_phys(dst_p, w);
                    }
                    4 => {
                        let l = self.read32_phys(src_p);
                        self.write32_phys(dst_p, l);
                    }
                    _ => {
                        for k in (0..unit).step_by(4) {
                            let l = self.read32_phys(src_p.wrapping_add(k));
                            self.write32_phys(dst_p.wrapping_add(k), l);
                        }
                    }
                }
            }
            match eff_sm {
                1 => sar = sar.wrapping_add(unit),
                2 => sar = sar.wrapping_sub(sm_dec_step),
                _ => {}
            }
            match eff_dm {
                1 => dar = dar.wrapping_add(unit),
                2 => dar = dar.wrapping_sub(dm_dec_step),
                _ => {}
            }
        }

        self.mmio_fallback.insert(base, sar);
        self.mmio_fallback.insert(base + 4, dar);
        self.mmio_fallback.insert(base + 8, 0);
        // Set TE (bit 1) = Transfer End!
        self.mmio_fallback.insert(addr, value | 2);
        if ie {
            self.intc.raise(intevt);
        }
    }

    /// Synchronizes peripheral IRQ lines into `INTC` immediately on flag/enable writes.
    pub(crate) fn sync_tmu_irqs(&mut self) {
        for (ch, &intevt) in TMU_INT_EVENTS.iter().enumerate() {
            let tcr = self.tmu.channels[ch].tcr;
            if (tcr & (1 << 8)) != 0 && (tcr & (1 << 5)) != 0 {
                self.intc.raise(intevt);
            } else {
                self.intc.clear(intevt);
            }
        }
    }

    pub(crate) fn sync_etmu_irqs(&mut self) {
        for (ch, &intevt) in ETMU_INT_EVENTS.iter().enumerate() {
            if (self.etmu.channels[ch].tcr & 0x03) == 0x03 {
                self.intc.raise(intevt);
            } else {
                self.intc.clear(intevt);
            }
        }
    }

    pub(crate) fn sync_rtc_irqs(&mut self) {
        if self.rtc.is_alarm_irq_pending() {
            self.intc.raise(0xA80);
        } else {
            self.intc.clear(0xA80);
        }
        if self.rtc.is_periodic_irq_pending() {
            self.intc.raise(0xAA0);
        } else {
            self.intc.clear(0xAA0);
        }
        if self.rtc.is_carry_irq_pending() {
            self.intc.raise(0xAC0);
        } else {
            self.intc.clear(0xAC0);
        }
    }

    pub(crate) fn sync_keysc_irq(&mut self) {
        if self.keysc.is_irq_pending() {
            self.intc.raise(0xBE0);
        } else {
            self.intc.clear(0xBE0);
        }
    }

    pub(crate) fn sync_scif_irq(&mut self) {
        if (self.cpg.mstpcr0 & (1 << 7)) == 0 && self.scif.is_irq_pending() {
            self.intc.raise(0xC00);
        } else {
            self.intc.clear(0xC00);
        }
    }

    pub(super) fn write8_mmio(&mut self, addr: u32, value: u8) {
        self.flush_pending_peripherals();
        self.periph_sync_needed = true;
        match addr {
            0xA400_0000..=0xA400_01FF => {}
            0xA405_0100..=0xA405_01FF => self.gpio.write8(addr, value),
            0xA415_0000..=0xA415_0064 => {
                let aligned = addr & !3;
                let shift = (3 - (addr & 3)) * 8;
                let cur = self.cpg.read32(aligned);
                let next = (cur & !(0xFF << shift)) | ((value as u32) << shift);
                self.cpg.write32(aligned, next);
            }
            0xA441_0000..=0xA441_002F => {
                if (self.cpg.mstpcr0 & (1 << 7)) == 0 {
                    self.scif.write8(addr - 0xA441_0000, value);
                    self.sync_scif_irq();
                }
            }
            0xA449_0000..=0xA449_002F => self.tmu.write8(addr - 0xA449_0000, value),
            0xA44D_0030..=0xA44D_00EF => {
                self.etmu.write8(addr, value);
                self.sync_etmu_irqs();
            }
            0xA44B_0000..=0xA44B_001F => {
                self.keysc.write8(addr - 0xA44B_0000, value);
                self.sync_keysc_irq();
            }
            0xA44C_0000..=0xA44C_002F => match addr - 0xA44C_0000 {
                0x00 => self.pmu_ctrl0 = (self.pmu_ctrl0 & 0x00FF) | ((value as u16) << 8),
                0x01 => self.pmu_ctrl0 = (self.pmu_ctrl0 & 0xFF00) | (value as u16),
                0x04 => self.pmu_ctrl4 = (self.pmu_ctrl4 & 0x00FF) | ((value as u16) << 8),
                0x05 => self.pmu_ctrl4 = (self.pmu_ctrl4 & 0xFF00) | (value as u16),
                0x06 => self.pmu_ctrl6 = value,
                0x20 => self.pmu_mode = value,
                _ => {}
            },
            0xA4CF_0000..=0xA4CF_00FF => {
                if (self.cpg.mstpcr2 & (1 << 17)) == 0 {
                    let idx = ((addr - 0xA4CF_0000) >> 1) as usize & 0x7F;
                    if (addr & 1) == 0 {
                        self.sdhi_regs[idx] =
                            (self.sdhi_regs[idx] & 0x00FF) | ((value as u16) << 8);
                    } else {
                        self.sdhi_regs[idx] = (self.sdhi_regs[idx] & 0xFF00) | (value as u16);
                    }
                }
            }
            0xA4D8_0000..=0xA4D8_00FF => {
                self.usb.write8(addr - 0xA4D8_0000, value);
                if self.usb.is_irq_pending() {
                    self.intc.raise(0xA20);
                } else {
                    self.intc.clear(0xA20);
                }
            }
            0xA413_FEC0..=0xA413_FEE7 => {
                self.rtc.write8(addr - 0xA413_FEC0, value);
                self.sync_rtc_irqs();
            }
            0xA408_0080..=0xA408_00FF | 0xA414_0024 | 0xA414_0044 | 0xA414_0064 => {
                self.intc.write8(addr, value)
            }
            _ => {
                let aligned = addr & !3;
                let shift = (3 - (addr & 3)) * 8;
                let entry = self.mmio_fallback.entry(aligned).or_insert(0);
                *entry = (*entry & !(0xFF << shift)) | ((value as u32) << shift);
                if let Some(a) = &mut self.audit {
                    a.record_unhandled(true, 1, addr, value as u32);
                }
                self.log_mmio(true, 1, addr, value as u32);
            }
        }
    }

    pub(super) fn write16_mmio(&mut self, addr: u32, value: u16) {
        self.flush_pending_peripherals();
        self.periph_sync_needed = true;
        match addr {
            0xA400_0000..=0xA400_01FF => {}
            0xA405_0100..=0xA405_01FF => self.gpio.write16(addr, value),
            0xA415_0000..=0xA415_0064 => {
                let aligned = addr & !3;
                let cur = self.cpg.read32(aligned);
                let next = if (addr & 2) == 0 {
                    (cur & 0x0000_FFFF) | ((value as u32) << 16)
                } else {
                    (cur & 0xFFFF_0000) | (value as u32)
                };
                self.cpg.write32(aligned, next);
            }
            0xA441_0000..=0xA441_002F => {
                if (self.cpg.mstpcr0 & (1 << 7)) == 0 {
                    self.scif.write16(addr - 0xA441_0000, value);
                    self.sync_scif_irq();
                }
            }
            0xA449_0000..=0xA449_002F => {
                self.tmu.write16(addr - 0xA449_0000, value);
                self.sync_tmu_irqs();
            }
            0xA44A_0000..=0xA44A_007F => self.cmt.write16(addr, value),
            0xA44B_0000..=0xA44B_001F => {
                self.keysc.write16(addr - 0xA44B_0000, value);
                self.sync_keysc_irq();
            }
            0xA44C_0000..=0xA44C_002F => match addr - 0xA44C_0000 {
                0x00 => self.pmu_ctrl0 = value,
                0x04 => self.pmu_ctrl4 = value,
                0x06 => {}
                0x20 => self.pmu_mode = (value >> 8) as u8,
                _ => {}
            },
            0xA452_0000 => {
                // RWTCNT requires 0x5A password in upper byte
                if (value >> 8) == 0x5A {
                    self.wdt_cnt = (value & 0xFF) as u8;
                }
            }
            0xA452_0004 => {
                // RWTCSR requires 0xA5 password in upper byte
                if (value >> 8) == 0xA5 {
                    self.wdt_csr = (value & 0xFF) as u8;
                }
            }
            0xA461_0080..=0xA461_009F => self.write16_adc(addr, value),
            0xA413_FEC0..=0xA413_FEE7 => {
                self.rtc.write16(addr - 0xA413_FEC0, value);
                self.sync_rtc_irqs();
            }
            0xA4CB_0010..=0xA4CB_001F => self.bcd.write16(addr, value),
            0xA4CF_0000..=0xA4CF_00FF => {
                if (self.cpg.mstpcr2 & (1 << 17)) == 0 {
                    let off = (addr - 0xA4CF_0000) & 0xFE;
                    if off == 0xE0 && (value & 1) == 0 {
                        // SDHI SOFT_RST asserted (active-low)
                        self.sdhi_regs.fill(0);
                    } else {
                        self.sdhi_regs[(off >> 1) as usize] = value;
                    }
                }
            }
            0xA4D8_0000..=0xA4D8_00FF => {
                self.usb.write16(addr - 0xA4D8_0000, value);
                if self.usb.is_irq_pending() {
                    self.intc.raise(0xA20);
                } else {
                    self.intc.clear(0xA20);
                }
            }
            0xA408_0000..=0xA408_007F | 0xA414_0000..=0xA414_00FF => self.intc.write16(addr, value),
            _ => {
                let aligned = addr & !3;
                let entry = self.mmio_fallback.entry(aligned).or_insert(0);
                if (addr & 2) == 0 {
                    *entry = (*entry & 0x0000_FFFF) | ((value as u32) << 16);
                } else {
                    *entry = (*entry & 0xFFFF_0000) | (value as u32);
                }
                if let Some(a) = &mut self.audit {
                    a.record_unhandled(true, 2, addr, value as u32);
                }
                self.log_mmio(true, 2, addr, value as u32);
            }
        }
    }

    pub(super) fn write32_mmio(&mut self, addr: u32, value: u32) {
        self.flush_pending_peripherals();
        self.periph_sync_needed = true;
        match addr {
            0xA400_0000..=0xA400_01FF => {}
            0xA405_0100..=0xA405_01FF => {
                self.gpio.write16(addr, (value >> 16) as u16);
                self.gpio.write16(addr + 2, value as u16);
            }
            0xA415_0000..=0xA415_0064 => {
                if let Some(a) = &mut self.audit
                    && a.cpg_writes.len() < 512
                {
                    a.cpg_writes.push((addr, value));
                }
                self.cpg.write32(addr, value);
                self.sync_scif_irq();
            }
            0xA452_0000 | 0xA452_0004 => {} // RWDT RAZ/WI on SH7305
            0xA449_0000..=0xA449_002F => self.tmu.write32(addr - 0xA449_0000, value),
            0xA44A_0000..=0xA44A_007F => self.cmt.write32(addr, value),
            0xA44D_0030..=0xA44D_00EF => self.etmu.write32(addr, value),
            0xA4CB_0010..=0xA4CB_001F => self.bcd.write32(addr, value),
            0xA4CF_0000..=0xA4CF_00FF => {
                self.write16_mmio(addr, (value >> 16) as u16);
                self.write16_mmio(addr + 2, value as u16);
            }
            0xA4D8_0000..=0xA4D8_00FF => {
                self.usb.write32(addr - 0xA4D8_0000, value);
                if self.usb.is_irq_pending() {
                    self.intc.raise(0xA20);
                } else {
                    self.intc.clear(0xA20);
                }
            }
            0xA414_0000..=0xA414_00FF => self.intc.write32(addr, value),
            _ => {
                self.mmio_fallback.insert(addr, value);
                if let Some(a) = &mut self.audit {
                    a.record_unhandled(true, 4, addr, value);
                }
                self.log_mmio(true, 4, addr, value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::Bus;

    #[test]
    fn dmac_copies_memory_and_sets_te() {
        let mut bus = Bus::new();
        for i in 0..16u8 {
            bus.ram[0x100 + i as usize] = 0xA0 + i;
        }
        // Channel 4 base = 0xFE00_8070 (SAR, DAR, TCR, CHCR)
        bus.write32(0xFE00_8070, 0x8800_0100).unwrap();
        bus.write32(0xFE00_8074, 0x8800_0200).unwrap();
        bus.write32(0xFE00_8078, 4).unwrap(); // 4 x 4-byte transfers
        // With DMAOR.DME = 0, channel stays idle (TE = 0, no copy)
        bus.write32(0xFE00_807C, (1 << 14) | (1 << 12) | (2 << 3) | 1)
            .unwrap();
        assert_eq!(bus.read32(0xFE00_807C).unwrap() & 2, 0);
        assert_eq!(bus.ram[0x200], 0);

        // Enabling DMAOR.DME = 1 executes the armed channel immediately
        bus.write16(0xFE00_8060, 0x0001).unwrap();
        assert_eq!(bus.read32(0xFE00_807C).unwrap() & 2, 2); // TE set
        assert_eq!(&bus.ram[0x200..0x210], &bus.ram[0x100..0x110]);
    }

    #[test]
    fn dmac_copies_from_p4_xram_without_masking_high_bits() {
        let mut bus = Bus::new();
        bus.write16(0xFE00_8060, 0x0001).unwrap(); // DMAOR.DME = 1
        for i in 0..32u8 {
            bus.xram[i as usize] = 0x50 + i;
        }
        // Channel 4: fixed SAR = 0xE500_7000 (XRAM), inc DAR = 0x0800_0400, 2x 32B burst
        bus.write32(0xFE00_8070, 0xE500_7000).unwrap();
        bus.write32(0xFE00_8074, 0x0800_0400).unwrap();
        bus.write32(0xFE00_8078, 2).unwrap();
        // TS=4 (bit 20 = 1 -> 32B), DM=1 (bits 15..14), SM=0 (fixed), DE=1
        bus.write32(0xFE00_807C, (1 << 20) | (1 << 14) | 1).unwrap();

        assert_eq!(&bus.ram[0x400..0x420], &bus.xram[0..32]);
        assert_eq!(&bus.ram[0x420..0x440], &bus.xram[0..32]);
    }

    #[test]
    fn cmt_and_adc_complete_with_healthy_battery() {
        let mut bus = Bus::new();
        // CMT5 counts at Pphi/32 and sets CMF on compare match while keeping STR5 set
        bus.write16(0xA44A_0060, 0x0005).unwrap();
        bus.write32(0xA44A_0064, 0).unwrap();
        bus.write32(0xA44A_0068, 10).unwrap();
        bus.write16(0xA44A_0000, 0x0020).unwrap();
        bus.cmt.tick(10 * 32);
        assert_eq!(bus.read16(0xA44A_0000).unwrap(), 0x0020);
        assert_eq!(bus.read16(0xA44A_0060).unwrap(), 0x8005);
        assert_eq!(bus.read16(0xA44A_0004).unwrap(), 0x0000);

        // ADC channel 1 (ADDRB at 0xA461_0082) converts while unused channel 0 (ADDRA) stays 0
        bus.write16(0xA461_0088, 0x2041).unwrap();
        assert_eq!(bus.read16(0xA461_0088).unwrap(), 0x8041); // ADF set, ADST auto-cleared
        assert_eq!(bus.read16(0xA461_0080).unwrap(), 0x0000);
        assert_eq!(bus.read16(0xA461_0082).unwrap(), 0xFFC0);
    }

    #[test]
    fn backlight_tracks_port_n_bit_4_active_low() {
        let mut bus = Bus::new();
        assert!(!bus.is_backlight_on());
        bus.write8(0xA405_0138, 0x07).unwrap();
        assert!(bus.is_backlight_on());
        bus.write8(0xA405_0138, 0x17).unwrap();
        assert!(!bus.is_backlight_on());
        // Writing Port N must preserve Port P hardware-ID strap pin at 0xA405_013A
        assert_eq!(bus.read8(0xA405_013A).unwrap() & 1, 1);
    }

    #[test]
    fn dmac_clock_gating_and_te_read_before_clear() {
        let mut bus = Bus::new();
        // Gate DMAC OFF via MSTPCR0 bit 21 -> writes ignored and reads return 0
        bus.write32(0xA415_0030, 1 << 21).unwrap();
        bus.write32(0xFE00_8028, 4).unwrap();
        assert_eq!(bus.read32(0xFE00_8028).unwrap(), 0);

        // Un-gate DMAC and run a 4-byte copy
        bus.write32(0xA415_0030, 0).unwrap();
        bus.write32(0xA800_0100, 0xCAFE_BABE).unwrap();
        bus.write16(0xFE00_8060, 0x0001).unwrap(); // DMAOR.DME = 1
        bus.write32(0xFE00_8020, 0x0800_0100).unwrap();
        bus.write32(0xFE00_8024, 0x0800_0200).unwrap();
        bus.write32(0xFE00_8028, 1).unwrap();
        bus.write32(0xFE00_802C, 0x0000_5411).unwrap(); // 4B inc/inc DE=1
        assert_eq!(bus.read32(0xA800_0200).unwrap(), 0xCAFE_BABE);

        // Writing 0 to CHCR0 WITHOUT reading TE==1 first must keep TE=1 (verified on SH7305 silicon)
        bus.write32(0xFE00_802C, 0).unwrap();
        assert_eq!(bus.read32(0xFE00_802C).unwrap() & 2, 2); // now TE==1 has been read
        bus.write32(0xFE00_802C, 0).unwrap();
        assert_eq!(bus.read32(0xFE00_802C).unwrap() & 2, 0); // now cleared
    }

    #[test]
    fn sdhi_clock_gating_and_pmu_registers() {
        let mut bus = Bus::new();
        // SDHI gated OFF by MSTPCR2 bit 17 -> reads 0
        bus.write32(0xA415_0038, 1 << 17).unwrap();
        bus.write16(0xA4CF_0020, 0x031D).unwrap();
        assert_eq!(bus.read16(0xA4CF_0020).unwrap(), 0);
        // Un-gate SDHI
        bus.write32(0xA415_0038, 0).unwrap();
        bus.write16(0xA4CF_0020, 0x031D).unwrap();
        assert_eq!(bus.read16(0xA4CF_0020).unwrap(), 0x031D);

        // PMU 0xA44C registers
        bus.write16(0xA44C_0004, 0xC000).unwrap();
        bus.write8(0xA44C_0006, 0x20).unwrap();
        assert_eq!(bus.read16(0xA44C_0004).unwrap(), 0xC000);
        assert_eq!(bus.read8(0xA44C_0006).unwrap(), 0x20);
    }

    #[test]
    fn dmac_dme_gating_and_rwdt_raz_wi() {
        let mut bus = Bus::new();
        bus.write32(0xA800_0100, 0x1357_2468).unwrap();

        // Arm channel 0 while DMAOR.DME == 0 -> transfer must NOT run yet
        bus.write16(0xFE00_8060, 0x0000).unwrap(); // DME = 0
        bus.write32(0xFE00_8020, 0x0800_0100).unwrap();
        bus.write32(0xFE00_8024, 0x0800_0200).unwrap();
        bus.write32(0xFE00_8028, 1).unwrap();
        bus.write32(0xFE00_802C, 0x0000_5411).unwrap(); // DE = 1
        assert_eq!(bus.read32(0xA800_0200).unwrap(), 0);
        assert_eq!(bus.read32(0xFE00_802C).unwrap() & 2, 0); // TE still 0

        // Setting DMAOR.DME = 1 immediately fires the armed channel
        bus.write16(0xFE00_8060, 0x0001).unwrap();
        assert_eq!(bus.read32(0xA800_0200).unwrap(), 0x1357_2468);
        assert_eq!(bus.read32(0xFE00_802C).unwrap() & 2, 2); // TE now 1

        // RWDT (0xA452_0000 / 0xA452_0004) is RAZ/WI on SH7305 silicon across all widths
        bus.write16(0xA452_0000, 0x5A55).unwrap();
        bus.write16(0xA452_0004, 0xA580).unwrap();
        bus.write32(0xA452_0000, 0x5A55_1234).unwrap();
        assert_eq!(bus.read8(0xA452_0000).unwrap(), 0);
        assert_eq!(bus.read16(0xA452_0000).unwrap(), 0);
        assert_eq!(bus.read32(0xA452_0000).unwrap(), 0);
        assert_eq!(bus.read8(0xA452_0004).unwrap(), 0);
        assert_eq!(bus.read16(0xA452_0004).unwrap(), 0);
        assert_eq!(bus.read32(0xA452_0004).unwrap(), 0);

        // Unimplemented SH-3 PFC/port space (`0xA400_0114` probed by `gint`) is RAZ/WI on SH7305
        bus.write16(0xA400_0114, 0xFFFF).unwrap();
        assert_eq!(bus.read16(0xA400_0114).unwrap(), 0);
        assert!(bus.mmio_log_lines().is_empty());
    }

    #[test]
    fn area7_aliases_sdhi_dmac_isolation_scif_irq_and_mmu_parity() {
        let mut bus = Bus::new();

        // 1. Area 7 physical aliases route to RSRAM (0xBD80), CCN PVR (0xBF00), and DMAC (0xBE00)
        bus.write32(0xFD80_0000, 0x1122_3344).unwrap();
        assert_eq!(bus.read32(0xBD80_0000).unwrap(), 0x1122_3344);
        assert_eq!(
            bus.read32(0xBF00_0030).unwrap(),
            bus.read32(0xFF00_0030).unwrap()
        );

        // 2. SDHI SOFT_RST must NOT wipe DMAC dmac_te_read
        bus.write32(0xA415_0030, 0).unwrap(); // un-gate DMAC & SCIF0
        bus.write32(0xA415_0038, 0).unwrap(); // un-gate SDHI
        bus.write16(0xFE00_8060, 0x0001).unwrap();
        bus.write32(0xFE00_8020, 0x0800_0100).unwrap();
        bus.write32(0xFE00_8024, 0x0800_0200).unwrap();
        bus.write32(0xFE00_8028, 1).unwrap();
        bus.write32(0xFE00_802C, 0x0000_5415).unwrap(); // DE=1, IE=1 -> sets TE=1 & raises 0x800
        assert_eq!(bus.read32(0xFE00_802C).unwrap() & 2, 2); // marks TE read
        bus.write16(0xA4CF_00E0, 0x0000).unwrap(); // SDHI SOFT_RST
        bus.write32(0xFE00_802C, 0x0000_0000).unwrap(); // TE must still clear!
        assert_eq!(bus.read32(0xFE00_802C).unwrap() & 2, 0);

        // 3. DMAC CHCR.TE is hardware-set-only & IE=0 immediately clears DMAC IRQ
        bus.write32(0xFE00_802C, 0x0000_0002).unwrap(); // software cannot set TE=1
        assert_eq!(bus.read32(0xFE00_802C).unwrap() & 2, 0);
        bus.write32(0xFE00_8028, 1).unwrap();
        bus.write32(0xFE00_802C, 0x0000_5415).unwrap(); // runs transfer -> TE=1, IE=1 -> IRQ 0x800 raised
        assert!(bus.intc.pending.contains_key(&0x800));
        // Clear IE without clearing TE -> IRQ 0x800 must drop immediately
        bus.write32(0xFE00_802C, 0x0000_5412).unwrap();
        assert!(!bus.intc.pending.contains_key(&0x800));

        // 4. SCIF0 immediate INTC sync & IMR5.0 masking
        bus.write16(0xA408_0018, 0x8000).unwrap(); // IPRG SCIF0 prio 8
        bus.write16(0xA441_0008, 0x0080).unwrap(); // SCSCR.TIE = 1 (TDFE already 1)
        assert!(bus.intc.pending.contains_key(&0xC00));
        assert_eq!(bus.intc.highest_pending(0), None); // masked by IMR5.0!
        bus.write8(0xA408_00D4, 0x01).unwrap(); // unmask IMR5.0 via IMCR5
        assert_eq!(bus.intc.highest_pending(0).map(|p| p.intevt), Some(0xC00));
        bus.write16(0xA441_0008, 0x0000).unwrap(); // TIE=0 clears IRQ immediately
        assert!(!bus.intc.pending.contains_key(&0xC00));

        // 5. UTLB associative write (0xF600_0080) also invalidates ITLB, and OCBI enforces write checks
        bus.mmucr = 1;
        bus.pteh = 0x0000_0022;
        bus.write32(0xF600_0000, 0x0030_0122).unwrap(); // UTLB[0]: VPN=0x0030_0000, V=1, D=0, ASID=0x22
        bus.write32(0xF700_0000, 0x0800_0172).unwrap(); // PPN=0x0800_0000, 4K, PR=3, D=0
        let _ = bus.fetch16(0x0030_0000).unwrap(); // refills ITLB (way 3 when LRUI == 0)
        assert_eq!(bus.read32(0xF200_0300).unwrap() & 0x100, 0x100);
        // OCBI on D=0 page must raise InitialPageWrite (write-type check)
        assert_eq!(
            bus.ocbi(0x0030_0000),
            Err(crate::bus::BusError::InitialPageWrite { addr: 0x0030_0000 })
        );
        // Associative UTLB invalidate must also clear ITLB valid bit
        bus.write32(0xF600_0080, 0x0030_0022).unwrap();
        assert_eq!(bus.read32(0xF200_0300).unwrap() & 0x100, 0);
    }
}
