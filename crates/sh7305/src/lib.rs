//! SH7305 (fx-9860GII SH-4A) hardware emulator core.

pub mod bcd;
pub mod bus;
pub mod cache;
pub mod cmt;
pub mod cpg;
pub mod cpu;
pub mod disasm;
pub mod dsp;
pub mod etmu;
pub mod gpio;
pub mod intc;
pub mod keysc;
pub mod lcd;
pub mod rtc;
pub mod scif;
pub mod state;
pub mod test_rom;
pub mod tmu;
pub mod usb;

use bus::Bus;
use cpu::Cpu;
use etmu::ETMU_INT_EVENTS;
use lcd::{LCD_HEIGHT, LCD_VISIBLE_COLS};
use tmu::TMU_INT_EVENTS;

pub use cpg::DEFAULT_CPU_HZ;

#[derive(Clone)]
pub struct Machine {
    pub cpu: Cpu,
    pub bus: Bus,
    pub rom_loaded: bool,
    pub using_test_rom: bool,
    pub(crate) pphi_acc: u64,
}

impl Default for Machine {
    fn default() -> Self {
        Self::new()
    }
}

impl Machine {
    pub fn new() -> Self {
        Self {
            cpu: Cpu::new(),
            bus: Bus::new(),
            rom_loaded: false,
            using_test_rom: false,
            pphi_acc: 0,
        }
    }

    pub fn load_rom(&mut self, data: &[u8]) {
        self.bus.load_rom(data);
        self.rom_loaded = true;
        self.using_test_rom = false;
        self.reset();
    }

    pub fn load_test_rom(&mut self) {
        let rom = test_rom::build_test_rom();
        self.bus.load_rom(&rom);
        self.rom_loaded = true;
        self.using_test_rom = true;
        self.reset();
    }

    pub fn reset(&mut self) {
        self.cpu.reset();
        self.bus.reset_volatile();
        self.pphi_acc = 0;
    }

    /// Executes one CPU instruction and ticks peripherals.
    pub fn step_instruction(&mut self) -> u32 {
        let c = self.cpu.step(&mut self.bus);
        self.tick_peripherals(c);
        c
    }

    /// Runs approximately `budget` CPU cycles, servicing peripheral timers and interrupts.
    pub fn step_cycles(&mut self, budget: u32) -> u32 {
        const CHUNK: u32 = 128;
        const SLEEP_CHUNK: u32 = 4096;
        let mut done = 0u32;
        while done < budget && !self.cpu.halted {
            if self.cpu.sleeping {
                let skip = (budget - done).min(SLEEP_CHUNK);
                self.cpu.cycles += skip as u64;
                self.tick_peripherals(skip);
                done += skip;
                continue;
            }
            let chunk_target = (budget - done).min(CHUNK);
            let mut chunk_done = 0u32;
            while chunk_done < chunk_target && !self.cpu.halted && !self.cpu.sleeping {
                chunk_done += self.cpu.step(&mut self.bus);
            }
            self.tick_peripherals(chunk_done);
            done += chunk_done;
        }
        done
    }

    /// Current live SH7305 CPU clock frequency (`Iphi`) derived from CPG registers.
    pub fn cpu_hz(&self) -> u32 {
        self.bus.cpg.cpu_hz()
    }

    fn tick_peripherals(&mut self, cpu_cycles: u32) {
        let cpu_hz = self.bus.cpg.cpu_hz();
        let pphi_hz = self.bus.cpg.pphi_hz();

        self.pphi_acc += (cpu_cycles as u64) * (pphi_hz as u64);
        let pphi = (self.pphi_acc / (cpu_hz as u64)) as u32;
        self.pphi_acc %= cpu_hz as u64;

        if pphi > 0 {
            let tmu_irqs = self.bus.tmu.tick(pphi, pphi_hz);
            for (ch, &intevt) in TMU_INT_EVENTS.iter().enumerate() {
                if (tmu_irqs & (1 << ch)) != 0 {
                    self.bus.intc.raise(intevt);
                } else {
                    self.bus.intc.clear(intevt);
                }
            }
            // Verified on real SH7305 silicon: MSTPCR0 bit 14 gates CMT clock (bit 21 does not gate TMU0)
            if (self.bus.cpg.mstpcr0 & (1 << 14)) == 0 {
                self.bus.cmt.tick(pphi);
            }
        }

        let etmu_irqs = self.bus.etmu.tick(cpu_cycles, cpu_hz);
        for (ch, &intevt) in ETMU_INT_EVENTS.iter().enumerate() {
            if (etmu_irqs & (1 << ch)) != 0 {
                self.bus.intc.raise(intevt);
            } else {
                self.bus.intc.clear(intevt);
            }
        }

        self.bus.rtc.tick(cpu_cycles, cpu_hz);
        if self.bus.rtc.is_alarm_irq_pending() {
            self.bus.intc.raise(0xA80); // RTC alarm interrupt (ATI)
        } else {
            self.bus.intc.clear(0xA80);
        }
        if self.bus.rtc.is_periodic_irq_pending() {
            self.bus.intc.raise(0xAA0); // RTC periodic interrupt (PRI)
        } else {
            self.bus.intc.clear(0xAA0);
        }
        if self.bus.rtc.is_carry_irq_pending() {
            self.bus.intc.raise(0xAC0); // RTC carry interrupt (CUI)
        } else {
            self.bus.intc.clear(0xAC0);
        }

        self.bus.keysc.tick(cpu_cycles, cpu_hz);
        if self.bus.keysc.is_irq_pending() {
            self.bus.intc.raise(0xBE0); // KEYSC interrupt
        } else {
            self.bus.intc.clear(0xBE0);
        }

        self.bus.tick_wdt(cpu_cycles, cpu_hz);
        if self.bus.scif.is_irq_pending() {
            self.bus.intc.raise(0xC00); // SCIF0 interrupt
        } else {
            self.bus.intc.clear(0xC00);
        }
        if self.bus.usb.is_irq_pending() {
            self.bus.intc.raise(0xA20); // USB 2.0 Function interrupt
        } else {
            self.bus.intc.clear(0xA20);
        }

        self.cpu.check_interrupt(&mut self.bus);
    }

