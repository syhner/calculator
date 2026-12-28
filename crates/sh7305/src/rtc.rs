//! SH7305 Real-Time Clock (RTC) mapped at `0xA413_FEC0`.
//!
//! Exposes standard BCD clock counters (`R64CNT`..`RYRCNT`) and `RCR1`/`RCR2`
//! control registers used by Casio OS and homebrew timing loops (128 Hz tick).

#[derive(Clone)]
pub struct Rtc {
    /// 7-bit 128 Hz sub-second counter (`0..=127`), exposed at +0x00 (`R64CNT`).
    /// Bit 0 toggles at 64 Hz (1/128 s resolution), matching SH7305 silicon and Casio `RTC_GetTicks`.
    pub r64cnt: u8,
    /// Internal 256 Hz sub-second divider (`0..=255`, `r64cnt = sub256 >> 1`).
    pub sub256: u8,
    pub sec: u8,
    pub min: u8,
    pub hour: u8,
    pub weekday: u8,
    pub day: u8,
    pub month: u8,
    pub year: u16,
    /// Alarm registers (`RSECAR`..`RMONAR` at +0x10..+0x1A, bit 7 = ENB).
    pub alarm_sec: u8,
    pub alarm_min: u8,
    pub alarm_hour: u8,
    pub alarm_weekday: u8,
    pub alarm_day: u8,
    pub alarm_month: u8,
    /// `RYRAR` (+0x20, 16-bit BCD year alarm register).
    pub alarm_year: u16,
    /// `RCR1` (+0x1C): bit 7 = CF (carry flag), bit 4 = CIE, bit 3 = AIE, bit 0 = AF (alarm flag).
    pub rcr1: u8,
    /// `RCR2` (+0x1E): bit 7 = PEF, bits 6..4 = PES, bit 2 = ADJ, bit 1 = RESET, bit 0 = START.
    pub rcr2: u8,
    /// `RCR3` (+0x24): bit 7 = ENB (year alarm compare enable).
    pub rcr3: u8,
    pub cycle_acc: u64,
}

impl Default for Rtc {
    fn default() -> Self {
        Self::new()
    }
}

