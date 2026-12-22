//! SH7305 Pin Function Controller (PFC) and General-Purpose I/O (GPIO)
//! mapped at `0xA405_0100..0xA405_01FF`.
//!
//! Models port control registers (`PACR..PPCR` at `0xA405_0100..0x11E` and
//! extended PFC registers) alongside 8-bit port data registers (`PADR..PPDR`
//! at `0xA405_0120..0x13E`, plus extended ports at `0x160..0x1FF`).
//!
//! Pin mode encoding in 16-bit `PxCR` (2 bits per pin `i`, bits `2*i+1..=2*i`):
//! - `0b00`: peripheral function
//! - `0b01`: GPIO output (reads return output latch)
//! - `0b10` / `0b11`: GPIO input (reads return external board input pins)
//!
//! Board-level defaults are calibrated against physical fx-9860GII (Power
//! Graphic 2, SH7305) hardware:
//! - Port N (`0xA405_0138`, `PNCR` `0xA405_0118`): bit 4 (`0x10`) = active-low LCD backlight
//! - Port P (`0xA405_013A`, `PPCR` `0xA405_011A`): bits 2..0 (`0x07`) = hardware ID input straps
//! - `0xA405_0162`: bit 1 (`0x02`) = USB VBUS detect (`0x08` unplugged, `0x0A` plugged in)
//! - `0xA405_01FA`: `0xF5` board status pins

use std::collections::BTreeMap;

#[derive(Clone)]
pub struct Gpio {
    /// 16-bit PFC control registers indexed by address (e.g. `0xA405_0100..0x11E`).
    pub(crate) ctrl16: BTreeMap<u32, u16>,
    /// 8-bit GPIO output latches indexed by address (e.g. `0xA405_0120..0x13E`, `0x160..`).
    pub(crate) out8: BTreeMap<u32, u8>,
    /// External board input pin levels for ports with input straps/lines.
    pub(crate) ext_in8: BTreeMap<u32, u8>,
}

impl Default for Gpio {
    fn default() -> Self {
        Self::new()
    }
}

impl Gpio {
    pub fn new() -> Self {
        let mut g = Self {
            ctrl16: BTreeMap::new(),
            out8: BTreeMap::new(),
            ext_in8: BTreeMap::new(),
        };
        g.reset();
        g
    }

    pub fn reset(&mut self) {
        self.ctrl16.clear();
        self.out8.clear();
        self.ext_in8.clear();

        // fx-9860GII PG2 defaults verified on physical SH7305 silicon:
        // Port N (0x138, PNCR 0x118 = 0x0100): bit 4 = backlight output (01), lower bits = 0x07
        self.ctrl16.insert(0xA405_0118, 0x0100);
        self.out8.insert(0xA405_0138, 0x3F);
        self.ext_in8.insert(0xA405_0138, 0x07);

        // Port P (0x13A, PPCR 0x11A = 0x00FF): pins 0..3 configured as inputs (11), hardware ID straps = 0x07
        self.ctrl16.insert(0xA405_011A, 0x00FF);
        self.out8.insert(0xA405_013A, 0x07);
        self.ext_in8.insert(0xA405_013A, 0x07);

        // Extended board ports (USB VBUS unplugged = 0x08, 0x1FA = 0xF5)
        self.out8.insert(0xA405_0162, 0x08);
        self.ext_in8.insert(0xA405_0162, 0x08);
        self.out8.insert(0xA405_01C3, 0x02);
        self.out8.insert(0xA405_01FA, 0xF5);
        self.ext_in8.insert(0xA405_01FA, 0xF5);
    }

    /// Returns true when the SH7305 LCD backlight GPIO (Port N `0xA405_0138` bit 4, active-low) is ON.
    pub fn is_backlight_on(&self) -> bool {
        let pndr = self.out8.get(&0xA405_0138).copied().unwrap_or(0x3F);
        (pndr & 0x10) == 0
    }

