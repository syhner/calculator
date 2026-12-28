//! AMD/Spansion S29GL032N NOR Flash command state machine (`0x0000_0000..0x0040_0000`).

use crate::fls0::FLS0_START;

use super::Bus;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FlashState {
    ReadArray,
    Unlock1,
    Unlock2,
    Autoselect,
    CfiQuery,
    Program,
    /// Set when programming tries to flip a `0` bit back to `1`: reads return `DQ5=1` + inverted `DQ7` until `0xF0` reset.
    ProgramError {
        status: u16,
    },
    UnlockBypass,
    UnlockBypassProgram,
    UnlockBypassErase,
    UnlockBypassReset,
    WriteBufferCount {
        bypass: bool,
    },
    WriteBufferData {
        bypass: bool,
        remaining: usize,
        entries: Vec<(u32, u16, usize)>,
    },
    WriteBufferConfirm {
        bypass: bool,
        entries: Vec<(u32, u16, usize)>,
    },
    EraseSetup,
    EraseUnlock1,
    EraseUnlock2,
}

impl Bus {
    pub(super) fn flash_read8(&self, offset: usize) -> u8 {
        match self.flash_state {
            FlashState::Autoselect => {
                let w = self.flash_autoselect16(offset as u32);
                return if (offset & 1) == 0 {
                    (w >> 8) as u8
                } else {
                    w as u8
                };
            }
            FlashState::CfiQuery => {
                let w = self.flash_cfi16(offset as u32);
                return if (offset & 1) == 0 {
                    (w >> 8) as u8
                } else {
                    w as u8
                };
            }
            FlashState::ProgramError { status } => {
                return if (offset & 1) == 0 {
                    (status >> 8) as u8
                } else {
                    status as u8
                };
            }
            _ => {}
        }
        self.flash[offset]
    }

    pub(super) fn flash_read16(&self, addr: u32) -> u16 {
        match self.flash_state {
            FlashState::Autoselect => return self.flash_autoselect16(addr),
            FlashState::CfiQuery => return self.flash_cfi16(addr),
            FlashState::ProgramError { status } => return status,
            _ => {}
        }
        let i = addr as usize;
        u16::from_be_bytes([self.flash[i], self.flash[i + 1]])
    }

    fn flash_autoselect16(&self, addr: u32) -> u16 {
        match addr & 0xFE {
            0x00 => 0x0001, // Spansion/AMD manufacturer ID
            0x02 => 0x227E, // S29GL032N / 4 MiB device ID
            0x04 => 0x0000, // Sector protect status: unprotected
            0x1C => 0x221A,
            0x1E => 0x2201,
            _ => 0x0000,
        }
    }

    fn flash_cfi16(&self, addr: u32) -> u16 {
        match (addr >> 1) & 0xFF {
            0x10 => b'Q' as u16,
            0x11 => b'R' as u16,
            0x12 => b'Y' as u16,
            0x13 => 0x0002, // Primary OEM command set (AMD/Fujitsu)
            0x14 => 0x0000,
            0x15 => 0x0040, // Primary extended table address
            0x16 => 0x0000,
            0x27 => 0x0016, // Device size: 2^22 = 4 MiB
            0x28 => 0x0002, // x16 asynchronous interface
            0x29 => 0x0000,
            0x2A => 0x0005, // Max write buffer size: 2^5 = 32 bytes
            0x2B => 0x0000,
            0x2C => 0x0001, // 1 erase block region
            0x2D => 0x003F, // 64 sectors (N - 1 = 63)
            0x2E => 0x0000,
            0x2F => 0x0000, // Sector size = 0x0100 * 256 = 64 KiB
            0x30 => 0x0001,
            // Primary Vendor-Specific Extended Query Table (AMD/Spansion PRI v1.3 at 0x0040)
            0x40 => b'P' as u16,
            0x41 => b'R' as u16,
            0x42 => b'I' as u16,
            0x43 => b'1' as u16, // Major version '1'
            0x44 => b'3' as u16, // Minor version '3'
            0x45 => 0x0010,      // Address sensitive unlock (0=required) + process tech
            0x46 => 0x0002,      // Erase suspend: Read/Write
            0x47 => 0x0001,      // Sector protect: 1 sector per group
            0x48 => 0x0000,      // Temporary sector unprotect: not supported
            0x49 => 0x0008,      // Sector protect scheme: Advanced Sector Protection
            0x4A => 0x0000,      // Simultaneous operation: not supported
            0x4B => 0x0000,      // Burst mode: not supported
            0x4C => 0x0002,      // Page mode: 8-word page
            0x4D => 0x00B5,      // ACC supply min: 11.5V
            0x4E => 0x00C5,      // ACC supply max: 12.5V
            0x4F => 0x0004,      // Uniform sectors (top/bottom WP)
            _ => 0x0000,
        }
    }

