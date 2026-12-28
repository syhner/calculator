//! SH7305 memory bus, address translation (P0..P4 + 64-entry UTLB),
//! NOR flash, RAM, on-chip memories, and MMIO peripheral routing.

mod flash;
mod mmio;
mod mmu;

use std::collections::{BTreeMap, VecDeque};

use crate::bcd::Bcd;
use crate::cache::{CACHE_LINE_BYTES, Cache, CacheMem};
use crate::cmt::Cmt;
use crate::cpg::Cpg;
use crate::etmu::{ETMU_INT_EVENTS, Etmu};
use crate::fls0::FLS0_START;
use crate::gpio::Gpio;
use crate::intc::Intc;
use crate::keysc::Keysc;
use crate::lcd::Lcd;
use crate::rom_dumper::crc32_ieee;
use crate::rtc::Rtc;
use crate::scif::Scif;
use crate::tmu::{TMU_INT_EVENTS, Tmu};
use crate::usb::Usb;

pub(crate) use flash::FlashState;
pub use mmu::TlbEntry;

struct BusBacking<'a> {
    flash: &'a [u8],
    ram: &'a mut [u8],
}

impl CacheMem for BusBacking<'_> {
    #[inline]
    fn read_line(&self, line_paddr: u32, dst: &mut [u8; CACHE_LINE_BYTES]) {
        Bus::fill_cache_line(self.flash, self.ram, line_paddr, dst);
    }
    #[inline]
    fn write_line(&mut self, line_paddr: u32, src: &[u8; CACHE_LINE_BYTES]) {
        Bus::flush_cache_line(self.ram, line_paddr, src);
    }
}

pub const FLASH_SIZE: usize = 4 * 1024 * 1024; // 4 MiB NOR Flash
pub const RAM_SIZE: usize = 512 * 1024; // 512 KiB Main RAM
pub const XRAM_SIZE: usize = 8 * 1024;
pub const YRAM_SIZE: usize = 8 * 1024;
pub const ILRAM_SIZE: usize = 16 * 1024;
pub const RSRAM_SIZE: usize = 16 * 1024;

/// Watchpoint configured by the debugger for data reads and/or writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Watchpoint {
    pub addr: u32,
    pub len: u32,
    pub on_read: bool,
    pub on_write: bool,
}

/// Recorded watchpoint hit produced during a bus read or write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatchHit {
    pub pc: u32,
    pub addr: u32,
    pub size: u8,
    pub is_write: bool,
    pub value: u32,
}

/// Structured unhandled MMIO access record for the debugger log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MmioLogEntry {
    pub is_write: bool,
    pub size: u8,
    pub addr: u32,
    pub value: u32,
    pub pc: u32,
    pub count: u32,
}

