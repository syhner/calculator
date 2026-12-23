//! WebAssembly bindings exposing the SH7305 emulator to the browser frontend.

use sh7305::Machine;
use sh7305::lcd::{LCD_HEIGHT, LCD_VISIBLE_COLS};
use sh7305::rom_dumper::{DUMPER_FLASH_SIZE, DUMPER_LOAD_ADDR, build_rom_dumper_stub};
use wasm_bindgen::prelude::*;

/// Returns the read-only SH-4A ROM dumper stub loaded into RAM via Casio Protocol 7.00 `0x56`.
#[wasm_bindgen]
pub fn rom_dumper_stub() -> Vec<u8> {
    build_rom_dumper_stub()
}

/// Uncached P2 RAM load/start address for `rom_dumper_stub()`.
#[wasm_bindgen]
pub fn rom_dumper_load_addr() -> u32 {
    DUMPER_LOAD_ADDR
}

/// Expected NOR flash ROM size in bytes (4 MiB for SH7305 fx-9860GII).
#[wasm_bindgen]
pub fn rom_dumper_flash_size() -> u32 {
    DUMPER_FLASH_SIZE
}

/// Lists all Casio BASIC `PROGRAM` objects inside a `.g1m`/`.g2m` container as JSON.
#[wasm_bindgen]
pub fn g1m_list_programs_json(g1m: &[u8]) -> String {
    sh7305::basic::g1m_list_programs_json(g1m)
}

/// Extracts and detokenizes a named Casio BASIC `PROGRAM` from a `.g1m`/`.g2m` container.
#[wasm_bindgen]
pub fn g1m_extract_program(g1m: &[u8], prog_name: &str) -> Result<String, JsValue> {
    sh7305::basic::g1m_extract_program(g1m, prog_name).map_err(|e| JsValue::from_str(&e))
}

/// Builds a standalone `.g1m` file containing a single tokenized Casio BASIC `PROGRAM`.
#[wasm_bindgen]
pub fn g1m_build_program(prog_name: &str, source: &str) -> Result<Vec<u8>, JsValue> {
    sh7305::basic::g1m_build_program(prog_name, source).map_err(|e| JsValue::from_str(&e))
}

/// Replaces a named `PROGRAM` inside an existing `.g1m`/`.g2m` container, preserving all other items.
#[wasm_bindgen]
pub fn g1m_replace_program(g1m: &[u8], prog_name: &str, source: &str) -> Result<Vec<u8>, JsValue> {
    sh7305::basic::g1m_replace_program(g1m, prog_name, source).map_err(|e| JsValue::from_str(&e))
}

#[wasm_bindgen]
pub struct Emulator {
    machine: Machine,
    framebuffer: [u8; LCD_HEIGHT * LCD_VISIBLE_COLS],
}

#[wasm_bindgen]
impl Emulator {
    #[wasm_bindgen(constructor)]
    pub fn new() -> Self {
        let mut machine = Machine::new();
        machine.load_test_rom();
        Self {
            machine,
            framebuffer: [0; LCD_HEIGHT * LCD_VISIBLE_COLS],
        }
    }

    pub fn load_rom(&mut self, data: &[u8]) {
        self.machine.load_rom(data);
    }

    pub fn load_test_rom(&mut self) {
        self.machine.load_test_rom();
    }

    /// Loads and boots a `.g1a` add-in directly using the clean-room HLE Casio OS syscall layer
    /// (no Casio ROM required). Returns JSON metadata `{ internal_name, version, date }`.
    pub fn load_g1a(&mut self, data: &[u8]) -> Result<String, JsValue> {
        let meta = self
            .machine
            .load_g1a(data)
            .map_err(|e| JsValue::from_str(&e))?;
        let esc = |s: &str| {
            s.replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\n', "\\n")
        };
        Ok(format!(
            "{{\"internal_name\":\"{}\",\"version\":\"{}\",\"date\":\"{}\"}}",
            esc(&meta.internal_name),
            esc(&meta.version),
            esc(&meta.date)
        ))
    }

    pub fn is_hle_mode(&self) -> bool {
        self.machine.is_hle_mode()
    }