    /// Programs a 16-bit word or 8-bit byte (`1 -> 0` only).
    /// Returns `Some(status)` with `DQ5=1` and inverted `DQ7` if any `0 -> 1` bit flip was attempted.
    fn flash_program_unit(&mut self, addr: u32, value: u16, width: usize) -> Option<u16> {
        let off = addr as usize;
        if width == 2 && off + 1 < self.flash.len() {
            let existing = u16::from_be_bytes([self.flash[off], self.flash[off + 1]]);
            let failed = (!existing & value) != 0;
            let next = existing & value;
            let bytes = next.to_be_bytes();
            self.flash[off] = bytes[0];
            self.flash[off + 1] = bytes[1];
            self.flash_dirty_sectors |= 1u64 << ((off >> 16) & 63);
            if off < FLS0_START {
                self.os_rom_crc = None;
            }
            if failed {
                // Spansion S29GL: DQ7 = !written_bit7, DQ5 = 1 (Exceeded Timing Limits)
                Some((!value & 0x0080) | 0x0020)
            } else {
                None
            }
        } else if off < self.flash.len() {
            let existing = self.flash[off];
            let v = (value & 0xFF) as u8;
            let failed = (!existing & v) != 0;
            self.flash[off] = existing & v;
            self.flash_dirty_sectors |= 1u64 << ((off >> 16) & 63);
            if off < FLS0_START {
                self.os_rom_crc = None;
            }
            if failed {
                Some(((!v & 0x80) | 0x20) as u16)
            } else {
                None
            }
        } else {
            None
        }
    }

    fn flash_erase_sector(&mut self, addr: u32) {
        let sector = (addr as usize) & !0xFFFF;
        let end = (sector + 0x10000).min(self.flash.len());
        if sector < self.flash.len() {
            self.flash[sector..end].fill(0xFF);
            self.flash_dirty_sectors |= 1u64 << ((sector >> 16) & 63);
            if sector < FLS0_START {
                self.os_rom_crc = None;
            }
        }
    }

