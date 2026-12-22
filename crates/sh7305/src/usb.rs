//! SH7305 USB 2.0 Function Controller (`0xA4D8_0000..0xA4D8_00FF`, IRQ `0xA20`).
//!
//! Register layout verified against live physical fx-9860GII SH7305 silicon:
//! - `+0x00`: `SYSCFG`   (`SCKE` bit 10, `DPRPU` bit 4, `USBE` bit 0)
//! - `+0x02`: `BUSWAIT`
//! - `+0x04`: `SYSSTS`   (`LNST` bits 1..0)
//! - `+0x08`: `DVSTCTR`  (`RHST` bits 2..0: 0=detached, 2=Full-Speed)
//! - `+0x0C`: `TESTMODE`
//! - `+0x30`: `INTENB0`  (`VBSE` bit 15, `RSME` bit 14, `SOFE` bit 13, `DVSE` bit 12, `CTRE` bit 11, `BEMPE` bit 10, `NRDYE` bit 9, `BRDYE` bit 8)
//! - `+0x32`: `INTENB1`
//! - `+0x36..+0x3A`: `BRDYENB` / `NRDYENB` / `BEMPENB`
//! - `+0x40`: `INTSTS0`  (bits 15..8 W0C status; bit 7 `VBSTS` live VBUS sense; bits 6..4 `DVSQ`)
//! - `+0x42`: `INTSTS1`  (W0C)
//! - `+0x46..+0x4A`: `BRDYSTS` / `NRDYSTS` / `BEMPSTS` (W0C)
//! - `+0x4C`: `FRMNUM`   (USB 1 ms frame counter)
//! - `+0x50`: `USBADDR`
//! - `+0x54..+0x5A`: `USBREQ` / `USBVAL` / `USBINDX` / `USBLENG`
//! - `+0x5C..+0x60`: `DCPCFG` / `DCPMAXP` / `DCPCTR`
//! - `+0x64..+0x6E`: `PIPESEL` / `PIPECFG` / `PIPEBUF` / `PIPEMAXP` / `PIPEPERI`
//! - `+0x70..+0x80`: `PIPE1CTR`..`PIPE9CTR`

const OFF_SYSCFG: usize = 0x00;
const OFF_BUSWAIT: usize = 0x02;
const OFF_SYSSTS: usize = 0x04;
const OFF_DVSTCTR: usize = 0x08;
const OFF_INTENB0: usize = 0x30;
const OFF_INTENB1: usize = 0x32;
const OFF_BRDYENB: usize = 0x36;
const OFF_NRDYENB: usize = 0x38;
const OFF_BEMPENB: usize = 0x3A;
const OFF_INTSTS0: usize = 0x40;
const OFF_INTSTS1: usize = 0x42;
const OFF_BRDYSTS: usize = 0x46;
const OFF_NRDYSTS: usize = 0x48;
const OFF_BEMPSTS: usize = 0x4A;
const OFF_DCPMAXP: usize = 0x5E;

/// `INTSTS0` / `INTENB0` bit masks.
const INTSTS0_VBINT: u16 = 1 << 15;
const INTSTS0_VBSTS: u16 = 1 << 7;
const INTSTS0_W0C_MASK: u16 = 0xF808; // VBINT, RESM, SOFR, DVST, CTRT, VALID
const INTSTS0_IRQ_MASK: u16 = 0xF800; // VBINT, RESM, SOFR, DVST, CTRT (matching INTENB0 bits 15..11)

#[derive(Clone)]
pub struct Usb {
    /// 16-bit register backing store for offsets `0x00..0xFE` (`index = offset >> 1`).
    pub(crate) regs: [u16; 128],
    /// Live USB VBUS sense state (false = cable unplugged, true = host VBUS present).
    pub vbus_connected: bool,
}

impl Default for Usb {
    fn default() -> Self {
        Self::new()
    }
}

impl Usb {
    pub fn new() -> Self {
        let mut u = Self {
            regs: [0; 128],
            vbus_connected: false,
        };
        u.regs[OFF_DCPMAXP >> 1] = 0x0040; // Default EP0 max packet size = 64 bytes
        u
    }

    pub fn reset(&mut self) {
        let vbus = self.vbus_connected;
        *self = Self::new();
        self.vbus_connected = vbus;
        self.refresh_status();
    }

    /// Updates live VBUS attachment state and latches `INTSTS0.VBINT` on any edge.
    pub fn set_vbus(&mut self, connected: bool) {
        if self.vbus_connected != connected {
            self.vbus_connected = connected;
            self.regs[OFF_INTSTS0 >> 1] |= INTSTS0_VBINT;
        }
        self.refresh_status();
    }

    fn refresh_status(&mut self) {
        let syscfg = self.regs[OFF_SYSCFG >> 1];
        let usbe = (syscfg & 0x0001) != 0;
        let dprpu = (syscfg & 0x0010) != 0;

        if self.vbus_connected {
            self.regs[OFF_INTSTS0 >> 1] |= INTSTS0_VBSTS;
            if usbe && dprpu {
                self.regs[OFF_SYSSTS >> 1] = (self.regs[OFF_SYSSTS >> 1] & !3) | 1; // J-state
                self.regs[OFF_DVSTCTR >> 1] = (self.regs[OFF_DVSTCTR >> 1] & !7) | 2; // Full-Speed
            } else {
                self.regs[OFF_SYSSTS >> 1] &= !3;
                self.regs[OFF_DVSTCTR >> 1] &= !7;
            }
        } else {
            self.regs[OFF_INTSTS0 >> 1] &= !INTSTS0_VBSTS;
            self.regs[OFF_SYSSTS >> 1] &= !3;
            self.regs[OFF_DVSTCTR >> 1] &= !7;
        }
    }