    /// Updates external USB VBUS detect pin (`0xA405_0162` bit 1: `0x08` unplugged, `0x0A` plugged in).
    pub fn set_usb_vbus_pin(&mut self, connected: bool) {
        let base = self.ext_in8.get(&0xA405_0162).copied().unwrap_or(0x08);
        let next = if connected { base | 0x02 } else { base & !0x02 };
        self.ext_in8.insert(0xA405_0162, next);
        self.out8.insert(0xA405_0162, next);
    }

    /// Returns true if `addr` is an 8-bit GPIO data port address rather than a 16-bit `PxCR` register.
    #[inline]
    fn is_data_port_addr(addr: u32) -> bool {
        (0xA405_0120..=0xA405_013F).contains(&addr)
            || (0xA405_0160..=0xA405_017F).contains(&addr)
            || (0xA405_0190..=0xA405_01CF).contains(&addr)
            || (0xA405_01F0..=0xA405_01FF).contains(&addr)
    }

    /// Maps standard port data register `0xA405_0120..=0xA405_013E` (even) to its 16-bit `PxCR` (`0xA405_0100..=0x11E`).
    fn ctrl_addr_for_data(addr: u32) -> Option<u32> {
        if (0xA405_0120..=0xA405_013E).contains(&addr) && (addr & 1) == 0 {
            Some(addr - 0x20)
        } else {
            None
        }
    }

    pub fn read8(&self, addr: u32) -> u8 {
        if !Self::is_data_port_addr(addr) {
            let w = self.ctrl16.get(&(addr & !1)).copied().unwrap_or(0);
            return if (addr & 1) == 0 {
                (w >> 8) as u8
            } else {
                w as u8
            };
        }
        let out = self.out8.get(&addr).copied().unwrap_or(0);
        if let Some(&ext) = self.ext_in8.get(&addr) {
            if let Some(ctrl_addr) = Self::ctrl_addr_for_data(addr) {
                let ctrl = self.ctrl16.get(&ctrl_addr).copied().unwrap_or(0);
                let mut val = 0u8;
                for pin in 0..8u8 {
                    let mode = (ctrl >> (pin * 2)) & 0x03;
                    let bit = if mode >= 2 {
                        // Input pin: reflects external board strap/line
                        (ext >> pin) & 1
                    } else {
                        (out >> pin) & 1
                    };
                    val |= bit << pin;
                }
                return val;
            }
            // Extended board input ports (`0xA405_0162`, `0xA405_01FA`): return external board pins.
            return ext;
        }
        out
    }

    pub fn write8(&mut self, addr: u32, value: u8) {
        if !Self::is_data_port_addr(addr) {
            let aligned = addr & !1;
            let cur = self.ctrl16.get(&aligned).copied().unwrap_or(0);
            let next = if (addr & 1) == 0 {
                (cur & 0x00FF) | ((value as u16) << 8)
            } else {
                (cur & 0xFF00) | (value as u16)
            };
            self.ctrl16.insert(aligned, next);
            return;
        }
        self.out8.insert(addr, value);
    }

    pub fn read16(&self, addr: u32) -> u16 {
        if Self::is_data_port_addr(addr) {
            let hi = self.read8(addr) as u16;
            let lo = self.read8(addr.wrapping_add(1)) as u16;
            return (hi << 8) | lo;
        }
        self.ctrl16.get(&addr).copied().unwrap_or(0)
    }

    pub fn write16(&mut self, addr: u32, value: u16) {
        if Self::is_data_port_addr(addr) {
            self.write8(addr, (value >> 8) as u8);
            self.write8(addr.wrapping_add(1), value as u8);
            return;
        }
        self.ctrl16.insert(addr, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_p_input_straps_ignore_output_writes_and_port_n_tracks_backlight() {
        let mut g = Gpio::new();
        assert!(!g.is_backlight_on());
        assert_eq!(g.read8(0xA405_013A), 0x07);

        // Writing 0 to all-input Port P must still read back external strap 0x07
        g.write8(0xA405_013A, 0x00);
        assert_eq!(g.read8(0xA405_013A), 0x07);

        // Driving Port N bit 4 low turns hardware backlight ON
        g.write8(0xA405_0138, 0x07);
        assert!(g.is_backlight_on());
        assert_eq!(g.read8(0xA405_0138), 0x07);
    }
}
