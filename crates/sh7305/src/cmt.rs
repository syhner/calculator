//! SH7305 Compare Match Timer (CMT) mapped at `0xA44A_0000..0xA44A_007F`.
//!
//! Six 32-bit up-counting channels (`CMT0..CMT5`, stride `0x10` starting at `+0x10`):
//! - `+0x00`: `CMSTR` (16-bit): bit `n` starts/stops channel `n` (remains set after match)
//! - Channel `n` base = `0x10 + n * 0x10` (e.g., `CMT5` = `0x60`):
//!   - `+0x00`: `CMCSR` (16-bit): bit 15 = `CMF` (write 0 to clear), bit 14 = `OVF`,
//!     bit 5 = `CMIE`, bits 2..0 = `CKS` (`4 = Pphi/8`, `5 = Pphi/32`, `6 = Pphi/128`, `7 = Pphi/512`)
//!   - `+0x04`: `CMCNT` (32-bit up-counter)
//!   - `+0x08`: `CMCOR` (32-bit compare match constant)
//!
//! Calibrated against physical fx-9860GII SH7305 silicon: `CMT5` with `CKS = 5`
//! counts at `Pphi / 32` (`460.8 kHz`, measured 28,801 ticks / 62.5 ms) and keeps
//! `CMSTR` bit 5 set after setting `CMF`.

#[derive(Clone, Copy)]
pub(crate) struct CmtChannel {
    pub(crate) cmcsr: u16,
    pub(crate) cmcnt: u32,
    pub(crate) cmcor: u32,
    pub(crate) prescale_acc: u32,
}

impl Default for CmtChannel {
    fn default() -> Self {
        Self {
            cmcsr: 0,
            cmcnt: 0,
            cmcor: 0xFFFF_FFFF,
            prescale_acc: 0,
        }
    }
}

impl CmtChannel {
    /// Clock divider relative to Pphi (verified on real SH7305 silicon:
    /// CKS=4 -> Pphi/8, CKS=5 -> Pphi/32, CKS=6 -> Pphi/128, CKS=7 -> unclocked/0).
    fn divider(&self) -> Option<u32> {
        match self.cmcsr & 0x07 {
            4 | 0 => Some(8),
            5 | 1 => Some(32),
            6 | 2 => Some(128),
            _ => None,
        }
    }
}

#[derive(Clone, Default)]
pub struct Cmt {
    pub(crate) cmstr: u16,
    pub(crate) channels: [CmtChannel; 6],
}

impl Cmt {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    fn decode(addr: u32) -> Option<(usize, u32)> {
        if !(0xA44A_0010..=0xA44A_006F).contains(&addr) {
            return None;
        }
        let rel = addr - 0xA44A_0010;
        let ch = (rel >> 4) as usize;
        let reg = rel & 0x0F;
        if ch < 6 { Some((ch, reg)) } else { None }
    }

