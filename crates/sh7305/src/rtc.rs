//! SH7305 Real-Time Clock (RTC) mapped at `0xA413_FEC0`.
//!
//! Exposes standard BCD clock counters (`R64CNT`..`RYRCNT`) and `RCR1`/`RCR2`
//! control registers used by Casio OS and homebrew timing loops (128 Hz tick).

#[derive(Clone)]
pub struct Rtc {
    /// 64 Hz sub-second counter (0..63), exposed at +0x00 (`R64CNT`).
    pub r64cnt: u8,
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
    /// `RCR1` (+0x1C): bit 7 = CF (carry flag), bit 4 = CIE, bit 3 = AIE, bit 0 = AF (alarm flag).
    pub rcr1: u8,
    /// `RCR2` (+0x1E): bit 7 = PEF, bits 6..4 = PES, bit 1 = RESET, bit 0 = START.
    pub rcr2: u8,
    pub cycle_acc: u32,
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
            rcr1: 0,
            rcr2: 0x01, // START = 1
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

    /// Advances RTC given CPU cycles at `cpu_hz` (default 58.9824 MHz).
    /// Returns true if a periodic interrupt (PEF + PIE) should fire.
    pub fn tick(&mut self, cycles: u32, cpu_hz: u32) -> bool {
        if (self.rcr2 & 0x01) == 0 {
            return false;
        }
        let cycles_per_64hz = (cpu_hz / 64).max(1);
        self.cycle_acc += cycles;
        let mut periodic_fired = false;

        while self.cycle_acc >= cycles_per_64hz {
            self.cycle_acc -= cycles_per_64hz;
            self.r64cnt = (self.r64cnt + 1) & 0x3F;

            // Periodic interrupt (PES bits 4..6 of RCR2)
            let pes = (self.rcr2 >> 4) & 0x07;
            if pes != 0 {
                let trigger = match pes {
                    1 => true,                    // 1/256s (stepped at 64Hz resolution)
                    2 => true,                    // 1/64s
                    3 => (self.r64cnt & 3) == 0,  // 1/16s
                    4 => (self.r64cnt & 15) == 0, // 1/4s
                    5 => (self.r64cnt & 31) == 0, // 1/2s
                    6 => self.r64cnt == 0,        // 1s
                    7 => self.r64cnt == 0 && self.sec == 0,
                    _ => false,
                };
                if trigger {
                    self.rcr2 |= 0x80; // PEF
                    periodic_fired = true;
                }
            }

            if self.r64cnt == 0 {
                self.advance_second();
                self.rcr1 |= 0x80; // CF (1-second carry flag)
                if self.check_alarm_match() {
                    self.rcr1 |= 0x01; // AF (alarm flag)
                }
            }
        }

        periodic_fired && (self.rcr2 & 0x80) != 0
    }

    fn check_alarm_match(&self) -> bool {
        let fields = [
            (self.alarm_sec, to_bcd(self.sec)),
            (self.alarm_min, to_bcd(self.min)),
            (self.alarm_hour, to_bcd(self.hour)),
            (self.alarm_weekday, self.weekday),
            (self.alarm_day, to_bcd(self.day)),
            (self.alarm_month, to_bcd(self.month)),
        ];
        let mut any_enabled = false;
        for (alarm, cur) in fields {
            if (alarm & 0x80) != 0 {
                any_enabled = true;
                if (alarm & 0x7F) != cur {
                    return false;
                }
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
                // CF (bit 7) and AF (bit 0) are cleared by writing 0, not set by software
                let cf = (self.rcr1 & 0x80) & (value & 0x80);
                let af = (self.rcr1 & 0x01) & (value & 0x01);
                self.rcr1 = (value & 0x7E) | cf | af;
            }
            0x1E => {
                // Writing 0 to PEF (bit 7) clears it
                let pef = (self.rcr2 & 0x80) & (value & 0x80);
                self.rcr2 = (value & 0x7F) | pef;
                if (value & 0x02) != 0 {
                    // RESET bit clears divider
                    self.r64cnt = 0;
                    self.cycle_acc = 0;
                    self.rcr2 &= !0x02;
                }
            }
            _ => {}
        }
    }

    pub fn read16(&self, offset: u32) -> u16 {
        if offset == 0x0E {
            let hi = to_bcd((self.year / 100) as u8) as u16;
            let lo = to_bcd((self.year % 100) as u8) as u16;
            (hi << 8) | lo
        } else {
            self.read8(offset) as u16
        }
    }

    pub fn write16(&mut self, offset: u32, value: u16) {
        if offset == 0x0E {
            let hi = from_bcd((value >> 8) as u8) as u16;
            let lo = from_bcd(value as u8) as u16;
            self.year = (hi * 100 + lo).clamp(1900, 9999);
        } else {
            self.write8(offset, value as u8);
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
        2 => if is_leap_year(year) { 29 } else { 28 },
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
        assert_eq!((rtc.year, rtc.month, rtc.day, rtc.hour, rtc.min, rtc.sec), (2024, 2, 29, 0, 0, 0));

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
    }
}
