//! SH7305 Extra Timer Unit (ETMU, 6 channels at `0xA44D_0030..0xA44D_00DF`).
//!
//! Each channel is clocked at 32.768 kHz with a `0x20` byte register stride:
//! - `+0x00` `TSTR` (8-bit): bit 0 = start/stop
//! - `+0x04` `TCOR` (32-bit): reload constant
//! - `+0x08` `TCNT` (32-bit): down-counter
//! - `+0x0C` `TCR`  (8-bit): bit 1 (`0x02`) = `UNF` underflow flag, bit 0 (`0x01`) = `UNIE` IRQ enable

pub const ETMU_INT_EVENTS: [u32; 6] = [0x9E0, 0xC20, 0xC40, 0x900, 0xD00, 0xFA0];
const ETMU_HZ: u64 = 32_768;

#[derive(Clone, Copy)]
pub(crate) struct EtmuChannel {
    pub(crate) tstr: u8,
    pub(crate) tcor: u32,
    pub(crate) tcnt: u32,
    pub(crate) tcr: u8,
}

impl Default for EtmuChannel {
    fn default() -> Self {
        Self {
            tstr: 0,
            tcor: 0xFFFF_FFFF,
            tcnt: 0xFFFF_FFFF,
            tcr: 0,
        }
    }
}

#[derive(Clone, Default)]
pub struct Etmu {
    pub(crate) channels: [EtmuChannel; 6],
    pub(crate) cycle_acc: u64,
}

impl Etmu {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    fn decode(addr: u32) -> Option<(usize, u32)> {
        if !(0xA44D_0030..=0xA44D_00EF).contains(&addr) {
            return None;
        }
        let rel = addr - 0xA44D_0030;
        let ch = (rel >> 5) as usize;
        let reg = rel & 0x1F;
        if ch < 6 { Some((ch, reg)) } else { None }
    }

    /// Advances all running ETMU channels at 32.768 kHz and returns a bitmask
    /// of channels currently asserting an interrupt (`UNF && UNIE`).
    pub fn tick(&mut self, cpu_cycles: u32, cpu_hz: u32) -> u8 {
        if cpu_hz == 0 {
            return 0;
        }
        self.cycle_acc += (cpu_cycles as u64) * ETMU_HZ;
        let hz = cpu_hz as u64;
        let ticks = (self.cycle_acc / hz) as u32;
        self.cycle_acc %= hz;

        let mut irqs = 0u8;
        for (i, ch) in self.channels.iter_mut().enumerate() {
            if ticks > 0 && (ch.tstr & 1) != 0 {
                if ticks > ch.tcnt {
                    let rem = (ticks - ch.tcnt - 1) as u64;
                    let period = (ch.tcor as u64) + 1;
                    ch.tcnt = ch.tcor.wrapping_sub((rem % period) as u32);
                    ch.tcr |= 0x02; // UNF
                } else {
                    ch.tcnt -= ticks;
                }
            }
            if (ch.tcr & 0x03) == 0x03 {
                irqs |= 1 << i;
            }
        }
        irqs
    }

    /// Exact number of CPU cycles until any channel in `wakeable_mask` asserts an enabled
    /// underflow interrupt (`0` if one is already pending, `None` if none can fire).
    pub fn cycles_until_irq(&self, wakeable_mask: u8, cpu_hz: u32) -> Option<u128> {
        let mut best: Option<u128> = None;
        for (i, ch) in self.channels.iter().enumerate() {
            if (wakeable_mask & (1 << i)) == 0 || (ch.tcr & 0x01) == 0 {
                continue;
            }
            if (ch.tcr & 0x02) != 0 {
                return Some(0);
            }
            if cpu_hz > 0 && (ch.tstr & 1) != 0 {
                let needed_ticks = (ch.tcnt as u128) + 1;
                let num = (needed_ticks * (cpu_hz as u128)).saturating_sub(self.cycle_acc as u128);
                let cyc = num.div_ceil(ETMU_HZ as u128);
                best = Some(best.map_or(cyc, |b| b.min(cyc)));
            }
        }
        best
    }

    pub fn read8(&self, addr: u32) -> u8 {
        let Some((ch, reg)) = Self::decode(addr) else {
            return 0;
        };
        match reg {
            // Verified on real SH7305 silicon: TSTR reads 0x03 while running (bit 1 mirrors active state).
            0x00 => {
                if (self.channels[ch].tstr & 1) != 0 {
                    0x03
                } else {
                    0x00
                }
            }
            0x0C => self.channels[ch].tcr,
            _ => 0,
        }
    }

    pub fn write8(&mut self, addr: u32, value: u8) {
        let Some((ch, reg)) = Self::decode(addr) else {
            return;
        };
        match reg {
            0x00 => self.channels[ch].tstr = value & 1,
            0x0C => {
                // Bit 1 (UNF) is cleared by writing 0; bit 0 (UNIE) is read/write
                let unf = self.channels[ch].tcr & (value & 0x02);
                self.channels[ch].tcr = unf | (value & 0x01);
            }
            _ => {}
        }
    }

    pub fn read32(&self, addr: u32) -> u32 {
        let Some((ch, reg)) = Self::decode(addr) else {
            return 0;
        };
        match reg {
            0x04 => self.channels[ch].tcor,
            0x08 => self.channels[ch].tcnt,
            _ => 0,
        }
    }

    pub fn write32(&mut self, addr: u32, value: u32) {
        let Some((ch, reg)) = Self::decode(addr) else {
            return;
        };
        match reg {
            0x04 => self.channels[ch].tcor = value,
            0x08 => self.channels[ch].tcnt = value,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etmu_counts_down_at_32khz_and_raises_irq() {
        let mut etmu = Etmu::new();
        // Configure ETMU3 (0xA44D_0090) for 10 ticks with UNIE=1
        etmu.write32(0xA44D_0094, 10);
        etmu.write32(0xA44D_0098, 10);
        etmu.write8(0xA44D_009C, 0x01);
        etmu.write8(0xA44D_0090, 0x01);
        assert_eq!(etmu.read8(0xA44D_0090), 0x03);

        // ~1 ms at 32.768 kHz (~32 ticks) -> underflows
        let irqs = etmu.tick(58_982, 58_982_400);
        assert_ne!(irqs & (1 << 3), 0);
        assert_eq!(etmu.read8(0xA44D_009C) & 0x02, 0x02);

        // Clearing UNF clears IRQ
        etmu.write8(0xA44D_009C, 0x01);
        assert_eq!(etmu.tick(0, 58_982_400) & (1 << 3), 0);

        // TCOR = u32::MAX must have exact 2^32 period (no off-by-one u32 saturation) and cpu_hz==0 guard
        let mut etmu2 = Etmu::new();
        etmu2.write32(0xA44D_0094, u32::MAX);
        etmu2.write32(0xA44D_0098, 0);
        etmu2.write8(0xA44D_0090, 0x01);
        assert_eq!(etmu2.tick(100, 0), 0);
        // 1 tick at 32.768 kHz (cpu_hz = 32_768 -> 1 cycle = 1 tick): 0 -> u32::MAX
        etmu2.tick(1, 32_768);
        assert_eq!(etmu2.read32(0xA44D_0098), u32::MAX);
    }
}