    /// Advances all running CMT channels given `pphi_cycles`.
    pub fn tick(&mut self, pphi_cycles: u32) {
        if pphi_cycles == 0 || (self.cmstr & 0x3F) == 0 {
            return;
        }
        for (i, ch) in self.channels.iter_mut().enumerate() {
            if (self.cmstr & (1 << i)) == 0 {
                continue;
            }
            let Some(div) = ch.divider() else {
                continue;
            };
            let acc = (ch.prescale_acc as u64) + (pphi_cycles as u64);
            let ticks = (acc / (div as u64)) as u32;
            ch.prescale_acc = (acc % (div as u64)) as u32;
            if ticks == 0 {
                continue;
            }

            let is_16bit = (ch.cmcsr & 0x0200) != 0; // CMS (bit 9): 1=16-bit, 0=32-bit
            let mask: u64 = if is_16bit { 0xFFFF } else { 0xFFFF_FFFF };
            let wrap: u64 = mask + 1;
            let target = (ch.cmcor as u64) & mask;
            let cur = (ch.cmcnt as u64) & mask;
            let free_running = (ch.cmcsr & 0x0100) != 0; // CMM (bit 8): 0=one-shot, 1=free-running
            // Verified on real SH7305 silicon: in one-shot mode (CMM=0), once CMF=1 is set on
            // compare match, CMCNT resets to 0 and halts until CMF is cleared or restarted.
            if !free_running && (ch.cmcsr & 0x8000) != 0 {
                continue;
            }
            let next = cur + (ticks as u64);
            if cur <= target && next >= target {
                ch.cmcsr |= 0x8000; // CMF
                if target == mask {
                    ch.cmcsr |= 0x4000; // OVF (verified on SH7305 silicon: matching at 0xFFFF/0xFFFF_FFFF also sets OVF)
                }
                if !free_running || target == 0 {
                    ch.cmcnt = 0;
                } else {
                    ch.cmcnt = ((next - target) % target) as u32;
                }
            } else if next > mask {
                ch.cmcsr |= 0x4000; // OVF
                let wrapped = (next - wrap) & mask;
                if wrapped >= target {
                    ch.cmcsr |= 0x8000; // CMF
                    if !free_running || target == 0 {
                        ch.cmcnt = 0;
                    } else {
                        ch.cmcnt = ((wrapped - target) % target) as u32;
                    }
                } else {
                    ch.cmcnt = wrapped as u32;
                }
            } else {
                ch.cmcnt = next as u32;
            }
        }
    }

    pub fn read16(&self, addr: u32) -> u16 {
        if addr == 0xA44A_0000 {
            return self.cmstr;
        }
        let Some((ch, reg)) = Self::decode(addr) else {
            return 0;
        };
        match reg {
            0x00 => self.channels[ch].cmcsr,
            _ => 0,
        }
    }

    pub fn write16(&mut self, addr: u32, value: u16) {
        if addr == 0xA44A_0000 {
            self.cmstr = value & 0x003F;
            return;
        }
        let Some((ch, reg)) = Self::decode(addr) else {
            return;
        };
        if reg == 0x00 {
            if (self.channels[ch].cmcsr & 7) != (value & 7) {
                self.channels[ch].prescale_acc = 0;
            }
            // CMF (bit 15) and OVF (bit 14) are write-0-to-clear flags.
            // Verified on real SH7305 silicon: writable low mask is 0x03B7 (bits 6 & 3 read 0).
            let flags = self.channels[ch].cmcsr & (value & 0xC000);
            self.channels[ch].cmcsr = flags | (value & 0x03B7);
        }
    }

    pub fn read32(&self, addr: u32) -> u32 {
        if addr == 0xA44A_0000 {
            let v = self.cmstr as u32;
            return (v << 16) | v;
        }
        let Some((ch, reg)) = Self::decode(addr) else {
            return 0;
        };
        match reg {
            // Verified on real SH7305 silicon: 32-bit read of 16-bit CMCSR mirrors value in both halves.
            0x00 => {
                let v = self.channels[ch].cmcsr as u32;
                (v << 16) | v
            }
            0x04 => self.channels[ch].cmcnt,
            0x08 => self.channels[ch].cmcor,
            _ => 0,
        }
    }