    pub fn hle_unhandled_syscalls_json(&self) -> String {
        self.machine
            .hle
            .as_ref()
            .map_or_else(|| "{}".to_string(), |h| h.unhandled_syscalls_json())
    }

    pub fn reset(&mut self) {
        self.machine.reset();
    }

    pub fn step_cycles(&mut self, cycles: u32) -> u32 {
        self.machine.step_cycles(cycles)
    }

    /// Runs up to `cycles` while honoring active breakpoints, watchpoints, break-on-event
    /// flags, and trace capture. Returns a non-empty stop reason string if execution paused.
    pub fn step_cycles_debug(&mut self, cycles: u32) -> String {
        let (_, reason) = self.machine.run_cycles_debug(cycles);
        reason.describe()
    }

    pub fn step_instruction(&mut self) -> u32 {
        self.machine.step_instruction()
    }

    pub fn step_instruction_debug(&mut self) -> String {
        let (_, reason) = self.machine.step_instruction_debug();
        reason.describe()
    }

    pub fn step_over(&mut self, max_cycles: u32) -> String {
        let (_, reason) = self.machine.step_over(max_cycles);
        reason.describe()
    }

    pub fn step_out(&mut self, max_cycles: u32) -> String {
        let (_, reason) = self.machine.step_out(max_cycles);
        reason.describe()
    }

    pub fn run_to(&mut self, addr: u32, max_cycles: u32) -> String {
        let (_, reason) = self.machine.run_to(addr, max_cycles);
        reason.describe()
    }

    pub fn step_frame(&mut self, max_cycles: u32) -> String {
        let (_, reason) = self.machine.step_frame(max_cycles);
        reason.describe()
    }

    pub fn poke_memory(&mut self, addr: u32, value: u8) -> bool {
        self.machine.bus.poke8(addr, value)
    }

    pub fn set_register(&mut self, name: &str, value: u32) -> bool {
        self.machine.set_register(name, value)
    }

    pub fn toggle_breakpoint(&mut self, addr: u32) -> bool {
        self.machine.toggle_breakpoint(addr)
    }

    pub fn add_breakpoint(&mut self, addr: u32) {
        self.machine.add_breakpoint(addr);
    }

    pub fn remove_breakpoint(&mut self, addr: u32) {
        self.machine.remove_breakpoint(addr);
    }

    pub fn clear_breakpoints(&mut self) {
        self.machine.clear_breakpoints();
    }

    pub fn add_watchpoint(&mut self, addr: u32, len: u32, on_read: bool, on_write: bool) {
        self.machine.add_watchpoint(addr, len, on_read, on_write);
    }

    pub fn remove_watchpoint(&mut self, index: usize) {
        self.machine.remove_watchpoint(index);
    }

    pub fn clear_watchpoints(&mut self) {
        self.machine.clear_watchpoints();
    }

    pub fn set_break_flags(
        &mut self,
        illegal: bool,
        exception: bool,
        interrupt: bool,
        syscall: bool,
    ) {
        self.machine.debug.break_on_illegal = illegal;
        self.machine.debug.break_on_exception = exception;
        self.machine.debug.break_on_interrupt = interrupt;
        self.machine.debug.break_on_syscall = syscall;
    }

    pub fn set_trace_enabled(&mut self, enabled: bool) {
        self.machine.debug.trace_enabled = enabled;
    }

    pub fn clear_trace(&mut self) {
        self.machine.debug.clear_trace();
    }

    pub fn clear_mmio_log(&mut self) {
        self.machine.bus.clear_mmio_log();
    }

    pub fn set_profiler_enabled(&mut self, enabled: bool) {
        self.machine.set_profiler_enabled(enabled);
    }

    pub fn is_profiler_enabled(&self) -> bool {
        self.machine.is_profiler_enabled()
    }

    pub fn reset_profiler(&mut self) {
        self.machine.reset_profiler();
    }

    pub fn profiler_snapshot_json(&self, top_n: usize) -> String {
        self.machine.profiler_snapshot_json(top_n)
    }

    pub fn debug_cpu_json(&self) -> String {
        self.machine.debug_cpu_json()
    }