    /// Returns true when any enabled USB interrupt status bit is active (routes to INTC `0xA20`).
    pub fn is_irq_pending(&self) -> bool {
        let intenb0 = self.regs[OFF_INTENB0 >> 1];
        let intsts0 = self.regs[OFF_INTSTS0 >> 1];
        if (intenb0 & intsts0 & INTSTS0_IRQ_MASK) != 0 {
            return true;
        }
        if (self.regs[OFF_INTENB1 >> 1] & self.regs[OFF_INTSTS1 >> 1]) != 0 {
            return true;
        }
        if (intenb0 & (1 << 8)) != 0
            && (self.regs[OFF_BRDYENB >> 1] & self.regs[OFF_BRDYSTS >> 1]) != 0
        {
            return true;
        }
        if (intenb0 & (1 << 9)) != 0
            && (self.regs[OFF_NRDYENB >> 1] & self.regs[OFF_NRDYSTS >> 1]) != 0
        {
            return true;
        }
        if (intenb0 & (1 << 10)) != 0
            && (self.regs[OFF_BEMPENB >> 1] & self.regs[OFF_BEMPSTS >> 1]) != 0
        {
            return true;
        }
        false
    }

    pub fn read16(&self, offset: u32) -> u16 {
        let idx = ((offset as usize) >> 1) & 0x7F;
        match (offset & 0xFE) as usize {
            OFF_INTSTS0 => {
                let mut v = self.regs[idx] & !0x0700;
                if (self.regs[OFF_BRDYSTS >> 1] & self.regs[OFF_BRDYENB >> 1]) != 0 {
                    v |= 1 << 8;
                }
                if (self.regs[OFF_NRDYSTS >> 1] & self.regs[OFF_NRDYENB >> 1]) != 0 {
                    v |= 1 << 9;
                }
                if (self.regs[OFF_BEMPSTS >> 1] & self.regs[OFF_BEMPENB >> 1]) != 0 {
                    v |= 1 << 10;
                }
                v
            }
            _ => self.regs[idx],
        }
    }

    pub fn write16(&mut self, offset: u32, value: u16) {
        let off = (offset & 0xFE) as usize;
        let idx = (off >> 1) & 0x7F;
        match off {
            OFF_SYSCFG => {
                self.regs[idx] = value;
                self.refresh_status();
            }
            OFF_BUSWAIT => {
                self.regs[idx] = value & 0x000F;
            }
            OFF_SYSSTS => {} // Read-only line status
            OFF_DVSTCTR => {
                // RHST (bits 2..0) is hardware-managed read-only status
                self.regs[idx] = (value & !0x0007) | (self.regs[idx] & 0x0007);
            }
            OFF_INTSTS0 => {
                // W0C for bits 15..11 and bit 3 (VALID); preserve read-only status bits
                let cleared = (self.regs[idx] & INTSTS0_W0C_MASK) & value;
                self.regs[idx] = cleared | (self.regs[idx] & !INTSTS0_W0C_MASK);
            }
            OFF_INTSTS1 | OFF_BRDYSTS | OFF_NRDYSTS | OFF_BEMPSTS => {
                // Write-0-to-clear status flags
                self.regs[idx] &= value;
            }
            _ => {
                self.regs[idx] = value;
            }
        }
    }

    pub fn read8(&self, offset: u32) -> u8 {
        let w = self.read16(offset & !1);
        if (offset & 1) == 0 {
            (w >> 8) as u8
        } else {
            w as u8
        }
    }

    pub fn write8(&mut self, offset: u32, value: u8) {
        let aligned = offset & !1;
        let cur = self.read16(aligned);
        let next = if (offset & 1) == 0 {
            (cur & 0x00FF) | ((value as u16) << 8)
        } else {
            (cur & 0xFF00) | (value as u16)
        };
        self.write16(aligned, next);
    }

    pub fn read32(&self, offset: u32) -> u32 {
        let hi = self.read16(offset) as u32;
        let lo = if offset + 2 < 0x100 {
            self.read16(offset + 2) as u32
        } else {
            0
        };
        (hi << 16) | lo
    }

    pub fn write32(&mut self, offset: u32, value: u32) {
        self.write16(offset, (value >> 16) as u16);
        if offset + 2 < 0x100 {
            self.write16(offset + 2, value as u16);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usb_vbus_attach_sets_vbsts_and_raises_irq() {
        let mut usb = Usb::new();
        assert_eq!(usb.read16(0x40) & INTSTS0_VBSTS, 0);
        assert!(!usb.is_irq_pending());

        // Enable SYSCFG (SCKE | DPRPU | USBE) and VBSE interrupt
        usb.write16(0x00, 0x0411);
        usb.write16(0x30, 0x8000);
        usb.set_vbus(true);

        assert_ne!(usb.read16(0x40) & INTSTS0_VBSTS, 0);
        assert_ne!(usb.read16(0x40) & INTSTS0_VBINT, 0);
        assert_eq!(usb.read16(0x08) & 7, 2); // Full-Speed
        assert!(usb.is_irq_pending());

        // Write-0-to-clear VBINT while preserving VBSTS
        usb.write16(0x40, !INTSTS0_VBINT);
        assert_eq!(usb.read16(0x40) & INTSTS0_VBINT, 0);
        assert_ne!(usb.read16(0x40) & INTSTS0_VBSTS, 0);
        assert!(!usb.is_irq_pending());
    }
}