impl Rtc {
    pub fn new() -> Self {
        Self {
            r64cnt: 0,
            sub256: 0,
            sec: 0,
            min: 0,
            hour: 12,
            weekday: 1,
            day: 1,
            month: 1,
            year: 2026,
            alarm_sec: 0,
            alarm_min: 0,
            alarm_hour: 0,
            alarm_weekday: 0,
            alarm_day: 0,
            alarm_month: 0,
            alarm_year: 0,
            rcr1: 0,
            rcr2: 0x01, // START = 1
            rcr3: 0,
            cycle_acc: 0,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Sets the RTC calendar and time (typically synced from host wall clock).
    #[allow(clippy::too_many_arguments)]
    pub fn set_datetime(
        &mut self,
        year: u16,
        month: u8,
        day: u8,
        weekday: u8,
        hour: u8,
        min: u8,
        sec: u8,
    ) {
        self.year = year.clamp(1900, 9999);
        self.month = month.clamp(1, 12);
        self.day = day.clamp(1, days_in_month(self.year, self.month));
        self.weekday = weekday % 7;
        self.hour = hour.min(23);
        self.min = min.min(59);
        self.sec = sec.min(59);
        self.r64cnt = 0;
        self.sub256 = 0;
        self.cycle_acc = 0;
    }

    pub fn is_periodic_irq_pending(&self) -> bool {
        (self.rcr2 & 0x80) != 0 && ((self.rcr2 >> 4) & 0x07) != 0
    }

    pub fn is_alarm_irq_pending(&self) -> bool {
        (self.rcr1 & 0x01) != 0 && (self.rcr1 & 0x08) != 0
    }

    pub fn is_carry_irq_pending(&self) -> bool {
        (self.rcr1 & 0x80) != 0 && (self.rcr1 & 0x10) != 0
    }

    fn any_alarm_enabled(&self) -> bool {
        ((self.alarm_sec
            | self.alarm_min
            | self.alarm_hour
            | self.alarm_weekday
            | self.alarm_day
            | self.alarm_month
            | self.rcr3)
            & 0x80)
            != 0
    }

    /// Exact number of CPU cycles until an enabled, unmasked RTC interrupt source can next fire
    /// (`0` if one is already pending, `None` if none can fire).
    ///
    /// For alarm interrupts (`wake_alarm`), returns cycles until the next 1-second rollover where
    /// an alarm match is checked (upper bound of 1 wakeup check per emulated second).
    pub fn cycles_until_irq(
        &self,
        wake_alarm: bool,
        wake_periodic: bool,
        wake_carry: bool,
        cpu_hz: u32,
    ) -> Option<u128> {
        if (wake_alarm && self.is_alarm_irq_pending())
            || (wake_periodic && self.is_periodic_irq_pending())
            || (wake_carry && self.is_carry_irq_pending())
        {
            return Some(0);
        }
        if (self.rcr2 & 0x01) == 0 || cpu_hz == 0 {
            return None;
        }

        let mut min_ticks: Option<u128> = None;
        let ticks_to_second = 256u128 - (self.sub256 as u128);

        if wake_carry && (self.rcr1 & 0x10) != 0 {
            min_ticks = Some(ticks_to_second);
        }
        if wake_alarm && (self.rcr1 & 0x08) != 0 && self.any_alarm_enabled() {
            min_ticks = Some(min_ticks.map_or(ticks_to_second, |b| b.min(ticks_to_second)));
        }
        if wake_periodic {
            let pes = (self.rcr2 >> 4) & 0x07;
            if pes != 0 {
                let t = match pes {
                    1 => 1,
                    2 => 4 - ((self.sub256 as u128) & 3),
                    3 => 16 - ((self.sub256 as u128) & 15),
                    4 => 64 - ((self.sub256 as u128) & 63),
                    5 => 128 - ((self.sub256 as u128) & 127),
                    6 => ticks_to_second,
                    7 => {
                        if (self.sec & 1) != 0 {
                            ticks_to_second
                        } else {
                            ticks_to_second + 256
                        }
                    }
                    _ => unreachable!(),
                };
                min_ticks = Some(min_ticks.map_or(t, |b| b.min(t)));
            }
        }

        min_ticks.map(|ticks| {
            let num = (ticks * (cpu_hz as u128)).saturating_sub(self.cycle_acc as u128);
            num.div_ceil(256)
        })
    }

    /// Advances RTC given CPU cycles at `cpu_hz` (exact 256 Hz base divider, zero drift).
    /// Returns true if a periodic interrupt (PEF + PES != 0) should fire.
    pub fn tick(&mut self, cycles: u32, cpu_hz: u32) -> bool {
        if (self.rcr2 & 0x01) == 0 || cpu_hz == 0 {
            return false;
        }
        let hz = cpu_hz as u64;
        self.cycle_acc += (cycles as u64) * 256;
        let ticks = self.cycle_acc / hz;
        self.cycle_acc %= hz;
        let mut periodic_fired = false;

        for _ in 0..ticks {
            self.sub256 = self.sub256.wrapping_add(1);
            self.r64cnt = self.sub256 >> 1; // 7-bit 128 Hz counter (0..=127)

            if self.sub256 == 0 {
                self.advance_second();
                self.rcr1 |= 0x80; // CF (1-second carry flag)
                if self.check_alarm_match() {
                    self.rcr1 |= 0x01; // AF (alarm flag)
                }
            }

            // Periodic interrupt (PES bits 6..4 of RCR2):
            // 1 = 1/256s, 2 = 1/64s, 3 = 1/16s, 4 = 1/4s, 5 = 1/2s, 6 = 1s, 7 = 2s
            let pes = (self.rcr2 >> 4) & 0x07;
            if pes != 0 {
                let trigger = match pes {
                    1 => true,
                    2 => (self.sub256 & 3) == 0,
                    3 => (self.sub256 & 15) == 0,
                    4 => (self.sub256 & 63) == 0,
                    5 => (self.sub256 & 127) == 0,
                    6 => self.sub256 == 0,
                    7 => self.sub256 == 0 && (self.sec & 1) == 0,
                    _ => false,
                };
                if trigger {
                    self.rcr2 |= 0x80; // PEF
                    periodic_fired = true;
                }
            }
        }

        periodic_fired && (self.rcr2 & 0x80) != 0
    }

    fn check_alarm_match(&self) -> bool {
        let fields = [
            (self.alarm_sec, 0x7Fu8, to_bcd(self.sec)),
            (self.alarm_min, 0x7F, to_bcd(self.min)),
            (self.alarm_hour, 0x3F, to_bcd(self.hour)),
            (self.alarm_weekday, 0x07, self.weekday),
            (self.alarm_day, 0x3F, to_bcd(self.day)),
            (self.alarm_month, 0x1F, to_bcd(self.month)),
        ];
        let mut any_enabled = false;
        for (alarm, mask, cur) in fields {
            if (alarm & 0x80) != 0 {
                any_enabled = true;
                if (alarm & mask) != cur {
                    return false;
                }
            }
        }
        if (self.rcr3 & 0x80) != 0 {
            any_enabled = true;
            let cur_year_bcd = ((to_bcd((self.year / 100) as u8) as u16) << 8)
                | (to_bcd((self.year % 100) as u8) as u16);
            if self.alarm_year != cur_year_bcd {
                return false;
            }
        }
        any_enabled
    }

    fn advance_second(&mut self) {
        self.sec += 1;
        if self.sec >= 60 {
            self.sec = 0;
            self.min += 1;
            if self.min >= 60 {
                self.min = 0;
                self.hour += 1;
                if self.hour >= 24 {
                    self.hour = 0;
                    self.weekday = (self.weekday + 1) % 7;
                    let max_day = days_in_month(self.year, self.month);
                    self.day += 1;
                    if self.day > max_day {
                        self.day = 1;
                        self.month += 1;
                        if self.month > 12 {
                            self.month = 1;
                            self.year = self.year.saturating_add(1).min(9999);
                        }
                    }
                }
            }
        }
    }

    pub fn read8(&self, offset: u32) -> u8 {
        match offset {
            0x00 => self.r64cnt,
            0x02 => to_bcd(self.sec),
            0x04 => to_bcd(self.min),
            0x06 => to_bcd(self.hour),
            0x08 => self.weekday,
            0x0A => to_bcd(self.day),
            0x0C => to_bcd(self.month),
            0x10 => self.alarm_sec,
            0x12 => self.alarm_min,
            0x14 => self.alarm_hour,
            0x16 => self.alarm_weekday,
            0x18 => self.alarm_day,
            0x1A => self.alarm_month,
            0x1C => self.rcr1,
            0x1E => self.rcr2,
            0x20 => (self.alarm_year >> 8) as u8,
            0x21 => self.alarm_year as u8,
            0x24 => self.rcr3 & 0x80,
            _ => 0,
        }
    }

    pub fn write8(&mut self, offset: u32, value: u8) {
        match offset {
            0x02 => self.sec = from_bcd(value).min(59),
            0x04 => self.min = from_bcd(value).min(59),
            0x06 => self.hour = from_bcd(value).min(23),
            0x08 => self.weekday = value % 7,
            0x0A => self.day = from_bcd(value).clamp(1, 31),
            0x0C => self.month = from_bcd(value).clamp(1, 12),
            0x10 => self.alarm_sec = value,
            0x12 => self.alarm_min = value,
            0x14 => self.alarm_hour = value,
            0x16 => self.alarm_weekday = value,
            0x18 => self.alarm_day = value,
            0x1A => self.alarm_month = value,
            0x1C => {
                // CF (bit 7) and AF (bit 0) are cleared by writing 0, not set by software.
                // Writable interrupt-enable bits: CIE (bit 4) and AIE (bit 3) -> mask 0x18.
                let cf = (self.rcr1 & 0x80) & (value & 0x80);
                let af = (self.rcr1 & 0x01) & (value & 0x01);
                self.rcr1 = (value & 0x18) | cf | af;
            }
            0x1E => {
                // Writing 0 to PEF (bit 7) clears it
                let pef = (self.rcr2 & 0x80) & (value & 0x80);
                self.rcr2 = (value & 0x7F) | pef;
                if (value & 0x04) != 0 {
                    // ADJ: 30-second adjustment
                    if self.sec >= 30 {
                        self.sec = 59;
                        self.advance_second();
                    } else {
                        self.sec = 0;
                    }
                    self.sub256 = 0;
                    self.r64cnt = 0;
                    self.cycle_acc = 0;
                    self.rcr2 &= !0x04;
                }
                if (value & 0x02) != 0 {
                    // RESET bit clears divider
                    self.sub256 = 0;
                    self.r64cnt = 0;
                    self.cycle_acc = 0;
                    self.rcr2 &= !0x02;
                }
            }
            0x20 => self.alarm_year = (self.alarm_year & 0x00FF) | ((value as u16) << 8),
            0x21 => self.alarm_year = (self.alarm_year & 0xFF00) | (value as u16),
            0x24 => self.rcr3 = value & 0x80,
            _ => {}
        }
    }

    pub fn read16(&self, offset: u32) -> u16 {
        match offset {
            0x0E => {
                let hi = to_bcd((self.year / 100) as u8) as u16;
                let lo = to_bcd((self.year % 100) as u8) as u16;
                (hi << 8) | lo
            }
            0x20 => self.alarm_year,
            _ => (self.read8(offset) as u16) << 8,
        }
    }

    pub fn write16(&mut self, offset: u32, value: u16) {
        match offset {
            0x0E => {
                let hi = from_bcd((value >> 8) as u8) as u16;
                let lo = from_bcd(value as u8) as u16;
                self.year = (hi * 100 + lo).clamp(1900, 9999);
            }
            0x20 => self.alarm_year = value,
            _ => self.write8(offset, (value >> 8) as u8),
        }
    }
}

fn is_leap_year(year: u16) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

fn to_bcd(v: u8) -> u8 {
    ((v / 10) << 4) | (v % 10)
}

fn from_bcd(b: u8) -> u8 {
    (b >> 4) * 10 + (b & 0x0F)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtc_calendar_rollover_and_leap_year() {
        let mut rtc = Rtc::new();
        rtc.set_datetime(2024, 2, 28, 3, 23, 59, 59);
        rtc.tick(58_982_400, 58_982_400); // +1s -> Feb 29 (leap year)
        assert_eq!(
            (rtc.year, rtc.month, rtc.day, rtc.hour, rtc.min, rtc.sec),
            (2024, 2, 29, 0, 0, 0)
        );

        rtc.set_datetime(2025, 12, 31, 3, 23, 59, 59);
        rtc.tick(58_982_400, 58_982_400); // +1s -> 2026-01-01
        assert_eq!((rtc.year, rtc.month, rtc.day), (2026, 1, 1));
        assert_eq!(rtc.read16(0x0E), 0x2026);
    }

    #[test]
    fn rtc_alarm_and_carry_flags() {
        let mut rtc = Rtc::new();
        rtc.set_datetime(2026, 6, 15, 1, 8, 30, 59);
        // Set alarm for 08:31:00 and enable AIE + CIE
        rtc.write8(0x10, 0x80); // sec = 00, ENB=1
        rtc.write8(0x12, 0x80 | 0x31); // min = 31
        rtc.write8(0x1C, 0x18); // CIE | AIE
        rtc.tick(58_982_400, 58_982_400);
        assert!(rtc.is_alarm_irq_pending());
        assert!(rtc.is_carry_irq_pending());
        // Clear AF and CF by writing 0 to bits 0 and 7
        rtc.write8(0x1C, 0x18);
        assert!(!rtc.is_alarm_irq_pending());
        assert!(!rtc.is_carry_irq_pending());

        // Year alarm (RYRAR +0x20 + RCR3.ENB +0x24): mismatched year blocks alarm, matching year fires
        rtc.set_datetime(2026, 6, 15, 1, 8, 30, 59);
        rtc.write16(0x20, 0x2027);
        rtc.write8(0x24, 0x80);
        assert_eq!(rtc.read16(0x20), 0x2027);
        assert_eq!(rtc.read8(0x24), 0x80);
        rtc.tick(58_982_400, 58_982_400);
        assert!(!rtc.is_alarm_irq_pending());

        rtc.set_datetime(2027, 6, 15, 1, 8, 30, 59);
        rtc.tick(58_982_400, 58_982_400);
        assert!(rtc.is_alarm_irq_pending());
    }

    #[test]
    fn rtc_r64cnt_is_128hz_and_pes_supports_256hz_and_adj() {
        let mut rtc = Rtc::new();
        rtc.set_datetime(2026, 6, 15, 1, 8, 30, 0);
        // Enable 1/256s periodic interrupt (PES = 1 -> bits 6..4 = 0x10)
        rtc.write8(0x1E, 0x11);
        // Half a second at 29.4912 MHz -> R64CNT should be 64 (0x40), not wrapped!
        rtc.tick(29_491_200 / 2, 29_491_200);
        assert_eq!(rtc.read8(0x00), 64);
        assert_eq!(rtc.sec, 0);
        assert!(rtc.is_periodic_irq_pending());

        // Another half second -> R64CNT wraps through 127 -> 0, sec = 1
        rtc.tick(29_491_200 / 2, 29_491_200);
        assert_eq!(rtc.read8(0x00), 0);
        assert_eq!(rtc.sec, 1);

        // 30-second adjustment (ADJ bit 2): 35s rounds up to next minute
        rtc.sec = 35;
        rtc.write8(0x1E, 0x05);
        assert_eq!((rtc.min, rtc.sec), (31, 0));
    }
}