    pub fn debug_disasm_json(&self, center: u32, before: usize, after: usize) -> String {
        self.machine.debug_disasm_json(center, before, after)
    }

    pub fn debug_memory_json(&self, addr: u32, len: usize) -> String {
        self.machine.debug_memory_json(addr, len)
    }

    pub fn debug_hardware_json(&self) -> String {
        self.machine.debug_hardware_json()
    }

    pub fn debug_breaks_json(&self) -> String {
        self.machine.debug_breaks_json()
    }

    pub fn debug_trace_json(&self) -> String {
        self.machine.debug_trace_json()
    }

    pub fn debug_mmio_json(&self) -> String {
        self.machine.debug_mmio_json()
    }

    pub fn set_key(&mut self, row: u8, col: u8, pressed: bool) {
        self.machine.set_key(row, col, pressed);
    }

    pub fn clear_keys(&mut self) {
        self.machine.clear_keys();
    }

    pub fn is_using_test_rom(&self) -> bool {
        self.machine.using_test_rom
    }

    pub fn is_lcd_on(&self) -> bool {
        self.machine.bus.lcd.is_on()
    }

    pub fn is_backlight_on(&self) -> bool {
        self.machine.is_backlight_on()
    }

    pub fn lcd_contrast(&self) -> u8 {
        self.machine.bus.lcd.contrast()
    }

    pub fn take_lcd_dirty(&mut self) -> bool {
        self.machine.bus.lcd.take_dirty()
    }

    /// Returns the 1024-byte packed 128x64 monochrome framebuffer (MSB = leftmost pixel).
    pub fn framebuffer(&mut self) -> Vec<u8> {
        self.machine.copy_framebuffer(&mut self.framebuffer);
        self.framebuffer.to_vec()
    }

    pub fn pc(&self) -> u32 {
        self.machine.cpu.pc
    }

    pub fn sr(&self) -> u32 {
        self.machine.cpu.sr
    }

    pub fn pr(&self) -> u32 {
        self.machine.cpu.pr
    }

    pub fn vbr(&self) -> u32 {
        self.machine.cpu.vbr
    }

    pub fn gbr(&self) -> u32 {
        self.machine.cpu.gbr
    }

    pub fn cycles(&self) -> f64 {
        self.machine.cpu.cycles as f64
    }

    pub fn cpu_hz(&self) -> u32 {
        self.machine.cpu_hz()
    }

    pub fn registers(&self) -> Vec<u32> {
        self.machine.cpu.r.to_vec()
    }

    pub fn peek_memory(&self, addr: u32, len: usize) -> Vec<u8> {
        let clamped = len.min(4096);
        (0..clamped)
            .map(|i| self.machine.bus.peek8(addr.wrapping_add(i as u32)))
            .collect()
    }