    pub(super) fn flash_write_cmd(&mut self, addr: u32, value: u16, width: usize) {
        let cmd = (value & 0xFF) as u8;
        // Data-receiving states accept ANY byte value (including 0xF0!)
        let cur = std::mem::replace(&mut self.flash_state, FlashState::ReadArray);
        match cur {
            FlashState::Program => {
                self.flash_state = match self.flash_program_unit(addr, value, width) {
                    Some(status) => FlashState::ProgramError { status },
                    None => FlashState::ReadArray,
                };
                return;
            }
            FlashState::UnlockBypassProgram => {
                self.flash_state = match self.flash_program_unit(addr, value, width) {
                    Some(status) => FlashState::ProgramError { status },
                    None => FlashState::UnlockBypass,
                };
                return;
            }
            FlashState::WriteBufferCount { bypass } => {
                let remaining = ((value & 0x1F) as usize) + 1;
                self.flash_state = FlashState::WriteBufferData {
                    bypass,
                    remaining,
                    entries: Vec::with_capacity(remaining),
                };
                return;
            }
            FlashState::WriteBufferData {
                bypass,
                mut remaining,
                mut entries,
            } => {
                entries.push((addr, value, width));
                remaining -= 1;
                self.flash_state = if remaining == 0 {
                    FlashState::WriteBufferConfirm { bypass, entries }
                } else {
                    FlashState::WriteBufferData {
                        bypass,
                        remaining,
                        entries,
                    }
                };
                return;
            }
            FlashState::WriteBufferConfirm { bypass, entries } => {
                let mut err_status = None;
                if cmd == 0x29 {
                    for (a, v, w) in entries {
                        if let Some(st) = self.flash_program_unit(a, v, w) {
                            err_status = Some(st);
                        }
                    }
                }
                self.flash_state = match err_status {
                    Some(status) => FlashState::ProgramError { status },
                    None if bypass => FlashState::UnlockBypass,
                    None => FlashState::ReadArray,
                };
                return;
            }
            other => {
                self.flash_state = other;
            }
        }

        // Standard Spansion/AMD unlock addresses decode A10..A0 (`& 0x7FF`)
        let word_addr = (addr >> 1) & 0x7FF;

        if cmd == 0xF0 {
            // Per S29GL032N datasheet: exiting Unlock Bypass requires 0x90 -> 0x00;
            // standalone 0xF0 stays in UnlockBypass read mode.
            if self.flash_state != FlashState::UnlockBypass {
                self.flash_state = FlashState::ReadArray;
            }
            return;
        }

        match self.flash_state {
            FlashState::ReadArray | FlashState::Autoselect | FlashState::CfiQuery => {
                if word_addr == 0x555 && cmd == 0xAA {
                    self.flash_state = FlashState::Unlock1;
                } else if word_addr == 0x55 && cmd == 0x98 {
                    self.flash_state = FlashState::CfiQuery;
                }
            }
            FlashState::ProgramError { .. } => {
                // Remains in error state until 0xF0 Reset (handled above)
            }
            FlashState::Unlock1 => {
                if word_addr == 0x2AA && cmd == 0x55 {
                    self.flash_state = FlashState::Unlock2;
                } else {
                    self.flash_state = FlashState::ReadArray;
                }
            }
            FlashState::Unlock2 => {
                if cmd == 0x25 {
                    self.flash_state = FlashState::WriteBufferCount { bypass: false };
                } else if word_addr == 0x555 {
                    match cmd {
                        0x90 => self.flash_state = FlashState::Autoselect,
                        0xA0 => self.flash_state = FlashState::Program,
                        0x80 => self.flash_state = FlashState::EraseSetup,
                        0x20 => self.flash_state = FlashState::UnlockBypass,
                        _ => self.flash_state = FlashState::ReadArray,
                    }
                } else {
                    self.flash_state = FlashState::ReadArray;
                }
            }
            FlashState::UnlockBypass => match cmd {
                0xA0 => self.flash_state = FlashState::UnlockBypassProgram,
                0x80 => self.flash_state = FlashState::UnlockBypassErase,
                0x90 => self.flash_state = FlashState::UnlockBypassReset,
                0x25 => self.flash_state = FlashState::WriteBufferCount { bypass: true },
                _ => {}
            },
            FlashState::UnlockBypassErase => {
                if cmd == 0x30 {
                    self.flash_erase_sector(addr);
                } else if cmd == 0x10 {
                    self.flash.fill(0xFF);
                    self.flash_dirty_sectors = u64::MAX;
                }
                self.flash_state = FlashState::UnlockBypass;
            }
            FlashState::UnlockBypassReset => {
                if cmd == 0x00 {
                    self.flash_state = FlashState::ReadArray;
                } else {
                    self.flash_state = FlashState::UnlockBypass;
                }
            }
            FlashState::EraseSetup => {
                if word_addr == 0x555 && cmd == 0xAA {
                    self.flash_state = FlashState::EraseUnlock1;
                } else {
                    self.flash_state = FlashState::ReadArray;
                }
            }
            FlashState::EraseUnlock1 => {
                if word_addr == 0x2AA && cmd == 0x55 {
                    self.flash_state = FlashState::EraseUnlock2;
                } else {
                    self.flash_state = FlashState::ReadArray;
                }
            }
            FlashState::EraseUnlock2 => {
                if cmd == 0x30 {
                    self.flash_erase_sector(addr);
                } else if word_addr == 0x555 && cmd == 0x10 {
                    self.flash.fill(0xFF);
                    self.flash_dirty_sectors = u64::MAX;
                }
                self.flash_state = FlashState::ReadArray;
            }
            FlashState::Program
            | FlashState::UnlockBypassProgram
            | FlashState::WriteBufferCount { .. }
            | FlashState::WriteBufferData { .. }
            | FlashState::WriteBufferConfirm { .. } => unreachable!(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::Bus;

    #[test]
    fn nor_flash_programs_0xf0_words_supports_cfi_buffer_and_dq5_error() {
        let mut bus = Bus::new();
        // Program a word ending in 0xF0 using 0xAAAA / 0x5554 (A10..A0 decode)
        bus.write16(0xA000_AAAA, 0x00AA).unwrap();
        bus.write16(0xA000_5554, 0x0055).unwrap();
        bus.write16(0xA000_AAAA, 0x00A0).unwrap();
        bus.write16(0xA028_0000, 0x12F0).unwrap();
        assert_eq!(bus.read16(0xA028_0000).unwrap(), 0x12F0);
        assert_ne!(bus.take_flash_dirty() & (1u64 << 0x28), 0);

        // Attempting to program 0xFFFF over 0x12F0 triggers DQ5=1, DQ7=0 until 0xF0 reset
        bus.write16(0xA000_0AAA, 0x00AA).unwrap();
        bus.write16(0xA000_0554, 0x0055).unwrap();
        bus.write16(0xA000_0AAA, 0x00A0).unwrap();
        bus.write16(0xA028_0000, 0xFFFF).unwrap();
        let st = bus.read16(0xA028_0000).unwrap();
        assert_eq!(st & 0x00A0, 0x0020); // DQ5=1, DQ7=0 (!bit7 of 0xFFFF)
        bus.write16(0xA000_0000, 0x00F0).unwrap();
        assert_eq!(bus.read16(0xA028_0000).unwrap(), 0x12F0);

        // Sector erase restores sector to 0xFFFF
        bus.write16(0xA000_0AAA, 0x00AA).unwrap();
        bus.write16(0xA000_0554, 0x0055).unwrap();
        bus.write16(0xA000_0AAA, 0x0080).unwrap();
        bus.write16(0xA000_0AAA, 0x00AA).unwrap();
        bus.write16(0xA000_0554, 0x0055).unwrap();
        bus.write16(0xA028_0000, 0x0030).unwrap();
        assert_eq!(bus.read16(0xA028_0000).unwrap(), 0xFFFF);

        // Write-to-buffer (2 words)
        bus.write16(0xA000_0AAA, 0x00AA).unwrap();
        bus.write16(0xA000_0554, 0x0055).unwrap();
        bus.write16(0xA028_0000, 0x0025).unwrap();
        bus.write16(0xA028_0000, 0x0001).unwrap(); // 2 words (count - 1 = 1)
        bus.write16(0xA028_0010, 0xCAFE).unwrap();
        bus.write16(0xA028_0012, 0xBABE).unwrap();
        bus.write16(0xA028_0000, 0x0029).unwrap(); // confirm
        assert_eq!(bus.read16(0xA028_0010).unwrap(), 0xCAFE);
        assert_eq!(bus.read16(0xA028_0012).unwrap(), 0xBABE);

        // CFI Query returns 'Q', 'R', 'Y'
        bus.write16(0xA000_00AA, 0x0098).unwrap();
        assert_eq!(bus.read16(0xA000_0020).unwrap(), b'Q' as u16);
        assert_eq!(bus.read16(0xA000_0022).unwrap(), b'R' as u16);
        assert_eq!(bus.read16(0xA000_0024).unwrap(), b'Y' as u16);
        bus.write16(0xA000_0000, 0x00F0).unwrap();
    }
}