    pub fn write32(&mut self, addr: u32, value: u32) {
        if addr == 0xA44A_0000 {
            self.write16(addr, (value >> 16) as u16);
            return;
        }
        let Some((ch, reg)) = Self::decode(addr) else {
            return;
        };
        match reg {
            0x00 => self.write16(addr, (value >> 16) as u16),
            0x04 => self.channels[ch].cmcnt = value,
            0x08 => self.channels[ch].cmcor = value,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmt5_counts_at_pphi_div_32_and_sets_cmf_keeping_str() {
        let mut cmt = Cmt::new();
        cmt.write16(0xA44A_0060, 0x0005); // CKS = 5 (Pphi/32)
        cmt.write32(0xA44A_0064, 0); // CMCNT5 = 0
        cmt.write32(0xA44A_0068, 50); // CMCOR5 = 50
        cmt.write16(0xA44A_0000, 0x0020); // Start CMT5

        // 49 ticks -> 49 * 32 = 1568 Pphi cycles (no match yet)
        cmt.tick(49 * 32);
        assert_eq!(cmt.read32(0xA44A_0064), 49);
        assert_eq!(cmt.read16(0xA44A_0060) & 0x8000, 0);

        // 1 more tick -> matches CMCOR5 = 50, sets CMF, keeps STR5 set, one-shot (CMM=0) resets CMCNT=0 & stops
        cmt.tick(32);
        assert_eq!(cmt.read16(0xA44A_0060), 0x8005);
        assert_eq!(cmt.read32(0xA44A_0060), 0x8005_8005);
        assert_eq!(cmt.read16(0xA44A_0000), 0x0020);
        assert_eq!(cmt.read32(0xA44A_0064), 0);
        cmt.tick(10 * 32);
        assert_eq!(cmt.read32(0xA44A_0064), 0);

        // Free-running mode (CMM=1 -> 0x0105) clears CMF and continues counting past match
        cmt.write16(0xA44A_0060, 0x0105);
        assert_eq!(cmt.read16(0xA44A_0060), 0x0105);
        cmt.tick(55 * 32);
        assert_eq!(cmt.read16(0xA44A_0060), 0x8105);
        assert_eq!(cmt.read32(0xA44A_0064), 5);

        // Writable mask check (0x03B7)
        cmt.write16(0xA44A_0060, 0x3FFF);
        assert_eq!(cmt.read16(0xA44A_0060), 0x03B7);

        // Verified on SH7305 silicon: CKS=7 is unclocked (counter does not advance)
        cmt.write16(0xA44A_0060, 0x0007);
        cmt.write32(0xA44A_0064, 0);
        cmt.write32(0xA44A_0068, 10);
        cmt.write16(0xA44A_0000, 0x0020);
        cmt.tick(100_000);
        assert_eq!(cmt.read32(0xA44A_0064), 0);
        assert_eq!(cmt.read16(0xA44A_0060) & 0x8000, 0);

        // 16-bit counter mode (CMS=1 -> 0x0304, free-running, Pphi/8):
        // Verified on SH7305 silicon: matching CMCOR=0xFFFE sets CMF only; matching CMCOR=0xFFFF sets CMF|OVF.
        cmt.write16(0xA44A_0060, 0x0304);
        cmt.write32(0xA44A_0064, 0xFFFD);
        cmt.write32(0xA44A_0068, 0xFFFE);
        cmt.write16(0xA44A_0000, 0x0020);
        cmt.tick(8);
        assert_eq!(cmt.read16(0xA44A_0060) & 0xC000, 0x8000); // CMF only

        cmt.write16(0xA44A_0060, 0x0304);
        cmt.write32(0xA44A_0064, 0xFFFE);
        cmt.write32(0xA44A_0068, 0xFFFF);
        cmt.tick(8); // single-tick step to 0xFFFF sets both CMF and OVF
        assert_eq!(cmt.read16(0xA44A_0060) & 0xC000, 0xC000);

        // Large single-shot tick on 16-bit free-running CMT with CMCOR < 0xFFFF must NOT spuriously set OVF
        cmt.write16(0xA44A_0060, 0x0304); // clears CMF/OVF, CMS=1, CMM=1, Pphi/8
        cmt.write32(0xA44A_0064, 0);
        cmt.write32(0xA44A_0068, 100);
        cmt.tick(8 * 100_000);
        assert_eq!(cmt.read16(0xA44A_0060) & 0xC000, 0x8000); // CMF set, OVF clear
        assert_eq!(cmt.read32(0xA44A_0064), 0);
    }
}
