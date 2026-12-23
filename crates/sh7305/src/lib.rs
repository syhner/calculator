//! SH7305 (fx-9860GII SH-4A) hardware emulator core.

pub mod asm;
pub mod basic;
pub mod bcd;
pub mod bus;
pub mod cache;
pub mod cmt;
pub mod cpg;
pub mod cpu;
pub mod debug;
pub mod disasm;
pub mod dsp;
pub mod etmu;
pub mod fls0;
pub mod gdb;
pub mod gpio;
pub mod hle;
pub mod intc;
pub mod keysc;
pub mod lcd;
pub mod mainmem;
pub mod rom_dumper;
pub mod rtc;
pub mod scif;
pub mod state;
pub mod test_rom;
pub mod tmu;
pub mod usb;
pub mod usb_host;

use bus::Bus;
use cpu::Cpu;
use debug::DebugState;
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
    pub debug: DebugState,
    pub hle: Option<hle::HleRuntime>,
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
            debug: DebugState::default(),
            hle: None,
        }
    }

    pub fn load_rom(&mut self, data: &[u8]) {
        self.hle = None;
        self.bus.load_rom(data);
        self.rom_loaded = true;
        self.using_test_rom = false;
        self.reset();
    }

    pub fn load_test_rom(&mut self) {
        self.hle = None;
        let rom = test_rom::build_test_rom();
        self.bus.load_rom(&rom);
        self.rom_loaded = true;
        self.using_test_rom = true;
        self.reset();
    }

    pub fn reset(&mut self) {
        if let Some((img, meta)) = self
            .hle
            .as_ref()
            .map(|h| (h.g1a_image.clone(), h.metadata.clone()))
        {
            self.boot_g1a_image(img, meta);
            return;
        }
        self.cpu.reset();
        self.bus.reset_volatile();
        self.pphi_acc = 0;
        self.debug.temp_breakpoint = None;
        self.debug.last_stop = debug::StopReason::None;
        self.debug.clear_trace();
        self.reset_profiler();
    }

    /// Executes one CPU instruction and ticks peripherals.
    pub fn step_instruction(&mut self) -> u32 {
        if self.hle.is_some() {
            self.hle_poll();
            if self.hle_is_waiting() {
                self.cpu.cycles += 1;
                self.tick_peripherals(1);
                self.hle_poll();
                return 1;
            }
            if let Some(c) = self.hle_intercept_step() {
                self.cpu.cycles += c as u64;
                self.tick_peripherals(c);
                self.hle_poll();
                return c;
            }
        }
        let c = self.cpu.step(&mut self.bus);
        self.tick_peripherals(c);
        if self.hle.is_some() {
            self.hle_poll();
        }
        c
    }

    /// Runs approximately `budget` CPU cycles, servicing peripheral timers and interrupts.
    pub fn step_cycles(&mut self, budget: u32) -> u32 {
        const CHUNK: u32 = 128;
        let mut done = 0u32;
        let has_hle = self.hle.is_some();
        while done < budget && !self.cpu.halted {
            if has_hle {
                self.hle_poll();
                if self.cpu.halted {
                    break;
                }
            }
            if self.cpu.sleeping || (has_hle && self.hle_is_waiting()) {
                let skip = self.cycles_until_sleep_wakeup(budget - done);
                self.cpu.cycles += skip as u64;
                self.tick_peripherals(skip);
                if has_hle {
                    self.hle_poll();
                }
                done += skip;
                continue;
            }
            let chunk_target = (budget - done).min(CHUNK);
            let mut chunk_done = 0u32;
            while chunk_done < chunk_target && !self.cpu.halted && !self.cpu.sleeping {
                if has_hle && let Some(c) = self.hle_intercept_step() {
                    self.cpu.cycles += c as u64;
                    chunk_done += c;
                    break;
                }
                chunk_done += self.cpu.step(&mut self.bus);
            }
            self.tick_peripherals(chunk_done);
            if has_hle {
                self.hle_poll();
            }
            done += chunk_done;
        }
        done
    }

    /// Computes the exact number of CPU cycles (clamped to `1..=max_cycles`) until the next
    /// unmasked interrupt capable of waking the CPU from `SLEEP` (priority > `SR.IMASK`).
    pub(crate) fn cycles_until_sleep_wakeup(&self, max_cycles: u32) -> u32 {
        if max_cycles <= 1 {
            return max_cycles;
        }
        let imask = self.cpu.imask();
        let intc = &self.bus.intc;

        // Any interrupt already asserted and unmasked above IMASK wakes immediately.
        if intc.highest_pending(imask).is_some()
            || (self.bus.usb.is_irq_pending() && intc.can_wake(0xA20, imask))
            || ((self.bus.cpg.mstpcr0 & (1 << 7)) == 0
                && self.bus.scif.is_irq_pending()
                && intc.can_wake(0xC00, imask))
        {
            return 1;
        }

        let cpu_hz = self.bus.cpg.cpu_hz();
        let pphi_hz = self.bus.cpg.pphi_hz();
        let mut best: u128 = max_cycles as u128;

        // TMU0..2 (clocked by Pphi)
        let mut tmu_mask = 0u8;
        for (i, &evt) in TMU_INT_EVENTS.iter().enumerate() {
            if intc.can_wake(evt, imask) {
                tmu_mask |= 1 << i;
            }
        }
        if tmu_mask != 0
            && let Some(pphi_needed) = self.bus.tmu.pphi_cycles_until_irq(tmu_mask)
        {
            let cyc = if pphi_needed == 0 {
                0
            } else if pphi_hz > 0 {
                (pphi_needed * (cpu_hz as u128))
                    .saturating_sub(self.pphi_acc as u128)
                    .div_ceil(pphi_hz as u128)
            } else {
                best
            };
            best = best.min(cyc);
        }

        // ETMU0..5 (clocked at 32.768 kHz)
        let mut etmu_mask = 0u8;
        for (i, &evt) in ETMU_INT_EVENTS.iter().enumerate() {
            if intc.can_wake(evt, imask) {
                etmu_mask |= 1 << i;
            }
        }
        if etmu_mask != 0
            && let Some(cyc) = self.bus.etmu.cycles_until_irq(etmu_mask, cpu_hz)
        {
            best = best.min(cyc);
        }

        // RTC (ATI 0xA80, PRI 0xAA0, CUI 0xAC0)
        let wake_alarm = intc.can_wake(0xA80, imask);
        let wake_periodic = intc.can_wake(0xAA0, imask);
        let wake_carry = intc.can_wake(0xAC0, imask);
        if (wake_alarm || wake_periodic || wake_carry)
            && let Some(cyc) =
                self.bus
                    .rtc
                    .cycles_until_irq(wake_alarm, wake_periodic, wake_carry, cpu_hz)
        {
            best = best.min(cyc);
        }

        // KEYSC (0xBE0: manual scan completion & held-key periodic scan)
        if intc.can_wake(0xBE0, imask)
            && let Some(cyc) = self.bus.keysc.cycles_until_irq(cpu_hz)
        {
            best = best.min(cyc as u128);
        }

        // HLE deadlines (GetKey/Bkey_GetKeyWait key or timeout, Sleep(ms), Timer_Install)
        if let Some(hle) = self.hle.as_ref()
            && let Some(cyc) = hle.cycles_until_wakeup(self.cpu.cycles)
        {
            best = best.min(cyc);
        }

        (best as u32).clamp(1, max_cycles)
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
        self.bus.sync_scif_irq();
        if self.bus.usb.is_irq_pending() {
            self.bus.intc.raise(0xA20); // USB 2.0 Function interrupt
        } else {
            self.bus.intc.clear(0xA20);
        }

        self.cpu.check_interrupt(&mut self.bus);
    }

    pub fn set_key(&mut self, row: u8, col: u8, pressed: bool) {
        let was_pressed = self.bus.keysc.is_key_pressed(row, col);
        self.bus.keysc.set_key(row, col, pressed);
        if pressed
            && !was_pressed
            && let Some(hle) = self.hle.as_mut()
        {
            hle.push_key_down(row, col);
        }
        // AC/ON (0, 0) also triggers external IRQ1 (INTREQ00 bit 6) and wakes CPU from SLEEP
        if pressed && row == 0 && col == 0 {
            self.bus.intc.trigger_irq1();
            if !self.hle_is_waiting() {
                self.cpu.sleeping = false;
            }
        }
    }

    pub fn clear_keys(&mut self) {
        self.bus.keysc.clear_all();
    }

    /// Updates USB VBUS attachment on both the USB controller and GPIO pin `0xA405_0162` bit 1,
    /// immediately syncing INTC `0xA20`.
    pub fn set_usb_vbus(&mut self, connected: bool) {
        self.bus.usb.set_vbus(connected);
        self.bus.gpio.set_usb_vbus_pin(connected);
        if self.bus.usb.is_irq_pending() {
            self.bus.intc.raise(0xA20);
        } else {
            self.bus.intc.clear(0xA20);
        }
    }

    /// Drains bytes transmitted out of SCIF0 (3-pin serial link TX) since the last call.
    pub fn scif_drain_tx(&mut self) -> Vec<u8> {
        self.bus.scif.drain_host_tx()
    }

    /// Injects externally received bytes into SCIF0 (3-pin serial link RX) and syncs INTC `0xC00`.
    pub fn scif_inject_rx(&mut self, bytes: &[u8]) {
        if (self.bus.cpg.mstpcr0 & (1 << 7)) == 0 {
            self.bus.scif.inject_host_rx(bytes);
        }
        self.bus.sync_scif_irq();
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

    /// Lists all active files and storage stats in `fls0` Storage Memory.
    pub fn fls0_list(&self) -> fls0::Fls0Listing {
        fls0::list_files(&self.bus.flash)
    }

    /// Lists all active files and storage stats in `fls0` as JSON.
    pub fn fls0_list_json(&self) -> String {
        fls0::listing_to_json(&self.fls0_list())
    }

    /// Reads an active file from `fls0` Storage Memory.
    pub fn fls0_read_file(&self, name: &str) -> Result<Vec<u8>, String> {
        fls0::read_file(&self.bus.flash, name)
    }

    /// Installs or replaces a file (`.g1a`, `.g1m`, `.g2m`, etc.) in `fls0` Storage Memory.
    pub fn fls0_write_file(
        &mut self,
        name: &str,
        data: &[u8],
    ) -> Result<fls0::InstallResult, String> {
        let res = fls0::write_file(
            &mut self.bus.flash,
            &mut self.bus.flash_dirty_sectors,
            name,
            data,
        )?;
        self.bus.icache.invalidate_all();
        self.bus.ocache.invalidate_all();
        Ok(res)
    }

    /// Deletes an active file from `fls0` Storage Memory.
    pub fn fls0_delete_file(&mut self, name: &str) -> Result<bool, String> {
        let deleted =
            fls0::delete_file(&mut self.bus.flash, &mut self.bus.flash_dirty_sectors, name)?;
        if deleted {
            self.bus.icache.invalidate_all();
            self.bus.ocache.invalidate_all();
        }
        Ok(deleted)
    }

    /// Compacts `fls0` Storage Memory, reclaiming space from deleted files.
    pub fn fls0_optimize(&mut self) -> Result<(), String> {
        fls0::optimize(&mut self.bus.flash, &mut self.bus.flash_dirty_sectors)?;
        self.bus.icache.invalidate_all();
        self.bus.ocache.invalidate_all();
        Ok(())
    }

    /// Fast-forwards emulation up to `max_frames` (at 60 Hz) until Casio OS reaches idle SLEEP
    /// with a lit LCD (e.g., Main Menu after reset). Returns true if idle was reached.
    pub fn boot_to_idle(&mut self, max_frames: u32) -> bool {
        let mut fb = [0u8; LCD_HEIGHT * LCD_VISIBLE_COLS];
        for _ in 0..max_frames {
            let cyc = self.cpu_hz() / 60;
            self.step_cycles(cyc);
            if self.cpu.sleeping && self.bus.lcd.is_on() {
                self.copy_framebuffer(&mut fb);
                let lit: u32 = fb.iter().map(|b| b.count_ones()).sum();
                if lit > 200 {
                    return true;
                }
            }
        }
        false
    }

    fn run_frames_internal(&mut self, frames: usize) {
        for _ in 0..frames {
            let cyc = self.cpu_hz() / 60;
            self.step_cycles(cyc);
        }
    }

    fn tap_key_internal(&mut self, key: (u8, u8), settle_frames: usize) {
        self.set_key(key.0, key.1, true);
        self.run_frames_internal(3);
        self.set_key(key.0, key.1, false);
        self.run_frames_internal(settle_frames);
    }

    /// Reboots Casio OS to Main Menu and launches an installed root `.g1a` add-in by filename.
    ///
    /// Casio fx-9860GII OS assigns Main Menu shortcut keys `H..=Z` to root `.g1a` files
    /// in their `fls0` directory order.
    pub fn launch_fls0_addin(&mut self, name: &str) -> Result<(), String> {
        if self.hle.is_some() {
            let bytes = self.fls0_read_file(name.trim())?;
            self.load_g1a(&bytes)?;
            return Ok(());
        }
        if self.using_test_rom {
            return Err("Load a calculator ROM before running .g1a add-ins.".to_string());
        }
        let listing = self.fls0_list();
        let target = name.trim();
        let root_addins: Vec<&fls0::Fls0FileEntry> = listing
            .files
            .iter()
            .filter(|f| f.folder.is_none() && f.addin.is_some())
            .collect();
        let idx = root_addins
            .iter()
            .position(|f| f.name.eq_ignore_ascii_case(target))
            .ok_or_else(|| {
                format!("Valid .g1a add-in '{target}' not found in Storage Memory root.")
            })?;

        // Casio fx-9860GII Main Menu has 16 built-in icons (4 rows × 4 cols: 1..9, A..G).
        // Add-ins 0..=4 map directly to non-digit shortcut keys H..=L; add-ins >= 5 use grid navigation.
        const DIRECT_SHORTCUTS: [(u8, u8); 5] = [
            (5, 5), // H (F<->D)
            (5, 4), // I (()
            (5, 3), // J ())
            (5, 2), // K (,)
            (5, 1), // L (->)
        ];
        const KEY_DOWN: (u8, u8) = (7, 2);
        const KEY_RIGHT: (u8, u8) = (7, 1);
        const KEY_EXE: (u8, u8) = (1, 2);

        self.reset();
        if !self.boot_to_idle(240) {
            return Err("Calculator ROM did not reach Main Menu after reset.".to_string());
        }
        self.run_frames_internal(10);
        if let Some(&shortcut) = DIRECT_SHORTCUTS.get(idx) {
            self.tap_key_internal(shortcut, 25);
        } else {
            let row = 4 + (idx / 4);
            let col = idx % 4;
            for _ in 0..row {
                self.tap_key_internal(KEY_DOWN, 5);
            }
            for _ in 0..col {
                self.tap_key_internal(KEY_RIGHT, 5);
            }
            self.tap_key_internal(KEY_EXE, 25);
        }
        Ok(())
    }

    /// Imports a root `.g1m`/`.g2m` file from `fls0` into Casio OS Main Memory via
    /// `MEMORY (F) -> F2 (Storage Mem) -> F1 (SEL) -> F2 (COPY)`.
    ///
    /// If `open_prgm` is true and the file contains at least one `PROGRAM` item, navigates
    /// directly to `PRGM (B)` afterward so the user can immediately run it.
    pub fn import_fls0_g1m(&mut self, name: &str, open_prgm: bool) -> Result<(), String> {
        if self.using_test_rom {
            return Err("Load a calculator ROM before importing .g1m files.".to_string());
        }
        let listing = self.fls0_list();
        let target = name.trim();
        let entry = listing
            .files
            .iter()
            .find(|f| f.folder.is_none() && f.name.eq_ignore_ascii_case(target))
            .ok_or_else(|| format!("File '{target}' not found in Storage Memory root."))?;
        let has_program = entry
            .g1m_items
            .iter()
            .any(|it| it.object_type.eq_ignore_ascii_case("PROGRAM"));

        // Casio OS Storage Memory lists root folders first (alphabetically), then root files (alphabetically, ASCII case-insensitive).
        let mut folders = listing.root_folders.clone();
        folders.sort_by_key(|a| a.to_ascii_uppercase());
        folders.dedup_by(|a, b| a.eq_ignore_ascii_case(b));

        let mut root_files: Vec<&str> = listing
            .files
            .iter()
            .filter(|f| f.folder.is_none())
            .map(|f| f.name.as_str())
            .collect();
        root_files.sort_by_key(|a| a.to_ascii_uppercase());

        let file_row = root_files
            .iter()
            .position(|f| f.eq_ignore_ascii_case(target))
            .ok_or_else(|| format!("File '{target}' not found in root Storage Memory."))?;
        let total_downs = folders.len() + file_row;

        const KEY_MENU: (u8, u8) = (8, 3);
        const KEY_F: (u8, u8) = (6, 1); // MEMORY
        const KEY_B: (u8, u8) = (6, 5); // PRGM
        const KEY_F1: (u8, u8) = (9, 6);
        const KEY_F2: (u8, u8) = (9, 5);
        const KEY_DOWN: (u8, u8) = (7, 2);
        const KEY_EXIT: (u8, u8) = (7, 3);

        self.reset();
        if !self.boot_to_idle(240) {
            return Err("Calculator ROM did not reach Main Menu after reset.".to_string());
        }
        self.run_frames_internal(10);

        // Open MEMORY (F) -> F2 (Storage Mem)
        self.tap_key_internal(KEY_F, 15);
        self.tap_key_internal(KEY_F2, 15);

        // Move highlight to target row
        for _ in 0..total_downs {
            self.tap_key_internal(KEY_DOWN, 5);
        }
        // F1 (SEL) -> F2 (COPY)
        self.tap_key_internal(KEY_F1, 10);
        self.tap_key_internal(KEY_F2, 20);
        // If Casio OS prompts "Overwrite? F1:Yes F6:No" (for each existing item), press F1 a few times safely
        // (on the "Complete! Press:[EXIT]" dialog, F1 is ignored while EXIT dismisses it).
        let overwrite_presses = entry.g1m_items.len().clamp(1, 16);
        for _ in 0..overwrite_presses {
            self.tap_key_internal(KEY_F1, 10);
        }
        self.tap_key_internal(KEY_EXIT, 12);
        self.tap_key_internal(KEY_MENU, 15);

        if open_prgm && has_program {
            self.tap_key_internal(KEY_B, 15);
        }
        Ok(())
    }

    /// Returns whether virtual USB VBUS is currently attached to the emulated calculator.
    pub fn is_usb_vbus(&self) -> bool {
        self.bus.usb.vbus_connected
    }

    /// Attaches virtual USB (if needed), enumerates the emulated calculator, and returns JSON metadata.
    pub fn usb_enumerate_json(&mut self) -> Result<String, String> {
        usb_host::usb_enumerate_json(self)
    }

    /// Queries Casio Protocol 7.00 device information over the emulated USB link and returns JSON.
    pub fn usb_p7_device_info_json(&mut self) -> Result<String, String> {
        usb_host::usb_p7_device_info_json(self)
    }

    /// Sends a file into the emulated calculator over USB Protocol 7.00 (e.g. `fls0` Storage Memory).
    pub fn usb_p7_send_file(
        &mut self,
        storage: &str,
        filename: &str,
        data: &[u8],
    ) -> Result<String, String> {
        usb_host::usb_p7_send_file(self, storage, filename, data)
    }

    /// Queries USB Mass Storage (BOT/SCSI) inquiry and capacity over the emulated USB link.
    pub fn usb_msc_info_json(&mut self) -> Result<String, String> {
        usb_host::usb_msc_info_json(self)
    }

    /// Reads sectors from an emulated USB Mass Storage device via SCSI `READ(10)`.
    pub fn usb_msc_read_sectors(&mut self, lba: u32, count: u16) -> Result<Vec<u8>, String> {
        usb_host::usb_msc_read_sectors(self, lba, count)
    }

    /// Writes sectors to an emulated USB Mass Storage device via SCSI `WRITE(10)`.
    pub fn usb_msc_write_sectors(&mut self, lba: u32, data: &[u8]) -> Result<(), String> {
        usb_host::usb_msc_write_sectors(self, lba, data)
    }

    /// Lists all Casio OS Main Memory (MCS) directories and items directly from live RAM.
    pub fn mainmem_list(&self) -> mainmem::MainMemListing {
        mainmem::list_main_memory(&self.bus.ram)
    }

    /// Lists all Casio OS Main Memory (MCS) items as JSON, including BASIC/List/Matrix previews.
    pub fn mainmem_list_json(&self) -> String {
        mainmem::listing_to_json(&self.mainmem_list())
    }

    /// Exports a single Main Memory (MCS) item directly from RAM as a `.g1m` container.
    pub fn mainmem_export_item_g1m(&self, dir: &str, name: &str) -> Result<Vec<u8>, String> {
        mainmem::export_item_g1m(&self.bus.ram, dir, name)
    }

    /// Exports all exportable Main Memory (MCS) items directly from RAM into a `.g1m` backup.
    pub fn mainmem_export_all_g1m(&self) -> Result<Vec<u8>, String> {
        mainmem::export_all_g1m(&self.bus.ram)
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

    #[test]
    fn usb_vbus_syncs_gpio_pin_and_intc_and_rtc_imr10_bits_match_sh7305() {
        let mut m = Machine::new();
        assert_eq!(m.bus.read8(0xA405_0162).unwrap(), 0x08);
        // Software writes to external board input port 0xA405_0162 must not clobber VBUS pin readback
        m.bus.write8(0xA405_0162, 0xFF).unwrap();
        assert_eq!(m.bus.read8(0xA405_0162).unwrap(), 0x08);

        // Enable USB VBSE IRQ and attach VBUS -> updates GPIO pin to 0x0A and raises INTC 0xA20 immediately
        m.bus.write16(0xA4D8_0000, 0x0411).unwrap();
        m.bus.write16(0xA4D8_0030, 0x8000).unwrap();
        m.set_usb_vbus(true);
        assert_eq!(m.bus.read8(0xA405_0162).unwrap(), 0x0A);
        assert!(m.bus.intc.pending.contains_key(&0xA20));
        m.set_usb_vbus(false);
        assert_eq!(m.bus.read8(0xA405_0162).unwrap(), 0x08);

        // RTC IMR10 mapping on SH7305: bit 2 = ATI (0xA80), bit 1 = PRI (0xAA0), bit 0 = CUI (0xAC0)
        m.bus.write16(0xA408_0028, 0x5000).unwrap(); // IPRK RTC prio 5
        m.bus.intc.raise(0xA80);
        m.bus.intc.raise(0xAC0);
        assert_eq!(m.bus.intc.highest_pending(0), None);
        // Unmask bit 0 (CUI) -> only 0xAC0 becomes active
        m.bus.write8(0xA408_00E8, 0x01).unwrap();
        assert_eq!(m.bus.intc.highest_pending(0).map(|p| p.intevt), Some(0xAC0));
        // Mask bit 0, unmask bit 2 (ATI) -> only 0xA80 becomes active
        m.bus.write8(0xA408_00A8, 0x01).unwrap();
        m.bus.write8(0xA408_00E8, 0x04).unwrap();
        assert_eq!(m.bus.intc.highest_pending(0).map(|p| p.intevt), Some(0xA80));
    }

    /// Helper: prepares a machine sitting in `SLEEP` with `VBR = 0x8800_1000` and a `NOP` at `VBR+0x600`.
    fn sleeping_machine() -> Machine {
        let mut m = Machine::new();
        // Place SLEEP (0x001B) + NOP at 0x8800_0000 and NOP at VBR+0x600 (0x8800_1600)
        m.bus.write16(0x8800_0000, 0x001B).unwrap();
        m.bus.write16(0x8800_0002, 0x0009).unwrap();
        m.bus.write16(0x8800_1600, 0x0009).unwrap();
        m.cpu.pc = 0x8800_0000;
        m.cpu.vbr = 0x8800_1000;
        m.cpu.set_sr(0x4000_0000); // MD=1, BL=0, IMASK=0
        m.step_instruction(); // execute SLEEP
        assert!(m.cpu.sleeping);
        m
    }

    #[test]
    fn sleep_jump_jumps_full_budget_when_no_wakeable_irq_exists() {
        let mut m = sleeping_machine();
        // Start TMU0 with UNIE=1, but leave it masked in INTC -> must NOT shorten sleep jump
        m.bus.write32(0xA449_0008, 100).unwrap();
        m.bus.write32(0xA449_000C, 5).unwrap();
        m.bus.write16(0xA449_0010, 1 << 5).unwrap(); // Pphi/4, UNIE=1
        m.bus.write8(0xA449_0004, 1).unwrap();

        assert_eq!(m.cycles_until_sleep_wakeup(1_000_000), 1_000_000);
        let start_cycles = m.cpu.cycles;
        m.step_cycles(1_000_000);
        assert!(m.cpu.sleeping);
        assert_eq!(m.cpu.cycles - start_cycles, 1_000_000);
        // Timer still ticked properly during the single large jump
        assert_ne!(m.bus.read16(0xA449_0010).unwrap() & (1 << 8), 0);
    }

    #[test]
    fn sleep_jump_wakes_on_exact_tmu_and_etmu_cycles() {
        // --- TMU0 exact wakeup (with non-zero pphi_acc) ---
        let mut m = sleeping_machine();
        m.bus.write16(0xA408_0000, 0x5000).unwrap(); // IPRA TMU0 prio 5
        m.bus.write8(0xA408_00D0, 1 << 4).unwrap(); // IMCR4 unmask TMU0
        m.bus.write32(0xA449_0008, 500).unwrap();
        m.bus.write32(0xA449_000C, 123).unwrap();
        m.bus.write16(0xA449_0010, (1 << 5) | 1).unwrap(); // Pphi/16, UNIE=1
        m.bus.write8(0xA449_0004, 1).unwrap();

        let exact = m.cycles_until_sleep_wakeup(10_000_000);
        assert!(exact > 1 && exact < 10_000_000);

        let mut before = m.clone();
        before.step_cycles(exact - 1);
        assert!(
            before.cpu.sleeping,
            "must still sleep 1 cycle before TMU0 underflow"
        );

        m.step_cycles(exact);
        assert!(!m.cpu.sleeping, "must wake on exact TMU0 underflow cycle");
        assert_eq!(m.bus.intevt, 0x400);
        assert_eq!(m.cpu.pc, 0x8800_1600);

        // --- ETMU3 exact wakeup ---
        let mut m2 = sleeping_machine();
        m2.bus.write16(0xA408_0010, 0x0060).unwrap(); // ETMU3 (0x900) prio 6
        m2.bus.write8(0xA408_00C8, 1 << 0).unwrap(); // IMCR2 unmask ETMU3
        m2.bus.write32(0xA44D_0094, 50).unwrap();
        m2.bus.write32(0xA44D_0098, 17).unwrap();
        m2.bus.write8(0xA44D_009C, 0x01).unwrap(); // UNIE=1
        m2.bus.write8(0xA44D_0090, 0x01).unwrap(); // start

        let exact2 = m2.cycles_until_sleep_wakeup(10_000_000);
        assert!(exact2 > 1 && exact2 < 10_000_000);

        let mut before2 = m2.clone();
        before2.step_cycles(exact2 - 1);
        assert!(
            before2.cpu.sleeping,
            "must still sleep 1 cycle before ETMU3 underflow"
        );

        m2.step_cycles(exact2);
        assert!(!m2.cpu.sleeping, "must wake on exact ETMU3 underflow cycle");
        assert_eq!(m2.bus.intevt, 0x900);
        assert_eq!(m2.cpu.pc, 0x8800_1600);
    }

    #[test]
    fn sleep_jump_wakes_on_exact_rtc_periodic_carry_and_alarm_cycles() {
        // Test every RTC periodic divider PES = 1..=7
        for pes in 1u8..=7 {
            let mut m = sleeping_machine();
            m.bus.rtc.set_datetime(2026, 6, 15, 1, 8, 30, 0);
            m.bus.write16(0xA408_0028, 0x5000).unwrap(); // IPRK RTC prio 5
            m.bus.write8(0xA408_00E8, 0x02).unwrap(); // IMCR10 bit 1 = PRI (0xAA0)
            m.bus.write8(0xA413_FEDE, (pes << 4) | 0x01).unwrap(); // RCR2: PES + START

            let exact = m.cycles_until_sleep_wakeup(100_000_000);
            assert!(exact > 1 && exact < 100_000_000, "PES={pes} exact={exact}");

            let mut before = m.clone();
            before.step_cycles(exact - 1);
            assert!(
                before.cpu.sleeping,
                "PES={pes}: must still sleep 1 cycle early"
            );

            m.step_cycles(exact);
            assert!(!m.cpu.sleeping, "PES={pes}: must wake on exact cycle");
            assert_eq!(m.bus.intevt, 0xAA0);
        }

        // Test RTC alarm set 2 seconds ahead
        let mut m = sleeping_machine();
        m.bus.rtc.set_datetime(2026, 6, 15, 1, 8, 30, 10);
        m.bus.write16(0xA408_0028, 0x5000).unwrap(); // IPRK RTC prio 5
        m.bus.write8(0xA408_00E8, 0x04).unwrap(); // IMCR10 bit 2 = ATI (0xA80)
        m.bus.write8(0xA413_FED0, 0x80 | 0x12).unwrap(); // RSECAR = 12s, ENB=1
        m.bus.write8(0xA413_FEDC, 0x08).unwrap(); // RCR1: AIE=1

        let two_secs = m.cpu_hz() * 2;
        let mut before = m.clone();
        before.step_cycles(two_secs - 1);
        assert!(
            before.cpu.sleeping,
            "must still sleep 1 cycle before RTC alarm"
        );

        m.step_cycles(two_secs);
        assert!(!m.cpu.sleeping, "must wake on exact RTC alarm cycle");
        assert_eq!(m.bus.intevt, 0xA80);
        assert_eq!(m.bus.rtc.sec, 12);
    }

    #[test]
    fn sleep_jump_wakes_immediately_on_key_and_exact_on_keysc_scan() {
        // 1. Key pressed while sleeping wakes after 1 cycle
        let mut m = sleeping_machine();
        m.bus.write16(0xA408_0014, 0x8000).unwrap(); // IPRF KEYSC prio 8
        m.bus.write8(0xA408_00D4, 0x80).unwrap(); // IMCR5 unmask KEYSC (0xBE0)
        m.bus.write16(0xA44B_0014, 0x0800).unwrap(); // KIUINTREG enable first-key-down
        m.set_key(1, 2, true); // EXE

        assert_eq!(m.cycles_until_sleep_wakeup(1_000_000), 1);
        m.step_cycles(1);
        assert!(!m.cpu.sleeping);
        assert_eq!(m.bus.intevt, 0xBE0);

        // 2. Manual scan completion wakes on exact cycle 512
        let mut m2 = sleeping_machine();
        m2.bus.write16(0xA408_0014, 0x8000).unwrap();
        m2.bus.write8(0xA408_00D4, 0x80).unwrap();
        m2.bus.write16(0xA44B_000C, 0x8000).unwrap(); // KIUCNTREG enable
        m2.bus.write16(0xA44B_0014, 0x02FF).unwrap(); // clear flags, enable scan-complete (bit 9)
        m2.bus.write16(0xA44B_0010, 0x0800).unwrap(); // trigger forced scan (512 cycles)

        assert_eq!(m2.cycles_until_sleep_wakeup(1_000_000), 512);
        let mut before = m2.clone();
        before.step_cycles(511);
        assert!(before.cpu.sleeping);
        m2.step_cycles(512);
        assert!(!m2.cpu.sleeping);
        assert_eq!(m2.bus.intevt, 0xBE0);
    }
}