    pub fn disassemble(&self, addr: u32, count: usize) -> String {
        self.machine
            .disassemble_at(addr, count.min(64))
            .into_iter()
            .map(|(pc, op, text)| format!("{pc:08X}: {op:04X}  {text}"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn mmio_log(&self) -> String {
        self.machine.bus.mmio_log_lines().join("\n")
    }

    pub fn last_illegal(&self) -> String {
        match self.machine.cpu.last_illegal {
            Some((pc, op)) => format!("0x{pc:08X}: 0x{op:04X}"),
            None => String::new(),
        }
    }

    pub fn export_ram(&self) -> Vec<u8> {
        self.machine.export_ram().to_vec()
    }

    pub fn import_ram(&mut self, data: &[u8]) {
        self.machine.import_ram(data);
    }

    pub fn export_flash(&self) -> Vec<u8> {
        self.machine.export_flash().to_vec()
    }

    pub fn take_flash_dirty(&mut self) -> bool {
        self.machine.take_flash_dirty() != 0
    }

    pub fn fls0_list_json(&self) -> String {
        self.machine.fls0_list_json()
    }

    pub fn fls0_write_file(&mut self, name: &str, data: &[u8]) -> Result<String, JsValue> {
        self.machine
            .fls0_write_file(name, data)
            .map(|r| sh7305::fls0::install_result_to_json(&r))
            .map_err(|e| JsValue::from_str(&e))
    }

    pub fn fls0_read_file(&self, name: &str) -> Result<Vec<u8>, JsValue> {
        self.machine
            .fls0_read_file(name)
            .map_err(|e| JsValue::from_str(&e))
    }

    pub fn fls0_delete_file(&mut self, name: &str) -> Result<bool, JsValue> {
        self.machine
            .fls0_delete_file(name)
            .map_err(|e| JsValue::from_str(&e))
    }

    pub fn fls0_optimize(&mut self) -> Result<(), JsValue> {
        self.machine
            .fls0_optimize()
            .map_err(|e| JsValue::from_str(&e))
    }

    pub fn boot_to_idle(&mut self, max_frames: u32) -> bool {
        self.machine.boot_to_idle(max_frames)
    }

    pub fn launch_fls0_addin(&mut self, name: &str) -> Result<(), JsValue> {
        self.machine
            .launch_fls0_addin(name)
            .map_err(|e| JsValue::from_str(&e))
    }

    pub fn import_fls0_g1m(&mut self, name: &str, open_prgm: bool) -> Result<(), JsValue> {
        self.machine
            .import_fls0_g1m(name, open_prgm)
            .map_err(|e| JsValue::from_str(&e))
    }

    pub fn export_state(&self) -> Vec<u8> {
        self.machine.export_state()
    }

    pub fn import_state(&mut self, data: &[u8]) -> bool {
        self.machine.import_state(data).is_ok()
    }

    pub fn scif_drain_tx(&mut self) -> Vec<u8> {
        self.machine.scif_drain_tx()
    }

    pub fn scif_inject_rx(&mut self, bytes: &[u8]) {
        self.machine.scif_inject_rx(bytes);
    }

    pub fn set_usb_vbus(&mut self, connected: bool) {
        self.machine.set_usb_vbus(connected);
    }

    pub fn is_usb_vbus(&self) -> bool {
        self.machine.is_usb_vbus()
    }

    pub fn usb_enumerate_json(&mut self) -> Result<String, JsValue> {
        self.machine
            .usb_enumerate_json()
            .map_err(|e| JsValue::from_str(&e))
    }

    pub fn usb_p7_device_info_json(&mut self) -> Result<String, JsValue> {
        self.machine
            .usb_p7_device_info_json()
            .map_err(|e| JsValue::from_str(&e))
    }

    pub fn usb_p7_send_file(
        &mut self,
        storage: &str,
        filename: &str,
        data: &[u8],
    ) -> Result<String, JsValue> {
        self.machine
            .usb_p7_send_file(storage, filename, data)
            .map_err(|e| JsValue::from_str(&e))
    }

    pub fn usb_msc_info_json(&mut self) -> Result<String, JsValue> {
        self.machine
            .usb_msc_info_json()
            .map_err(|e| JsValue::from_str(&e))
    }

    pub fn usb_msc_read_sectors(&mut self, lba: u32, count: u16) -> Result<Vec<u8>, JsValue> {
        self.machine
            .usb_msc_read_sectors(lba, count)
            .map_err(|e| JsValue::from_str(&e))
    }

    pub fn usb_msc_write_sectors(&mut self, lba: u32, data: &[u8]) -> Result<(), JsValue> {
        self.machine
            .usb_msc_write_sectors(lba, data)
            .map_err(|e| JsValue::from_str(&e))
    }

    pub fn mainmem_list_json(&self) -> String {
        self.machine.mainmem_list_json()
    }

    pub fn mainmem_export_item_g1m(&self, dir: &str, name: &str) -> Result<Vec<u8>, JsValue> {
        self.machine
            .mainmem_export_item_g1m(dir, name)
            .map_err(|e| JsValue::from_str(&e))
    }

    pub fn mainmem_export_all_g1m(&self) -> Result<Vec<u8>, JsValue> {
        self.machine
            .mainmem_export_all_g1m()
            .map_err(|e| JsValue::from_str(&e))
    }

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
        self.machine
            .set_rtc_datetime(year, month, day, weekday, hour, min, sec);
    }
}

impl Default for Emulator {
    fn default() -> Self {
        Self::new()
    }
}
