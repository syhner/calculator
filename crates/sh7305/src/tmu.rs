//! SH7305 Timer Unit (TMU) mapped at `0xA449_0000`.
//!
//! Three 32-bit down-counting channels (`TMU0`, `TMU1`, `TMU2`):
//! - `0x04`: `TSTR` (8-bit start register, bits 0..2 enable channels 0..2)
//! - Channel `n` (`0..=2`) base = `0x08 + n * 0x0C`:
//!   - `+0x00`: `TCOR` (32-bit reload constant)
//!   - `+0x04`: `TCNT` (32-bit current counter)
//!   - `+0x08`: `TCR`  (16-bit control: bits 0..2 prescaler, bit 5 UNIE, bit 8 UNF)

pub const TMU_INT_EVENTS: [u32; 3] = [0x400, 0x420, 0x440];

#[derive(Clone)]
pub(crate) struct Channel {
    pub(crate) tcor: u32,
    pub(crate) tcnt: u32,
    pub(crate) tcr: u16,
    pub(crate) prescale_acc: u32,
}

impl Channel {
    fn new() -> Self {
        Self {
            tcor: 0xFFFF_FFFF,
            tcnt: 0xFFFF_FFFF,
            tcr: 0,
            prescale_acc: 0,
        }
    }

    /// Prescaler divider in peripheral clock ticks (Pphi/4, /16, /64, /256, /1024).
    /// Verified on real SH7305 silicon: `TPSC >= 5` does not tick (external/unclocked).
    fn divider(&self) -> Option<u32> {
        match self.tcr & 0x07 {
            0 => Some(4),
            1 => Some(16),
            2 => Some(64),
            3 => Some(256),
            4 => Some(1024),
            _ => None,
        }
    }

    fn underflow_irq_enabled(&self) -> bool {
        (self.tcr & (1 << 5)) != 0
    }

    fn underflow_flag(&self) -> bool {
        (self.tcr & (1 << 8)) != 0
    }
}

#[derive(Clone)]
pub struct Tmu {
    pub(crate) tstr: u8,
    pub(crate) channels: [Channel; 3],
}

impl Default for Tmu {
    fn default() -> Self {
        Self::new()
    }
}

impl Tmu {
    pub fn new() -> Self {
        Self {
            tstr: 0,
            channels: [Channel::new(), Channel::new(), Channel::new()],
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Advances active timers by `pphi_cycles`. Returns a bitmask (bits 0..2) of
    /// channels that currently have an enabled underflow interrupt pending.
    pub fn tick(&mut self, pphi_cycles: u32, _pphi_hz: u32) -> u8 {
        let mut irq_mask = 0u8;
        for (i, ch) in self.channels.iter_mut().enumerate() {
            if (self.tstr & (1 << i)) != 0
                && let Some(div) = ch.divider()
            {
                let acc = (ch.prescale_acc as u64) + (pphi_cycles as u64);
                let ticks = (acc / (div as u64)) as u32;
                ch.prescale_acc = (acc % (div as u64)) as u32;

                if ticks > 0 {
                    if ticks > ch.tcnt {
                        // Underflow: reload from TCOR and set UNF (bit 8)
                        let rem = ticks - ch.tcnt - 1;
                        let period = (ch.tcor as u64) + 1;
                        ch.tcnt = ch.tcor.wrapping_sub((rem as u64 % period) as u32);
                        ch.tcr |= 1 << 8;
                    } else {
                        ch.tcnt -= ticks;
                    }
                }
            }
            if ch.underflow_flag() && ch.underflow_irq_enabled() {
                irq_mask |= 1 << i;
            }
        }
        irq_mask
    }

    /// Exact number of `Pphi` cycles until any channel in `wakeable_mask` asserts an enabled
    /// underflow interrupt (`0` if one is already pending, `None` if none can fire).
    pub fn pphi_cycles_until_irq(&self, wakeable_mask: u8) -> Option<u128> {
        let mut best: Option<u128> = None;
        for (i, ch) in self.channels.iter().enumerate() {
            if (wakeable_mask & (1 << i)) == 0 || !ch.underflow_irq_enabled() {
                continue;
            }
            if ch.underflow_flag() {
                return Some(0);
            }
            if (self.tstr & (1 << i)) != 0
                && let Some(div) = ch.divider()
            {
                let needed_ticks = (ch.tcnt as u128) + 1;
                let pphi = (needed_ticks * (div as u128)).saturating_sub(ch.prescale_acc as u128);
                best = Some(best.map_or(pphi, |b| b.min(pphi)));
            }
        }
        best
    }

    pub fn read8(&self, offset: u32) -> u8 {
        match offset {
            0x04 => self.tstr,
            _ => 0,
        }
    }

    pub fn write8(&mut self, offset: u32, value: u8) {
        if offset == 0x04 {
            self.tstr = value & 0x07;
        }
    }

    pub fn read16(&self, offset: u32) -> u16 {
        match offset {
            0x10 => self.channels[0].tcr,
            0x1C => self.channels[1].tcr,
            0x28 => self.channels[2].tcr,
            _ => 0,
        }
    }

    pub fn write16(&mut self, offset: u32, value: u16) {
        let (ch, valid_mask) = match offset {
            0x10 => (&mut self.channels[0], 0x013Fu16),
            0x1C => (&mut self.channels[1], 0x013Fu16),
            0x28 => (&mut self.channels[2], 0x03FFu16),
            _ => return,
        };
        if (ch.tcr & 7) != (value & 7) {
            ch.prescale_acc = 0;
        }
        // UNF (bit 8) can only be cleared by writing 0, not set by software
        let cleared_unf = (ch.tcr & (1 << 8)) & (value & (1 << 8));
        ch.tcr = (value & (valid_mask & !(1 << 8))) | cleared_unf;
    }

    pub fn read32(&self, offset: u32) -> u32 {
        match offset {
            0x08 => self.channels[0].tcor,
            0x0C => self.channels[0].tcnt,
            0x14 => self.channels[1].tcor,
            0x18 => self.channels[1].tcnt,
            0x20 => self.channels[2].tcor,
            0x24 => self.channels[2].tcnt,
            _ => 0,
        }
    }

    pub fn write32(&mut self, offset: u32, value: u32) {
        match offset {
            0x08 => self.channels[0].tcor = value,
            0x0C => self.channels[0].tcnt = value,
            0x14 => self.channels[1].tcor = value,
            0x18 => self.channels[1].tcnt = value,
            0x20 => self.channels[2].tcor = value,
            0x24 => self.channels[2].tcnt = value,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tmu_counts_down_reloads_and_raises_underflow() {
        let mut tmu = Tmu::new();
        tmu.write32(0x08, 10); // TCOR0 = 10
        tmu.write32(0x0C, 2); // TCNT0 = 2
        tmu.write16(0x10, 1 << 5); // TCR0: Pphi/4, UNIE=1
        tmu.write8(0x04, 1); // Start channel 0

        assert_eq!(tmu.tick(8, 14_745_600), 0); // 2 ticks -> TCNT0 = 0
        assert_eq!(tmu.read32(0x0C), 0);

        assert_eq!(tmu.tick(4, 14_745_600), 1); // 1 more tick -> underflow, reload 10, IRQ bit 0
        assert_eq!(tmu.read32(0x0C), 10);
        assert_ne!(tmu.read16(0x10) & (1 << 8), 0);

        // Clearing UNF silences IRQ
        tmu.write16(0x10, 1 << 5);
        assert_eq!(tmu.tick(0, 14_745_600), 0);
    }
}