impl MmioLogEntry {
    pub fn format_line(&self) -> String {
        let rw = if self.is_write { 'W' } else { 'R' };
        let bits = self.size * 8;
        let val = match self.size {
            1 => format!("0x{:02X}", self.value & 0xFF),
            2 => format!("0x{:04X}", self.value & 0xFFFF),
            _ => format!("0x{:08X}", self.value),
        };
        let suffix = if self.count > 1 {
            format!("  (x{})", self.count)
        } else {
            String::new()
        };
        format!(
            "{rw}{bits:<2} 0x{:08X} = {val:<10} @ PC=0x{:08X}{suffix}",
            self.addr, self.pc
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BusError {
    TlbMiss { addr: u32, is_write: bool },
    TlbProtection { addr: u32, is_write: bool },
    InitialPageWrite { addr: u32 },
    AddressError { addr: u32, is_write: bool },
}

/// Optional hardware-access recorder for auditing unimplemented MMIO/bus traffic.
#[derive(Clone, Default, Debug)]
pub struct MmioAudit {
    /// `(is_write, width_bytes, addr) -> (count, last_value)`
    pub unhandled: BTreeMap<(bool, u8, u32), (u64, u32)>,
    /// Recorded CPG writes `(addr, value)` in chronological order (capped).
    pub cpg_writes: Vec<(u32, u32)>,
    /// Recorded LCD register operations `(is_read, reg_sel, value)` (first 256).
    pub lcd_ops: Vec<(bool, u8, u8)>,
    /// Recorded DMAC channel triggers `(chcr_addr, sar, dar, tcr, chcr)`.
    pub dmac_ops: Vec<(u32, u32, u32, u32, u32)>,
}

impl MmioAudit {
    pub(super) fn record_unhandled(&mut self, is_write: bool, width: u8, addr: u32, value: u32) {
        let e = self
            .unhandled
            .entry((is_write, width, addr))
            .or_insert((0, 0));
        e.0 += 1;
        e.1 = value;
        if is_write && (0xA415_0000..0xA415_0100).contains(&addr) && self.cpg_writes.len() < 512 {
            self.cpg_writes.push((addr, value));
        }
    }
}

#[derive(Clone)]
pub struct Bus {
    pub flash: Vec<u8>,
    pub ram: Vec<u8>,
    pub xram: Vec<u8>,
    pub yram: Vec<u8>,
    pub ilram: Vec<u8>,
    pub rsram: Vec<u8>,
    /// SH-4A Store Queues (SQ0 = `sq[0..32]`, SQ1 = `sq[32..64]`).
    pub sq: [u8; 64],

    pub lcd: Lcd,
    pub keysc: Keysc,
    pub tmu: Tmu,
    pub etmu: Etmu,
    pub cmt: Cmt,
    pub intc: Intc,
    pub rtc: Rtc,
    pub bcd: Bcd,
    pub cpg: Cpg,
    pub gpio: Gpio,
    pub scif: Scif,
    pub usb: Usb,
    /// SH7305 Power/Standby control block (`0xA44C_0000..0xA44C_002F`).
    pub pmu_ctrl0: u16,
    pub pmu_ctrl4: u16,
    pub pmu_ctrl6: u8,
    pub pmu_mode: u8,
    /// SH7305 SD Host Interface (`SDHI`, `0xA4CF_0000..0xA4CF_00FF`, clock-gated by `MSTPCR2` bit 17).
    pub sdhi_regs: [u16; 128],
    /// Bitmask of DMAC channels (0..6) whose `CHCR.TE == 1` has been observed by a CPU read
    /// (verified on SH7305 silicon: `CHCR.TE` can only be cleared by writing 0 after reading 1).
    pub(crate) dmac_te_read: u8,
    /// SH7305 Watchdog Timer (`RWTCNT` at `0xA452_0000`, `RWTCSR` at `0xA452_0004`).
    pub wdt_cnt: u8,
    pub wdt_csr: u8,
    pub(crate) wdt_acc: u64,

    // CCN / MMU control registers (0xFF00_0000..0xFF00_0080)
    pub pteh: u32,
    pub ptel: u32,
    pub ttb: u32,
    pub tea: u32,
    pub mmucr: u32,
    pub ccr: u32,
    pub tra: u32,
    pub expevt: u32,
    pub intevt: u32,
    pub ptea: u32,
    pub qacr0: u32,
    pub qacr1: u32,
    pub pascr: u32,
    pub irmcr: u32,

    pub utlb: [TlbEntry; 64],
    pub itlb: [TlbEntry; 4],
    pub ocache: Cache,
    pub icache: Cache,
    /// Current CPU privilege mode (`SR.MD`), used for P1..P4 and UTLB `PR` checks.
    pub privileged: bool,
    /// Extra bus wait-state cycles accumulated during the current CPU instruction
    /// (calibrated from real fx-9860GII SH7305 silicon benchmarks).
    pub wait_cycles: u32,
    /// Fractional accumulator converting CPU cycles (`Iphi`) to peripheral cycles (`Pphi`).
    pub(crate) pphi_acc: u64,
    /// Unflushed CPU cycles accumulated during a batched `step_cycles` chunk; flushed
    /// automatically before any MMIO access so batched and single-step execution stay identical.
    pub(crate) pending_periph_cycles: u32,
    /// Set whenever an instruction touches a peripheral MMIO or DMAC register so `step_cycles`
    /// flushes and checks interrupts immediately after that instruction.
    pub(crate) periph_sync_needed: bool,

    // NOR flash command state machine (AMD/Spansion S29GL032N)
    pub(crate) flash_state: FlashState,
    /// Bitmask of 64 KiB flash sectors modified since last `load_rom` / `take_flash_dirty`.
    pub flash_dirty_sectors: u64,
    /// Cached CRC32 of the immutable OS ROM region (`flash[..FLS0_START]`) for O(1) savestate matching.
    /// `None` if flash below `FLS0_START` was mutated and needs recomputing on next savestate check.
    pub(crate) os_rom_crc: Option<u32>,

    // Scratchpad for unimplemented MMIO registers (CPG, BSC, PFC, USB, etc.)
    pub(crate) mmio_fallback: BTreeMap<u32, u32>,
    // Recent unimplemented MMIO accesses for debugger visibility (reads + writes, deduplicated)
    mmio_log: VecDeque<MmioLogEntry>,
    /// Current CPU PC updated by `Cpu::step` for debugger diagnostics (MMIO log & watchpoints).
    pub debug_pc: u32,
    /// Active data watchpoints (empty during normal execution for zero overhead).
    pub watchpoints: Vec<Watchpoint>,
    /// Most recent watchpoint hit latched during a bus access.
    pub watch_hit: Option<WatchHit>,
    /// Optional detailed bus/MMIO audit (disabled by default for zero overhead).
    pub audit: Option<Box<MmioAudit>>,
}

impl Default for Bus {
    fn default() -> Self {
        Self::new()
    }
}

impl Bus {
    pub fn new() -> Self {
        let flash = vec![0xFF; FLASH_SIZE];
        let mut bus = Self {
            flash,
            ram: vec![0; RAM_SIZE],
            xram: vec![0; XRAM_SIZE],
            yram: vec![0; YRAM_SIZE],
            ilram: vec![0; ILRAM_SIZE],
            rsram: vec![0; RSRAM_SIZE],
            sq: [0; 64],
            lcd: Lcd::new(),
            keysc: Keysc::new(),
            tmu: Tmu::new(),
            etmu: Etmu::new(),
            cmt: Cmt::new(),
            intc: Intc::new(),
            rtc: Rtc::new(),
            bcd: Bcd::new(),
            cpg: Cpg::new(),
            gpio: Gpio::new(),
            scif: Scif::new(),
            usb: Usb::new(),
            pmu_ctrl0: 0,
            pmu_ctrl4: 0,
            pmu_ctrl6: 0,
            pmu_mode: 0,
            sdhi_regs: [0; 128],
            dmac_te_read: 0,
            wdt_cnt: 0,
            wdt_csr: 0,
            wdt_acc: 0,
            pteh: 0,
            ptel: 0,
            ttb: 0,
            tea: 0,
            mmucr: 0,
            ccr: 0,
            tra: 0,
            expevt: 0,
            intevt: 0,
            ptea: 0,
            qacr0: 0,
            qacr1: 0,
            pascr: 0x8000_0082, // SH7305 reset value (verified on real silicon)
            irmcr: 0,
            utlb: [TlbEntry::default(); 64],
            itlb: [TlbEntry::default(); 4],
            ocache: Cache::new(),
            icache: Cache::new(),
            privileged: true,
            wait_cycles: 0,
            pphi_acc: 0,
            pending_periph_cycles: 0,
            periph_sync_needed: false,
            flash_state: FlashState::ReadArray,
            flash_dirty_sectors: 0,
            os_rom_crc: None,
            mmio_fallback: BTreeMap::new(),
            mmio_log: VecDeque::with_capacity(128),
            debug_pc: 0,
            watchpoints: Vec::new(),
            watch_hit: None,
            audit: None,
        };
        bus.init_mmio_defaults();
        bus
    }

    fn init_mmio_defaults(&mut self) {
        self.mmio_fallback.clear();
        // BSC CS4 reset defaults (verified via real-silicon probe)
        self.mmio_fallback.insert(0xFEC1_0010, 0x36DB_0400); // CS4BCR
        self.mmio_fallback.insert(0xFEC1_0030, 0x0000_0540); // CS4WCR
    }

    /// Returns true when the SH7305 LCD backlight GPIO (Port N `0xA405_0138` bit 4, active-low) is driven ON.
    pub fn is_backlight_on(&self) -> bool {
        self.gpio.is_backlight_on()
    }

    pub fn reset_volatile(&mut self) {
        self.ram.fill(0);
        self.xram.fill(0);
        self.yram.fill(0);
        self.ilram.fill(0);
        self.rsram.fill(0);
        self.sq.fill(0);
        self.lcd.reset();
        self.keysc.reset();
        self.tmu.reset();
        self.etmu.reset();
        self.cmt.reset();
        self.intc.reset();
        self.rtc.reset();
        self.bcd.reset();
        self.cpg.reset();
        self.gpio.reset();
        self.scif.reset();
        self.usb.reset();
        self.pmu_ctrl0 = 0;
        self.pmu_ctrl4 = 0;
        self.pmu_ctrl6 = 0;
        self.pmu_mode = 0;
        self.sdhi_regs.fill(0);
        self.dmac_te_read = 0;
        self.wdt_cnt = 0;
        self.wdt_csr = 0;
        self.wdt_acc = 0;
        self.pteh = 0;
        self.ptel = 0;
        self.ttb = 0;
        self.tea = 0;
        self.mmucr = 0;
        self.ccr = 0;
        self.tra = 0;
        self.expevt = 0;
        self.intevt = 0;
        self.ptea = 0;
        self.pascr = 0x8000_0082;
        self.irmcr = 0;
        self.utlb = [TlbEntry::default(); 64];
        self.itlb = [TlbEntry::default(); 4];
        self.ocache.reset();
        self.icache.reset();
        self.privileged = true;
        self.wait_cycles = 0;
        self.pphi_acc = 0;
        self.pending_periph_cycles = 0;
        self.periph_sync_needed = false;
        self.flash_state = FlashState::ReadArray;
        self.init_mmio_defaults();
        self.mmio_log.clear();
        self.watch_hit = None;
    }

    pub fn load_rom(&mut self, data: &[u8]) {
        self.flash.fill(0xFF);
        let len = data.len().min(self.flash.len());
        self.flash[..len].copy_from_slice(&data[..len]);
        self.flash_state = FlashState::ReadArray;
        self.flash_dirty_sectors = 0;
        self.os_rom_crc = Some(crc32_ieee(&self.flash[..FLS0_START]));
    }

    pub(crate) fn os_rom_crc(&self) -> u32 {
        self.os_rom_crc
            .unwrap_or_else(|| crc32_ieee(&self.flash[..FLS0_START]))
    }

    /// Advances all clocked peripherals by `cpu_cycles` and syncs their IRQ lines into `INTC`.
    pub(crate) fn tick_peripherals(&mut self, cpu_cycles: u32) {
        let cpu_hz = self.cpg.cpu_hz();
        let pphi_hz = self.cpg.pphi_hz();

        self.pphi_acc += (cpu_cycles as u64) * (pphi_hz as u64);
        let pphi = (self.pphi_acc / (cpu_hz as u64)) as u32;
        self.pphi_acc %= cpu_hz as u64;

        if pphi > 0 {
            let tmu_irqs = self.tmu.tick(pphi, pphi_hz);
            for (ch, &intevt) in TMU_INT_EVENTS.iter().enumerate() {
                if (tmu_irqs & (1 << ch)) != 0 {
                    self.intc.raise(intevt);
                } else {
                    self.intc.clear(intevt);
                }
            }
            // Verified on real SH7305 silicon: MSTPCR0 bit 14 gates CMT clock (bit 21 does not gate TMU0)
            if (self.cpg.mstpcr0 & (1 << 14)) == 0 {
                self.cmt.tick(pphi);
            }
        }

        let etmu_irqs = self.etmu.tick(cpu_cycles, cpu_hz);
        for (ch, &intevt) in ETMU_INT_EVENTS.iter().enumerate() {
            if (etmu_irqs & (1 << ch)) != 0 {
                self.intc.raise(intevt);
            } else {
                self.intc.clear(intevt);
            }
        }

        self.rtc.tick(cpu_cycles, cpu_hz);
        if self.rtc.is_alarm_irq_pending() {
            self.intc.raise(0xA80); // RTC alarm interrupt (ATI)
        } else {
            self.intc.clear(0xA80);
        }
        if self.rtc.is_periodic_irq_pending() {
            self.intc.raise(0xAA0); // RTC periodic interrupt (PRI)
        } else {
            self.intc.clear(0xAA0);
        }
        if self.rtc.is_carry_irq_pending() {
            self.intc.raise(0xAC0); // RTC carry interrupt (CUI)
        } else {
            self.intc.clear(0xAC0);
        }

        self.keysc.tick(cpu_cycles, cpu_hz);
        if self.keysc.is_irq_pending() {
            self.intc.raise(0xBE0); // KEYSC interrupt
        } else {
            self.intc.clear(0xBE0);
        }

        self.tick_wdt(cpu_cycles, cpu_hz);
        self.sync_scif_irq();
        if self.usb.is_irq_pending() {
            self.intc.raise(0xA20); // USB 2.0 Function interrupt
        } else {
            self.intc.clear(0xA20);
        }
    }

    /// Flushes any deferred cycles from a batched `step_cycles` chunk before a peripheral access.
    #[inline]
    pub(crate) fn flush_pending_peripherals(&mut self) {
        let pending = self.pending_periph_cycles;
        if pending != 0 {
            self.pending_periph_cycles = 0;
            self.tick_peripherals(pending);
        }
    }

    pub fn take_flash_dirty(&mut self) -> u64 {
        let mask = self.flash_dirty_sectors;
        self.flash_dirty_sectors = 0;
        mask
    }

    pub fn mmio_log_lines(&self) -> Vec<String> {
        self.mmio_log
            .iter()
            .map(MmioLogEntry::format_line)
            .collect()
    }

    pub fn mmio_log_entries(&self) -> &VecDeque<MmioLogEntry> {
        &self.mmio_log
    }

    pub fn clear_mmio_log(&mut self) {
        self.mmio_log.clear();
    }

    pub(super) fn log_mmio(&mut self, is_write: bool, size: u8, addr: u32, value: u32) {
        let pc = self.debug_pc;
        if let Some(last) = self.mmio_log.back_mut()
            && last.is_write == is_write
            && last.size == size
            && last.addr == addr
            && last.value == value
            && last.pc == pc
        {
            last.count = last.count.saturating_add(1);
            return;
        }
        if self.mmio_log.len() >= 128 {
            self.mmio_log.pop_front();
        }
        self.mmio_log.push_back(MmioLogEntry {
            is_write,
            size,
            addr,
            value,
            pc,
            count: 1,
        });
    }

    #[inline]
    fn check_watch(&mut self, vaddr: u32, size: u8, is_write: bool, value: u32) {
        if self.watchpoints.is_empty() {
            return;
        }
        self.check_watch_slow(vaddr, size, is_write, value);
    }

    #[cold]
    fn check_watch_slow(&mut self, vaddr: u32, size: u8, is_write: bool, value: u32) {
        let access_start = vaddr as u64;
        let access_end = access_start + (size as u64);
        for wp in &self.watchpoints {
            if (is_write && !wp.on_write) || (!is_write && !wp.on_read) {
                continue;
            }
            let wp_start = wp.addr as u64;
            let wp_end = wp_start + (wp.len.max(1) as u64);
            if access_start < wp_end && wp_start < access_end {
                self.watch_hit = Some(WatchHit {
                    pc: self.debug_pc,
                    addr: vaddr,
                    size,
                    is_write,
                    value,
                });
                return;
            }
        }
    }

    /// Executes SH-4A `PREF @Rn`.
    /// Verified on real fx-9860GII SH7305 silicon (SH4AL-DSP): `QACR0`/`QACR1` are unimplemented
    /// (read 0) and Store Queue bursts at `0xE000_0000` are no-ops; `PREF` acts as a cache hint.
    pub fn pref(&mut self, _vaddr: u32) -> Result<(), BusError> {
        Ok(())
    }

    #[inline]
    fn is_phys_cacheable(&self, paddr: u32) -> bool {
        (0x0800_0000..0x0810_0000).contains(&paddr)
            || ((paddr as usize) + CACHE_LINE_BYTES <= self.flash.len()
                && self.flash_state == FlashState::ReadArray)
    }

    #[inline]
    fn fill_cache_line(
        flash: &[u8],
        ram: &[u8],
        line_paddr: u32,
        dst: &mut [u8; CACHE_LINE_BYTES],
    ) {
        if (0x0800_0000..0x0810_0000).contains(&line_paddr) {
            let off = ((line_paddr - 0x0800_0000) as usize) % ram.len();
            if off + CACHE_LINE_BYTES <= ram.len() {
                dst.copy_from_slice(&ram[off..off + CACHE_LINE_BYTES]);
            } else {
                for (k, slot) in dst.iter_mut().enumerate() {
                    *slot = ram[(off + k) % ram.len()];
                }
            }
        } else if (line_paddr as usize) + CACHE_LINE_BYTES <= flash.len() {
            let off = line_paddr as usize;
            dst.copy_from_slice(&flash[off..off + CACHE_LINE_BYTES]);
        } else {
            dst.fill(0);
        }
    }

    #[inline]
    fn flush_cache_line(ram: &mut [u8], line_paddr: u32, src: &[u8; CACHE_LINE_BYTES]) {
        if (0x0800_0000..0x0810_0000).contains(&line_paddr) {
            let off = ((line_paddr - 0x0800_0000) as usize) % ram.len();
            if off + CACHE_LINE_BYTES <= ram.len() {
                ram[off..off + CACHE_LINE_BYTES].copy_from_slice(src);
            } else {
                for (k, &b) in src.iter().enumerate() {
                    ram[(off + k) % ram.len()] = b;
                }
            }
        }
    }

    /// `OCBI @Rn`: invalidate O-Cache line without write-back (write-type MMU check per SH-4A spec;
    /// no-op on uncacheable P2/P4/C=0 addresses; verified on SH7305 silicon).
    pub fn ocbi(&mut self, vaddr: u32) -> Result<(), BusError> {
        let (paddr, cacheable, _) = self.translate_with_attrs(vaddr, true)?;
        if cacheable {
            self.ocache.invalidate_line(paddr);
        }
        Ok(())
    }

    /// `OCBP @Rn`: write back dirty O-Cache line and invalidate (no-op on uncacheable P2/P4/C=0 addresses; verified on SH7305 silicon).
    pub fn ocbp(&mut self, vaddr: u32) -> Result<(), BusError> {
        let (paddr, cacheable, _) = self.translate_with_attrs(vaddr, false)?;
        if cacheable {
            let ram = &mut self.ram;
            self.ocache
                .purge_line(paddr, |base, line| Self::flush_cache_line(ram, base, line));
        }
        Ok(())
    }

    /// `OCBWB @Rn`: write back dirty O-Cache line, keeping it valid (no-op on uncacheable P2/P4/C=0 addresses; verified on SH7305 silicon).
    pub fn ocbwb(&mut self, vaddr: u32) -> Result<(), BusError> {
        let (paddr, cacheable, _) = self.translate_with_attrs(vaddr, false)?;
        if cacheable {
            let ram = &mut self.ram;
            self.ocache
                .writeback_line(paddr, |base, line| Self::flush_cache_line(ram, base, line));
        }
        Ok(())
    }

    /// `ICBI @Rn`: invalidate matching I-Cache line (no-op on uncacheable P2/P4/C=0 addresses).
    pub fn icbi(&mut self, vaddr: u32) -> Result<(), BusError> {
        let (paddr, cacheable, _) = self.translate_with_attrs(vaddr, false)?;
        if cacheable {
            self.icache.invalidate_line(paddr);
        }
        Ok(())
    }

    /// Adds uncached P2 (`0xA000_0000..0xBFFF_FFFF`) bus wait-state cycles calibrated
    /// against physical fx-9860GII SH7305 silicon (BSC CS0/CS2/MMIO timings).
    /// UNPINNED: exact cycle counts per access width are benchmark averages, not cycle-exact BSC timings.
    #[inline]
    fn add_p2_wait_states(&mut self, vaddr: u32, is_32bit: bool) {
        if (0xA000_0000..0xC000_0000).contains(&vaddr) {
            let paddr = vaddr & 0x1FFF_FFFF;
            self.wait_cycles += if paddr < 0x0400_0000 {
                // Uncached P2 NOR Flash (CS0, 16-bit bus): ~52 cycles/32b, ~26 cycles/16b
                if is_32bit { 51 } else { 25 }
            } else if (0x0800_0000..0x0C00_0000).contains(&paddr) {
                // Uncached P2 Main RAM (CS2, 16-bit bus): ~20 cycles/32b, ~11 cycles/16b
                if is_32bit { 19 } else { 10 }
            } else {
                // Uncached P2 peripheral MMIO / LCD: ~15 cycles
                14
            };
        }
    }

    /// Instruction fetch: uses the 4-entry ITLB (refilled from UTLB on miss, updating `MMUCR.LRUI`)
    /// and the 32 KiB 4-way I-Cache when `CCR.ICE` (bit 8) is enabled.
    pub fn fetch16(&mut self, vaddr: u32) -> Result<u16, BusError> {
        if (vaddr & 1) != 0 {
            return Err(BusError::AddressError {
                addr: vaddr,
                is_write: false,
            });
        }
        // User mode (SR.MD == 0) cannot execute from P1..P4 (0x8000_0000..0xFFFF_FFFF)
        if !self.privileged && vaddr >= 0x8000_0000 {
            return Err(BusError::AddressError {
                addr: vaddr,
                is_write: false,
            });
        }
        // Verified live on physical SH7305 (SH-4A) silicon: P1 and P2 instruction fetches
        // populate and hit the 4-entry ITLB with 512 MiB region entries (VPN=0x8000_0000 /
        // 0xA000_0000, SZ=3, SH=1, C=1/0) and update MMUCR.LRUI even when MMUCR.AT == 0.
        let (paddr, cacheable) = if (0x8000_0000..0xA000_0000).contains(&vaddr) {
            self.touch_itlb_region(0x8000_0000, true);
            (vaddr & 0x1FFF_FFFF, true)
        } else if (0xA000_0000..0xC000_0000).contains(&vaddr) {
            self.touch_itlb_region(0xA000_0000, false);
            (vaddr & 0x1FFF_FFFF, false)
        } else if vaddr >= 0xE000_0000 {
            (vaddr, false)
        } else if (self.mmucr & 1) == 0 {
            (vaddr & 0x1FFF_FFFF, true)
        } else {
            // P0/P3 with MMU enabled: check 4-entry ITLB first
            let asid = (self.pteh & 0xFF) as u8;
            let single_vm = (self.mmucr & (1 << 8)) != 0;
            let mut hit: Option<(usize, TlbEntry)> = None;
            for (i, &e) in self.itlb.iter().enumerate() {
                if e.matches(vaddr, asid, single_vm) {
                    hit = Some((i, e));
                    break;
                }
            }
            let entry = if let Some((way, e)) = hit {
                self.touch_itlb_lru(way);
                e
            } else {
                // ITLB miss -> refill from UTLB
                self.tick_utlb_urc();
                let mut found = None;
                for &e in &self.utlb {
                    if e.matches(vaddr, asid, single_vm) {
                        found = Some(e);
                        break;
                    }
                }
                let Some(e) = found else {
                    self.tea = vaddr;
                    self.pteh = (vaddr & 0xFFFF_FC00) | (asid as u32);
                    return Err(BusError::TlbMiss {
                        addr: vaddr,
                        is_write: false,
                    });
                };
                let victim = self.itlb_lru_victim();
                self.itlb[victim] = e;
                self.touch_itlb_lru(victim);
                e
            };
            if !entry.allows(false, self.privileged) {
                self.tea = vaddr;
                self.pteh = (vaddr & 0xFFFF_FC00) | (asid as u32);
                return Err(BusError::TlbProtection {
                    addr: vaddr,
                    is_write: false,
                });
            }
            (entry.translate(vaddr), entry.c)
        };
        if cacheable && (self.ccr & (1 << 8)) != 0 && self.is_phys_cacheable(paddr) {
            let mut bytes = [0u8; 2];
            let mut backing = BusBacking {
                flash: &self.flash,
                ram: &mut self.ram,
            };
            self.icache.read_bytes(paddr, &mut bytes, &mut backing);
            return Ok(u16::from_be_bytes(bytes));
        }
        self.add_p2_wait_states(vaddr, false);
        Ok(self.read16_phys(paddr))
    }

    pub fn read8(&mut self, vaddr: u32) -> Result<u8, BusError> {
        let (paddr, cacheable, _) = self.translate_with_attrs(vaddr, false)?;
        let val = if cacheable && (self.ccr & 1) != 0 && self.is_phys_cacheable(paddr) {
            let mut b = [0u8; 1];
            let mut backing = BusBacking {
                flash: &self.flash,
                ram: &mut self.ram,
            };
            self.ocache.read_bytes(paddr, &mut b, &mut backing);
            b[0]
        } else {
            self.add_p2_wait_states(vaddr, false);
            self.read8_phys(paddr)
        };
        self.check_watch(vaddr, 1, false, val as u32);
        Ok(val)
    }

    pub fn read16(&mut self, vaddr: u32) -> Result<u16, BusError> {
        if (vaddr & 1) != 0 {
            return Err(BusError::AddressError {
                addr: vaddr,
                is_write: false,
            });
        }
        let (paddr, cacheable, _) = self.translate_with_attrs(vaddr, false)?;
        let val = if cacheable && (self.ccr & 1) != 0 && self.is_phys_cacheable(paddr) {
            let mut b = [0u8; 2];
            let mut backing = BusBacking {
                flash: &self.flash,
                ram: &mut self.ram,
            };
            self.ocache.read_bytes(paddr, &mut b, &mut backing);
            u16::from_be_bytes(b)
        } else {
            self.add_p2_wait_states(vaddr, false);
            self.read16_phys(paddr)
        };
        self.check_watch(vaddr, 2, false, val as u32);
        Ok(val)
    }

    pub fn read32(&mut self, vaddr: u32) -> Result<u32, BusError> {
        if (vaddr & 3) != 0 {
            return Err(BusError::AddressError {
                addr: vaddr,
                is_write: false,
            });
        }
        let (paddr, cacheable, _) = self.translate_with_attrs(vaddr, false)?;
        let val = if cacheable && (self.ccr & 1) != 0 && self.is_phys_cacheable(paddr) {
            let mut b = [0u8; 4];
            let mut backing = BusBacking {
                flash: &self.flash,
                ram: &mut self.ram,
            };
            self.ocache.read_bytes(paddr, &mut b, &mut backing);
            u32::from_be_bytes(b)
        } else {
            self.add_p2_wait_states(vaddr, true);
            self.read32_phys(paddr)
        };
        self.check_watch(vaddr, 4, false, val);
        Ok(val)
    }

    pub fn write8(&mut self, vaddr: u32, value: u8) -> Result<(), BusError> {
        let (paddr, cacheable, cb) = self.translate_with_attrs(vaddr, true)?;
        if cacheable && (self.ccr & 1) != 0 && (0x0800_0000..0x0810_0000).contains(&paddr) {
            if cb {
                let mut backing = BusBacking {
                    flash: &self.flash,
                    ram: &mut self.ram,
                };
                self.ocache.write_copyback(paddr, &[value], &mut backing);
                self.check_watch(vaddr, 1, true, value as u32);
                return Ok(());
            }
            self.ocache.write_through_update(paddr, &[value]);
        }
        self.add_p2_wait_states(vaddr, false);
        self.write8_phys(paddr, value);
        self.check_watch(vaddr, 1, true, value as u32);
        Ok(())
    }

    pub fn write16(&mut self, vaddr: u32, value: u16) -> Result<(), BusError> {
        if (vaddr & 1) != 0 {
            return Err(BusError::AddressError {
                addr: vaddr,
                is_write: true,
            });
        }
        let (paddr, cacheable, cb) = self.translate_with_attrs(vaddr, true)?;
        if cacheable && (self.ccr & 1) != 0 && (0x0800_0000..0x0810_0000).contains(&paddr) {
            let bytes = value.to_be_bytes();
            if cb {
                let mut backing = BusBacking {
                    flash: &self.flash,
                    ram: &mut self.ram,
                };
                self.ocache.write_copyback(paddr, &bytes, &mut backing);
                self.check_watch(vaddr, 2, true, value as u32);
                return Ok(());
            }
            self.ocache.write_through_update(paddr, &bytes);
        }
        self.add_p2_wait_states(vaddr, false);
        self.write16_phys(paddr, value);
        self.check_watch(vaddr, 2, true, value as u32);
        Ok(())
    }

    pub fn write32(&mut self, vaddr: u32, value: u32) -> Result<(), BusError> {
        if (vaddr & 3) != 0 {
            return Err(BusError::AddressError {
                addr: vaddr,
                is_write: true,
            });
        }
        let (paddr, cacheable, cb) = self.translate_with_attrs(vaddr, true)?;
        if cacheable && (self.ccr & 1) != 0 && (0x0800_0000..0x0810_0000).contains(&paddr) {
            let bytes = value.to_be_bytes();
            if cb {
                let mut backing = BusBacking {
                    flash: &self.flash,
                    ram: &mut self.ram,
                };
                self.ocache.write_copyback(paddr, &bytes, &mut backing);
                self.check_watch(vaddr, 4, true, value);
                return Ok(());
            }
            self.ocache.write_through_update(paddr, &bytes);
        }
        self.add_p2_wait_states(vaddr, true);
        self.write32_phys(paddr, value);
        self.check_watch(vaddr, 4, true, value);
        Ok(())
    }

    /// Non-mutating MMU- and O-Cache-aware debug read for the inspector UI.
    /// Returns `None` if `MMUCR.AT == 1` and `vaddr` is an unmapped P0/P3 page.
    pub fn peek8_checked(&self, vaddr: u32) -> Option<u8> {
        let (paddr, cacheable) = self.peek_translate(vaddr)?;
        if cacheable
            && (self.ccr & 1) != 0
            && self.is_phys_cacheable(paddr)
            && let Some(b) = self.ocache.peek_byte(paddr)
        {
            return Some(b);
        }
        let paddr = Self::normalize_area7(paddr);
        if (paddr as usize) < self.flash.len() {
            return Some(self.flash[paddr as usize]);
        }
        if (0x0800_0000..0x0810_0000).contains(&paddr) {
            return Some(self.ram[((paddr - 0x0800_0000) as usize) % self.ram.len()]);
        }
        if (0xE000_0000..0xE400_0000).contains(&paddr) {
            return Some(self.sq[(paddr & 0x3F) as usize]);
        }
        if (0xE500_7000..0xE500_7000 + XRAM_SIZE as u32).contains(&paddr) {
            return Some(self.xram[(paddr - 0xE500_7000) as usize]);
        }
        if (0xE501_7000..0xE501_7000 + YRAM_SIZE as u32).contains(&paddr) {
            return Some(self.yram[(paddr - 0xE501_7000) as usize]);
        }
        if (0xE520_0000..0xE520_0000 + ILRAM_SIZE as u32).contains(&paddr) {
            return Some(self.ilram[(paddr - 0xE520_0000) as usize]);
        }
        if (0xFD80_0000..0xFD80_0000 + RSRAM_SIZE as u32).contains(&paddr) {
            return Some(self.rsram[(paddr - 0xFD80_0000) as usize]);
        }
        if let Some(&word) = self.mmio_fallback.get(&(paddr & !3)) {
            let shift = (3 - (paddr & 3)) * 8;
            return Some((word >> shift) as u8);
        }
        Some(0)
    }

    /// Non-mutating debug read (MMU- and O-Cache-aware; returns 0 on unmapped pages).
    pub fn peek8(&self, vaddr: u32) -> u8 {
        self.peek8_checked(vaddr).unwrap_or(0)
    }

    pub fn peek16_checked(&self, vaddr: u32) -> Option<u16> {
        let hi = self.peek8_checked(vaddr)? as u16;
        let lo = self.peek8_checked(vaddr.wrapping_add(1))? as u16;
        Some((hi << 8) | lo)
    }

    pub fn peek16(&self, vaddr: u32) -> u16 {
        let hi = self.peek8(vaddr) as u16;
        let lo = self.peek8(vaddr.wrapping_add(1)) as u16;
        (hi << 8) | lo
    }

    pub fn peek32_checked(&self, vaddr: u32) -> Option<u32> {
        let b0 = self.peek8_checked(vaddr)?;
        let b1 = self.peek8_checked(vaddr.wrapping_add(1))?;
        let b2 = self.peek8_checked(vaddr.wrapping_add(2))?;
        let b3 = self.peek8_checked(vaddr.wrapping_add(3))?;
        Some(u32::from_be_bytes([b0, b1, b2, b3]))
    }

    /// Non-faulting debugger memory write (writes RAM, on-chip RAMs, and Store Queues;
    /// keeps O-Cache coherent if a line is cached; refuses Flash/MMIO).
    pub fn poke8(&mut self, vaddr: u32, value: u8) -> bool {
        let Some((paddr, _)) = self.peek_translate(vaddr) else {
            return false;
        };
        let norm = Self::normalize_area7(paddr);
        if (0x0800_0000..0x0810_0000).contains(&norm) {
            self.ocache.poke_update(paddr, &[value]);
            let idx = ((norm - 0x0800_0000) as usize) % self.ram.len();
            self.ram[idx] = value;
            return true;
        }
        if (0xE000_0000..0xE400_0000).contains(&norm) {
            self.sq[(norm & 0x3F) as usize] = value;
            return true;
        }
        if (0xE500_7000..0xE500_7000 + XRAM_SIZE as u32).contains(&norm) {
            self.xram[(norm - 0xE500_7000) as usize] = value;
            return true;
        }
        if (0xE501_7000..0xE501_7000 + YRAM_SIZE as u32).contains(&norm) {
            self.yram[(norm - 0xE501_7000) as usize] = value;
            return true;
        }
        if (0xE520_0000..0xE520_0000 + ILRAM_SIZE as u32).contains(&norm) {
            self.ilram[(norm - 0xE520_0000) as usize] = value;
            return true;
        }
        if (0xFD80_0000..0xFD80_0000 + RSRAM_SIZE as u32).contains(&norm) {
            self.rsram[(norm - 0xFD80_0000) as usize] = value;
            return true;
        }
        false
    }

    // ---- Physical / P4 dispatch ----

    /// Maps SH-4A Area 7 29-bit physical aliases (`0x1C00_0000..=0x1FFF_FFFF`) to their
    /// canonical `0xFC00_0000..=0xFFFF_FFFF` internal register/RSRAM addresses.
    #[inline]
    fn normalize_area7(addr: u32) -> u32 {
        if (0x1C00_0000..0x2000_0000).contains(&addr) {
            addr | 0xE000_0000
        } else {
            addr
        }
    }

    pub(super) fn read8_phys(&mut self, addr: u32) -> u8 {
        let addr = Self::normalize_area7(addr);
        // Flash ROM (0x0000_0000..0x0040_0000)
        if (addr as usize) < self.flash.len() {
            return self.flash_read8(addr as usize);
        }
        // Main RAM (0x0800_0000..0x0808_0000, mirrored to 0x0810_0000)
        if (0x0800_0000..0x0810_0000).contains(&addr) {
            return self.ram[((addr - 0x0800_0000) as usize) % self.ram.len()];
        }
        // T6K11/ML9801 LCD on CS5B (A16 selects RS=0 command/status vs RS=1 data)
        if (0x1400_0000..0x1401_0000).contains(&addr) {
            let v = self.lcd.read_status();
            if let Some(a) = &mut self.audit
                && a.lcd_ops.len() < 256
            {
                a.lcd_ops.push((true, 0xFF, v));
            }
            return v;
        }
        if (0x1401_0000..0x1402_0000).contains(&addr) {
            let reg = self.lcd.reg_sel;
            let v = self.lcd.read_data();
            if let Some(a) = &mut self.audit
                && a.lcd_ops.len() < 256
            {
                a.lcd_ops.push((true, reg, v));
            }
            return v;
        }
        // Store Queues (0xE000_0000..0xE3FF_FFFF)
        if (0xE000_0000..0xE400_0000).contains(&addr) {
            return self.sq[(addr & 0x3F) as usize];
        }
        // On-chip RAMs in P4
        if (0xE500_7000..0xE500_7000 + XRAM_SIZE as u32).contains(&addr) {
            return self.xram[(addr - 0xE500_7000) as usize];
        }
        if (0xE501_7000..0xE501_7000 + YRAM_SIZE as u32).contains(&addr) {
            return self.yram[(addr - 0xE501_7000) as usize];
        }
        if (0xE520_0000..0xE520_0000 + ILRAM_SIZE as u32).contains(&addr) {
            return self.ilram[(addr - 0xE520_0000) as usize];
        }
        if (0xFD80_0000..0xFD80_0000 + RSRAM_SIZE as u32).contains(&addr) {
            return self.rsram[(addr - 0xFD80_0000) as usize];
        }
        // Peripherals (physical 0x04xx_xxxx -> P2 0xA4xx_xxxx)
        if (0x0400_0000..0x0500_0000).contains(&addr) {
            let p2 = addr | 0xA000_0000;
            return self.read8_mmio(p2);
        }
        if let Some(a) = &mut self.audit {
            a.record_unhandled(false, 1, addr, 0);
        }
        0
    }

    pub(super) fn read16_phys(&mut self, addr: u32) -> u16 {
        let addr = Self::normalize_area7(addr);
        if (addr as usize) + 1 < self.flash.len() {
            return self.flash_read16(addr);
        }
        if (0x0800_0000..0x0810_0000).contains(&addr) {
            let i = ((addr - 0x0800_0000) as usize) % self.ram.len();
            return u16::from_be_bytes([self.ram[i], self.ram[(i + 1) % self.ram.len()]]);
        }
        if (0x1400_0000..0x1401_0000).contains(&addr) {
            return self.lcd.read_status() as u16;
        }
        if (0x1401_0000..0x1402_0000).contains(&addr) {
            return self.lcd.read_data() as u16;
        }
        if (0x0400_0000..0x0500_0000).contains(&addr) {
            let p2 = addr | 0xA000_0000;
            return self.read16_mmio(p2);
        }
        if (0xFE00_8000..0xFE00_8100).contains(&addr) {
            self.flush_pending_peripherals();
            self.periph_sync_needed = true;
            if (self.cpg.mstpcr0 & (1 << 21)) != 0 {
                return 0;
            }
            let w = self.mmio_fallback.get(&(addr & !3)).copied().unwrap_or(0);
            let v = if (addr & 2) == 0 {
                (w >> 16) as u16
            } else {
                w as u16
            };
            // Verified live on SH7305 silicon: DMAOR.AE (bit 2) can only be cleared
            // by writing 0 AFTER reading AE == 1 (tracked in dmac_te_read bit 6).
            if addr == 0xFE00_8060 && (v & 0x0004) != 0 {
                self.dmac_te_read |= 0x40;
            }
            return v;
        }
        if (0xFEC1_0000..0xFEC1_0100).contains(&addr)
            || (0xFEC1_5000..0xFEC1_6000).contains(&addr)
            || (0xFF2F_0000..0xFF2F_0100).contains(&addr)
        {
            let w = self.mmio_fallback.get(&(addr & !3)).copied().unwrap_or(0);
            return if (addr & 2) == 0 {
                (w >> 16) as u16
            } else {
                w as u16
            };
        }
        let hi = self.read8_phys(addr) as u16;
        let lo = self.read8_phys(addr.wrapping_add(1)) as u16;
        (hi << 8) | lo
    }

    pub(super) fn read32_phys(&mut self, addr: u32) -> u32 {
        let addr = Self::normalize_area7(addr);
        if (addr as usize) + 3 < self.flash.len() && self.flash_state == FlashState::ReadArray {
            let i = addr as usize;
            return u32::from_be_bytes([
                self.flash[i],
                self.flash[i + 1],
                self.flash[i + 2],
                self.flash[i + 3],
            ]);
        }
        if (0x0800_0000..0x0810_0000).contains(&addr) {
            let i = ((addr - 0x0800_0000) as usize) % self.ram.len();
            let len = self.ram.len();
            return u32::from_be_bytes([
                self.ram[i],
                self.ram[(i + 1) % len],
                self.ram[(i + 2) % len],
                self.ram[(i + 3) % len],
            ]);
        }
        if (0xFF00_0000..0xFF00_0100).contains(&addr) {
            return self.read_ccn(addr);
        }
        // Memory-mapped UTLB arrays (0xF600_0000 addr array, 0xF700_0000 data array)
        if (0xF600_0000..0xF700_0000).contains(&addr) {
            return self.read_utlb_addr_array(addr);
        }
        if (0xF700_0000..0xF800_0000).contains(&addr) {
            return self.read_utlb_data_array(addr);
        }
        // Memory-mapped I-Cache arrays (0xF000 addr, 0xF100 data)
        if (0xF000_0000..0xF100_0000).contains(&addr) {
            return self.icache.read_addr_array(addr);
        }
        if (0xF100_0000..0xF200_0000).contains(&addr) {
            return self.icache.read_data_array(addr);
        }
        // Memory-mapped ITLB arrays (0xF200_0000 addr array, 0xF300_0000 data array)
        if (0xF200_0000..0xF300_0000).contains(&addr) {
            return self.read_itlb_addr_array(addr);
        }
        if (0xF300_0000..0xF400_0000).contains(&addr) {
            return self.read_itlb_data_array(addr);
        }
        // Memory-mapped Operand Cache arrays (0xF400 addr, 0xF500 data)
        if (0xF400_0000..0xF500_0000).contains(&addr) {
            return self.ocache.read_addr_array(addr);
        }
        if (0xF500_0000..0xF600_0000).contains(&addr) {
            return self.ocache.read_data_array(addr);
        }
        if (0xFE00_8000..0xFE00_8100).contains(&addr) {
            self.flush_pending_peripherals();
            self.periph_sync_needed = true;
            if (self.cpg.mstpcr0 & (1 << 21)) != 0 {
                return 0;
            }
            let val = self.mmio_fallback.get(&addr).copied().unwrap_or(0);
            if let Some(ch) = Self::dmac_ch_from_chcr(addr)
                && (val & 2) != 0
            {
                self.dmac_te_read |= 1 << ch;
            }
            return val;
        }
        if (0xFEC1_0000..0xFEC1_0100).contains(&addr)
            || (0xFEC1_5000..0xFEC1_6000).contains(&addr)
            || (0xFF2F_0000..0xFF2F_0100).contains(&addr)
        {
            return self.mmio_fallback.get(&addr).copied().unwrap_or(0);
        }
        if (0x0400_0000..0x0500_0000).contains(&addr) {
            let p2 = addr | 0xA000_0000;
            return self.read32_mmio(p2);
        }
        let hi = self.read16_phys(addr) as u32;
        let lo = self.read16_phys(addr.wrapping_add(2)) as u32;
        (hi << 16) | lo
    }

    pub(super) fn write8_phys(&mut self, addr: u32, value: u8) {
        let addr = Self::normalize_area7(addr);
        if (addr as usize) < self.flash.len() {
            self.flash_write_cmd(addr, value as u16, 1);
            return;
        }
        if (0x0800_0000..0x0810_0000).contains(&addr) {
            let i = ((addr - 0x0800_0000) as usize) % self.ram.len();
            self.ram[i] = value;
            return;
        }
        if (0x1400_0000..0x1401_0000).contains(&addr) {
            self.lcd.write_select(value);
            return;
        }
        if (0x1401_0000..0x1402_0000).contains(&addr) {
            let reg = self.lcd.reg_sel;
            if let Some(a) = &mut self.audit
                && a.lcd_ops.len() < 256
                && reg != 0x07
            {
                a.lcd_ops.push((false, reg, value));
            }
            self.lcd.write_data(value);
            return;
        }
        if (0xE000_0000..0xE400_0000).contains(&addr) {
            self.sq[(addr & 0x3F) as usize] = value;
            return;
        }
        if (0xE500_7000..0xE500_7000 + XRAM_SIZE as u32).contains(&addr) {
            self.xram[(addr - 0xE500_7000) as usize] = value;
            return;
        }
        if (0xE501_7000..0xE501_7000 + YRAM_SIZE as u32).contains(&addr) {
            self.yram[(addr - 0xE501_7000) as usize] = value;
            return;
        }
        if (0xE520_0000..0xE520_0000 + ILRAM_SIZE as u32).contains(&addr) {
            self.ilram[(addr - 0xE520_0000) as usize] = value;
            return;
        }
        if (0xFD80_0000..0xFD80_0000 + RSRAM_SIZE as u32).contains(&addr) {
            self.rsram[(addr - 0xFD80_0000) as usize] = value;
            return;
        }
        if (0x0400_0000..0x0500_0000).contains(&addr) {
            let p2 = addr | 0xA000_0000;
            self.write8_mmio(p2, value);
            return;
        }
        if let Some(a) = &mut self.audit {
            a.record_unhandled(true, 1, addr, value as u32);
        }
    }

    pub(super) fn write16_phys(&mut self, addr: u32, value: u16) {
        let addr = Self::normalize_area7(addr);
        if (addr as usize) + 1 < self.flash.len() {
            self.flash_write_cmd(addr, value, 2);
            return;
        }
        if (0x0800_0000..0x0810_0000).contains(&addr) {
            let len = self.ram.len();
            let i = ((addr - 0x0800_0000) as usize) % len;
            let bytes = value.to_be_bytes();
            self.ram[i] = bytes[0];
            self.ram[(i + 1) % len] = bytes[1];
            return;
        }
        if (0x1400_0000..0x1401_0000).contains(&addr) {
            self.lcd.write_select(value as u8);
            return;
        }
        if (0x1401_0000..0x1402_0000).contains(&addr) {
            self.lcd.write_data(value as u8);
            return;
        }
        if (0x0400_0000..0x0500_0000).contains(&addr) {
            let p2 = addr | 0xA000_0000;
            self.write16_mmio(p2, value);
            return;
        }
        if (0xFE00_8000..0xFE00_8100).contains(&addr) {
            self.flush_pending_peripherals();
            self.periph_sync_needed = true;
            if (self.cpg.mstpcr0 & (1 << 21)) != 0 {
                return;
            }
            if addr == 0xFE00_8060 {
                self.write16_dmaor(value);
                return;
            }
            let aligned = addr & !3;
            let entry = self.mmio_fallback.entry(aligned).or_insert(0);
            if (addr & 2) == 0 {
                *entry = (*entry & 0x0000_FFFF) | ((value as u32) << 16);
            } else {
                *entry = (*entry & 0xFFFF_0000) | (value as u32);
            }
            return;
        }
        if (0xFEC1_0000..0xFEC1_0100).contains(&addr)
            || (0xFEC1_5000..0xFEC1_6000).contains(&addr)
            || (0xFF2F_0000..0xFF2F_0100).contains(&addr)
        {
            let aligned = addr & !3;
            let entry = self.mmio_fallback.entry(aligned).or_insert(0);
            if (addr & 2) == 0 {
                *entry = (*entry & 0x0000_FFFF) | ((value as u32) << 16);
            } else {
                *entry = (*entry & 0xFFFF_0000) | (value as u32);
            }
            return;
        }
        let bytes = value.to_be_bytes();
        self.write8_phys(addr, bytes[0]);
        self.write8_phys(addr.wrapping_add(1), bytes[1]);
    }

    pub(super) fn write32_phys(&mut self, addr: u32, value: u32) {
        let addr = Self::normalize_area7(addr);
        if (0x0800_0000..0x0810_0000).contains(&addr) {
            let i = ((addr - 0x0800_0000) as usize) % self.ram.len();
            let len = self.ram.len();
            let bytes = value.to_be_bytes();
            self.ram[i] = bytes[0];
            self.ram[(i + 1) % len] = bytes[1];
            self.ram[(i + 2) % len] = bytes[2];
            self.ram[(i + 3) % len] = bytes[3];
            return;
        }
        if (0xFF00_0000..0xFF00_0100).contains(&addr) {
            self.write_ccn(addr, value);
            return;
        }
        if (0xFE00_8000..0xFE00_8100).contains(&addr) {
            self.flush_pending_peripherals();
            self.periph_sync_needed = true;
            if (self.cpg.mstpcr0 & (1 << 21)) == 0 {
                self.write32_dmac(addr, value);
            }
            return;
        }
        if (0xFEC1_0000..0xFEC1_0100).contains(&addr)
            || (0xFEC1_5000..0xFEC1_6000).contains(&addr)
            || (0xFF2F_0000..0xFF2F_0100).contains(&addr)
        {
            self.mmio_fallback.insert(addr, value);
            return;
        }
        // Memory-mapped I-Cache arrays (0xF000 addr, 0xF100 data; I-Cache has no dirty bit)
        if (0xF000_0000..0xF100_0000).contains(&addr) {
            self.icache.write_icache_addr_array(addr, value);
            return;
        }
        if (0xF100_0000..0xF200_0000).contains(&addr) {
            self.icache.write_data_array(addr, value);
            return;
        }
        // Memory-mapped ITLB arrays (0xF200_0000 addr array, 0xF300_0000 data array)
        if (0xF200_0000..0xF300_0000).contains(&addr) {
            self.write_itlb_addr_array(addr, value);
            return;
        }
        if (0xF300_0000..0xF400_0000).contains(&addr) {
            self.write_itlb_data_array(addr, value);
            return;
        }
        // Memory-mapped Operand Cache arrays (0xF400 addr, 0xF500 data)
        if (0xF400_0000..0xF500_0000).contains(&addr) {
            let ram = &mut self.ram;
            self.ocache.write_addr_array(addr, value, |base, line| {
                Self::flush_cache_line(ram, base, line)
            });
            return;
        }
        if (0xF500_0000..0xF600_0000).contains(&addr) {
            self.ocache.write_data_array(addr, value);
            return;
        }
        // Memory-mapped UTLB arrays (0xF600_0000 addr array, 0xF700_0000 data array)
        if (0xF600_0000..0xF700_0000).contains(&addr) {
            self.write_utlb_addr_array(addr, value);
            return;
        }
        if (0xF700_0000..0xF800_0000).contains(&addr) {
            self.write_utlb_data_array(addr, value);
            return;
        }
        if (0x0400_0000..0x0500_0000).contains(&addr) {
            let p2 = addr | 0xA000_0000;
            self.write32_mmio(p2, value);
            return;
        }
        let bytes = value.to_be_bytes();
        self.write8_phys(addr, bytes[0]);
        self.write8_phys(addr.wrapping_add(1), bytes[1]);
        self.write8_phys(addr.wrapping_add(2), bytes[2]);
        self.write8_phys(addr.wrapping_add(3), bytes[3]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qacr_and_pref_match_sh7305_no_store_queues() {
        let mut bus = Bus::new();
        bus.write32(0xFF00_0038, 0x08).unwrap();
        assert_eq!(bus.read32(0xFF00_0038).unwrap(), 0);
        bus.write32(0xE000_1000, 0xCAFE_0000).unwrap();
        bus.pref(0xE000_1000).unwrap();
        assert_eq!(bus.read32(0x8800_1000).unwrap(), 0);
    }

    #[test]
    fn ocache_p1_write_through_vs_p0_copyback_and_cache_arrays() {
        let mut bus = Bus::new();
        // Enable O-Cache (OCE bit 0) and I-Cache (ICE bit 8) in copy-back default mode (CCR.WT=0)
        bus.write32(0xFF00_001C, 0x0101).unwrap();

        // P1 write-through (silicon-verified on SH7305): writes update both O-Cache and backing RAM
        bus.write32(0x8800_0100, 0x1122_3344).unwrap();
        assert_eq!(bus.read32(0xA800_0100).unwrap(), 0x1122_3344); // P2 backing RAM updated immediately
        assert_eq!(bus.read32(0x8800_0100).unwrap(), 0x1122_3344); // fills O-Cache line
        bus.write32(0x8800_0100, 0x5566_7788).unwrap();
        assert_eq!(bus.read32(0xA800_0100).unwrap(), 0x5566_7788); // still write-through on hit
        assert_eq!(bus.read32(0x8800_0100).unwrap(), 0x5566_7788);

        // P0 copy-back (MMU enabled, C=1, WT=0): stays dirty in O-Cache until OCBWB/OCBP
        bus.pteh = 0x0000_0000;
        bus.ptel = 0x0800_0000 | 0x017E; // V=1, PR=3, SZ=4K, C=1, D=1, SH=1, WT=0 (copy-back)
        bus.ldtlb();
        bus.mmucr |= 1;
        bus.write32(0x0000_0200, 0xDEAD_BEEF).unwrap();
        assert_eq!(bus.read32(0xA800_0200).unwrap(), 0x0000_0000); // backing RAM not updated yet
        assert_eq!(bus.read32(0x0000_0200).unwrap(), 0xDEAD_BEEF);

        // OCBWB flushes dirty line to backing RAM while keeping it cached
        bus.ocbwb(0x0000_0200).unwrap();
        assert_eq!(bus.read32(0xA800_0200).unwrap(), 0xDEAD_BEEF);

        // Modify again in copy-back cache, then OCBI discards dirty data
        bus.write32(0x0000_0200, 0xBAD0_C0DE).unwrap();
        bus.ocbi(0x0000_0200).unwrap();
        assert_eq!(bus.read32(0x0000_0200).unwrap(), 0xDEAD_BEEF);

        // Associative purge via O-Cache address array (0xF400_xxxx | bit 3 = associative)
        bus.write32(0x0000_0200, 0xCAFE_BABE).unwrap();
        let set_addr = 0xF400_0000 | (0x0800_0200 & 0x1FE0) | 0x08;
        bus.write32(set_addr, 0x0800_0200 & 0x1FFF_E000).unwrap(); // V=0, D=0 -> writeback & invalidate
        assert_eq!(bus.read32(0xA800_0200).unwrap(), 0xCAFE_BABE);

        // I-Cache caches instructions until ICBI invalidates the line
        bus.write16(0xA800_0300, 0x0009).unwrap(); // NOP
        assert_eq!(bus.fetch16(0x8800_0300).unwrap(), 0x0009);
        bus.write16(0xA800_0300, 0xE07F).unwrap(); // overwrite backing RAM behind I-Cache
        assert_eq!(bus.fetch16(0x8800_0300).unwrap(), 0x0009); // stale I-Cache hit
        bus.icbi(0x8800_0300).unwrap();
        assert_eq!(bus.fetch16(0x8800_0300).unwrap(), 0xE07F); // refetched after ICBI
    }
}