    pub fn set_key(&mut self, row: u8, col: u8, pressed: bool) {
        self.bus.keysc.set_key(row, col, pressed);
        // AC/ON (0, 0) also triggers external IRQ1 (INTREQ00 bit 6) and wakes CPU from SLEEP
        if pressed && row == 0 && col == 0 {
            self.bus.intc.trigger_irq1();
            self.cpu.sleeping = false;
        }
    }

    pub fn clear_keys(&mut self) {
        self.bus.keysc.clear_all();
    }

    pub fn copy_framebuffer(&self, out: &mut [u8; LCD_HEIGHT * LCD_VISIBLE_COLS]) {
        self.bus.lcd.copy_packed_framebuffer(out);
    }

    pub fn disassemble_at(&self, addr: u32, count: usize) -> Vec<(u32, u16, String)> {
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let pc = addr.wrapping_add((i as u32) * 2);
            let op = self.bus.peek16(pc);
            out.push((pc, op, disasm::disassemble(op, pc)));
        }
        out
    }

    pub fn is_backlight_on(&self) -> bool {
        self.bus.lcd.is_on() && self.bus.is_backlight_on()
    }

    /// Syncs the emulated RTC to a calendar date/time (e.g. from host wall clock).
    #[allow(clippy::too_many_arguments)]
    pub fn set_rtc_datetime(
        &mut self,
        year: u16,
        month: u8,
        day: u8,
        weekday: u8,
        hour: u8,
        min: u8,
        sec: u8,
    ) {
        self.bus
            .rtc
            .set_datetime(year, month, day, weekday, hour, min, sec);
    }

    /// Exports RAM snapshot for IndexedDB persistence.
    pub fn export_ram(&self) -> &[u8] {
        &self.bus.ram
    }

    /// Restores RAM snapshot from IndexedDB persistence.
    pub fn import_ram(&mut self, data: &[u8]) {
        let len = data.len().min(self.bus.ram.len());
        self.bus.ram[..len].copy_from_slice(&data[..len]);
    }

    /// Exports full 4 MiB NOR Flash (including user Storage Memory `fls0`) for persistence.
    pub fn export_flash(&self) -> &[u8] {
        &self.bus.flash
    }

    /// Returns and clears the bitmask of 64 KiB flash sectors modified since last check.
    pub fn take_flash_dirty(&mut self) -> u64 {
        self.bus.take_flash_dirty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmt_clock_is_gated_by_mstpcr0_bit_14() {
        let mut m = Machine::new();
        m.load_test_rom();

        // Configure CMT5 (CKS=5 -> Pphi/32) and start it
        m.bus.write16(0xA44A_0060, 0x0005).unwrap();
        m.bus.write32(0xA44A_0064, 0).unwrap();
        m.bus.write32(0xA44A_0068, 10_000).unwrap();
        m.bus.write16(0xA44A_0000, 0x0020).unwrap();

        // Gate CMT clock OFF via MSTPCR0 bit 14 -> counter must stay at 0
        m.bus.write32(0xA415_0030, 1 << 14).unwrap();
        m.step_cycles(4096);
        assert_eq!(m.bus.read32(0xA44A_0064).unwrap(), 0);

        // Un-gate MSTPCR0 bit 14 -> counter advances normally
        m.bus.write32(0xA415_0030, 0).unwrap();
        m.step_cycles(4096);
        assert!(m.bus.read32(0xA44A_0064).unwrap() > 0);
    }
}
