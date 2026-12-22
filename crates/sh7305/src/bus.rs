//! SH7305 memory bus, address translation (P0..P4 + 64-entry UTLB),
//! NOR flash, RAM, on-chip memories, and MMIO peripheral routing.

use std::collections::{BTreeMap, VecDeque};

use crate::bcd::Bcd;
use crate::cache::{CACHE_LINE_BYTES, Cache, CacheMem};
use crate::cmt::Cmt;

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
use crate::cpg::Cpg;
use crate::etmu::{ETMU_INT_EVENTS, Etmu};
use crate::gpio::Gpio;
use crate::intc::Intc;
use crate::keysc::Keysc;
use crate::lcd::Lcd;
use crate::rtc::Rtc;
use crate::scif::Scif;
use crate::tmu::{TMU_INT_EVENTS, Tmu};
use crate::usb::Usb;

pub const FLASH_SIZE: usize = 4 * 1024 * 1024; // 4 MiB NOR Flash
pub const RAM_SIZE: usize = 512 * 1024; // 512 KiB Main RAM
pub const XRAM_SIZE: usize = 8 * 1024;
pub const YRAM_SIZE: usize = 8 * 1024;
pub const ILRAM_SIZE: usize = 16 * 1024;
pub const RSRAM_SIZE: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BusError {
    TlbMiss { addr: u32, is_write: bool },
    TlbProtection { addr: u32, is_write: bool },
    InitialPageWrite { addr: u32 },
    AddressError { addr: u32, is_write: bool },
}

#[derive(Clone, Copy, Default)]
pub struct TlbEntry {
    pub vpn: u32, // bits 31..10
    pub asid: u8, // bits 7..0
    pub valid: bool,
    pub shared: bool,
    pub ppn: u32, // bits 28..10
    pub size: u8, // 0=1K, 1=4K, 2=64K, 3=1M
    pub dirty: bool,
    pub pr: u8,   // bits 6..5 of PTEL: 0=priv R, 1=priv RW, 2=all R, 3=all RW
    pub c: bool,  // cacheable (bit 3)
    pub wt: bool, // write-through (bit 0)
}

impl TlbEntry {
    fn page_mask(&self) -> u32 {
        match self.size & 3 {
            0 => 0xFFFF_FC00, // 1 KiB
            1 => 0xFFFF_F000, // 4 KiB
            2 => 0xFFFF_0000, // 64 KiB
            _ => 0xFFF0_0000, // 1 MiB
        }
    }

    fn matches(&self, vaddr: u32, current_asid: u8, single_vm: bool) -> bool {
        if !self.valid {
            return false;
        }
        if !single_vm && !self.shared && self.asid != current_asid {
            return false;
        }
        let mask = self.page_mask();
        (self.vpn & mask) == (vaddr & mask)
    }

    fn allows(&self, is_write: bool, privileged: bool) -> bool {
        match self.pr & 3 {
            0 => privileged && !is_write,
            1 => privileged,
            2 => !is_write,
            _ => true,
        }
    }

    fn translate(&self, vaddr: u32) -> u32 {
        let mask = self.page_mask();
        (self.ppn & mask) | (vaddr & !mask)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FlashState {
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
    fn record_unhandled(&mut self, is_write: bool, width: u8, addr: u32, value: u32) {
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

    // NOR flash command state machine (AMD/Spansion S29GL032N)
    flash_state: FlashState,
    /// Bitmask of 64 KiB flash sectors modified since last `load_rom` / `take_flash_dirty`.
    pub flash_dirty_sectors: u64,

    // Scratchpad for unimplemented MMIO registers (CPG, BSC, PFC, USB, etc.)
    pub(crate) mmio_fallback: BTreeMap<u32, u32>,
    // Recent unimplemented MMIO accesses for debugger visibility
    mmio_log: VecDeque<String>,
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
        let mut bus = Self {
            flash: vec![0xFF; FLASH_SIZE],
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
            flash_state: FlashState::ReadArray,
            flash_dirty_sectors: 0,
            mmio_fallback: BTreeMap::new(),
            mmio_log: VecDeque::with_capacity(64),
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
        self.pascr = 0x8000_0082;
        self.utlb = [TlbEntry::default(); 64];
        self.itlb = [TlbEntry::default(); 4];
        self.ocache.invalidate_all();
        self.icache.invalidate_all();
        self.privileged = true;
        self.wait_cycles = 0;
        self.flash_state = FlashState::ReadArray;
        self.init_mmio_defaults();
        self.mmio_log.clear();
    }

    pub fn load_rom(&mut self, data: &[u8]) {
        self.flash.fill(0xFF);
        let len = data.len().min(self.flash.len());
        self.flash[..len].copy_from_slice(&data[..len]);
        self.flash_state = FlashState::ReadArray;
        self.flash_dirty_sectors = 0;
    }

    pub fn take_flash_dirty(&mut self) -> u64 {
        let mask = self.flash_dirty_sectors;
        self.flash_dirty_sectors = 0;
        mask
    }

    pub fn mmio_log_lines(&self) -> Vec<String> {
        self.mmio_log.iter().cloned().collect()
    }

    fn log_mmio(&mut self, msg: String) {
        if self.mmio_log.len() >= 64 {
            self.mmio_log.pop_front();
        }
        self.mmio_log.push_back(msg);
    }

    /// Executes the SH-4A `LDTLB` instruction using current `PTEH`, `PTEL`, and `MMUCR.URC`.
    /// Increments `MMUCR.URC` (bits 15..10) on UTLB access, wrapping to 0 when reaching `URB`
    /// (if `URB > 0`) or 64. Verified on physical SH7305 silicon: `LDTLB` itself does NOT
    /// modify `URC` — UTLB accesses increment `URC` instead.
    /// Pure UTLB `MMUCR.URC` increment step (bits 15..10), wrapping to 0 at `URB` (if > 0) or 64.
    #[inline]
    fn next_utlb_urc(mmucr: u32) -> u32 {
        let urc = (mmucr >> 10) & 0x3F;
        let urb = (mmucr >> 18) & 0x3F;
        let next = if urb > 0 && urc + 1 >= urb {
            0
        } else {
            (urc + 1) & 0x3F
        };
        (mmucr & !(0x3F << 10)) | (next << 10)
    }

    #[inline]
    fn tick_utlb_urc(&mut self) {
        self.mmucr = Self::next_utlb_urc(self.mmucr);
    }

    pub fn ldtlb(&mut self) {
        let urc = ((self.mmucr >> 10) & 0x3F) as usize;
        let sz = ((((self.ptel >> 7) & 1) << 1) | ((self.ptel >> 4) & 1)) as u8;

        self.utlb[urc] = TlbEntry {
            vpn: self.pteh & 0xFFFF_FC00,
            asid: (self.pteh & 0xFF) as u8,
            valid: (self.ptel & (1 << 8)) != 0,
            shared: (self.ptel & (1 << 1)) != 0,
            ppn: self.ptel & 0x1FFF_FC00,
            size: sz,
            dirty: (self.ptel & (1 << 2)) != 0,
            pr: ((self.ptel >> 5) & 3) as u8,
            c: (self.ptel & (1 << 3)) != 0,
            wt: (self.ptel & 1) != 0,
        };
    }

    /// Executes SH-4A `PREF @Rn`.
    /// Verified on real fx-9860GII SH7305 silicon (SH4AL-DSP): `QACR0`/`QACR1` are unimplemented
    /// (read 0) and Store Queue bursts at `0xE000_0000` are no-ops; `PREF` acts as a cache hint.
    pub fn pref(&mut self, _vaddr: u32) -> Result<(), BusError> {
        Ok(())
    }

    /// Translates virtual address to `(physical_address, cacheable, copy_back)`.
    fn translate_with_attrs(
        &mut self,
        vaddr: u32,
        is_write: bool,
    ) -> Result<(u32, bool, bool), BusError> {
        // Store Queue window (0xE000_0000..0xE3FF_FFFF) is accessible in user mode when MMUCR.SQMD == 0
        if (0xE000_0000..0xE400_0000).contains(&vaddr) {
            if !self.privileged && (self.mmucr & (1 << 9)) != 0 {
                return Err(BusError::AddressError {
                    addr: vaddr,
                    is_write,
                });
            }
            return Ok((vaddr, false, false));
        }
        // User mode cannot access P1..P4 (0x8000_0000..0xFFFF_FFFF)
        if !self.privileged && vaddr >= 0x8000_0000 {
            return Err(BusError::AddressError {
                addr: vaddr,
                is_write,
            });
        }
        // P4: 0xE000_0000..0xFFFF_FFFF (direct on-chip space, uncached)
        if vaddr >= 0xE000_0000 {
            return Ok((vaddr, false, false));
        }
        // P1 (0x8000_0000..0x9FFF_FFFF): cached.
        // Verified live on physical fx-9860GII SH7305 silicon (`calc_rpc probe cache`) AND required
        // by Casio's own cold-boot ROM (`0xA000_F670` pushes PR to P1 `0x8801_BFE0` with `CCR=0x0105`,
        // then immediately calls `0xA000_07B8` to invalidate+disable caches before popping PR):
        // P1 writes to CS2 RAM are write-through (no write-allocate) even with `CCR=0x0105`.
        if (0x8000_0000..0xA000_0000).contains(&vaddr) {
            return Ok((vaddr & 0x1FFF_FFFF, true, false));
        }
        // P2 (0xA000_0000..0xBFFF_FFFF): uncached direct
        if (0xA000_0000..0xC000_0000).contains(&vaddr) {
            return Ok((vaddr & 0x1FFF_FFFF, false, false));
        }
        // P0 or P3: check MMUCR.AT (bit 0)
        if (self.mmucr & 1) == 0 {
            let cb = (self.ccr & (1 << 1)) == 0;
            return Ok((vaddr & 0x1FFF_FFFF, true, cb));
        }
        let asid = (self.pteh & 0xFF) as u8;
        let single_vm = (self.mmucr & (1 << 8)) != 0;
        self.tick_utlb_urc();
        for entry in &self.utlb {
            if entry.matches(vaddr, asid, single_vm) {
                if !entry.allows(is_write, self.privileged) {
                    self.tea = vaddr;
                    self.pteh = (vaddr & 0xFFFF_FC00) | (asid as u32);
                    return Err(BusError::TlbProtection {
                        addr: vaddr,
                        is_write,
                    });
                }
                if is_write && !entry.dirty {
                    self.tea = vaddr;
                    self.pteh = (vaddr & 0xFFFF_FC00) | (asid as u32);
                    return Err(BusError::InitialPageWrite { addr: vaddr });
                }
                let cb = !entry.wt && (self.ccr & (1 << 1)) == 0;
                return Ok((entry.translate(vaddr), entry.c, cb));
            }
        }
        // TLB miss: latch TEA and PTEH.VPN
        self.tea = vaddr;
        self.pteh = (vaddr & 0xFFFF_FC00) | (asid as u32);
        Err(BusError::TlbMiss {
            addr: vaddr,
            is_write,
        })
    }

    /// Translates virtual address to physical address (or P4 direct address).
    pub fn translate(&mut self, vaddr: u32, is_write: bool) -> Result<u32, BusError> {
        Ok(self.translate_with_attrs(vaddr, is_write)?.0)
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

    /// `OCBI @Rn`: invalidate O-Cache line without write-back (no-op on uncacheable P2/P4/C=0 addresses; verified on SH7305 silicon).
    pub fn ocbi(&mut self, vaddr: u32) -> Result<(), BusError> {
        let (paddr, cacheable, _) = self.translate_with_attrs(vaddr, false)?;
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

    /// Updates a 6-bit SH-4A ITLB LRU matrix (`MMUCR[31:26]`) when `way` (0..4) is accessed.
    #[inline]
    fn update_itlb_lrui(mut lrui: u32, way: usize) -> u32 {
        lrui &= 0x3F;
        match way & 3 {
            0 => lrui &= 0b00_0111,
            1 => lrui = (lrui & 0b11_1001) | 0b10_0000,
            2 => lrui = (lrui & 0b11_1110) | 0b01_0100,
            _ => lrui |= 0b00_1011,
        }
        lrui
    }

    /// Selects the ITLB replacement victim from a 6-bit `MMUCR.LRUI` matrix.
    #[inline]
    fn pick_itlb_lru_victim(lrui: u32) -> usize {
        let lrui = lrui & 0x3F;
        if (lrui & 0b11_1000) == 0b11_1000 {
            0
        } else if (lrui & 0b10_0110) == 0b00_0110 {
            1
        } else if (lrui & 0b01_0101) == 0b00_0001 {
            2
        } else if (lrui & 0b00_1011) == 0b00_0000 {
            3
        } else {
            0
        }
    }

    /// Updates the SH-4A 6-bit ITLB LRU matrix (`MMUCR[31:26]`) when `way` (0..4) is accessed.
    fn touch_itlb_lru(&mut self, way: usize) {
        let lrui = Self::update_itlb_lrui(self.mmucr >> 26, way);
        self.mmucr = (self.mmucr & !(0x3F << 26)) | (lrui << 26);
    }

    /// Selects the ITLB replacement victim using `MMUCR.LRUI` (`[31:26]`).
    fn itlb_lru_victim(&self) -> usize {
        Self::pick_itlb_lru_victim(self.mmucr >> 26)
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
        // Fast path for P1/P2/P4 or MMU disabled
        let (paddr, cacheable) = if (0x8000_0000..0xA000_0000).contains(&vaddr) {
            (vaddr & 0x1FFF_FFFF, true)
        } else if (0xA000_0000..0xC000_0000).contains(&vaddr) {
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
        if cacheable && (self.ccr & 1) != 0 && self.is_phys_cacheable(paddr) {
            let mut b = [0u8; 1];
            let mut backing = BusBacking {
                flash: &self.flash,
                ram: &mut self.ram,
            };
            self.ocache.read_bytes(paddr, &mut b, &mut backing);
            return Ok(b[0]);
        }
        self.add_p2_wait_states(vaddr, false);
        Ok(self.read8_phys(paddr))
    }

    pub fn read16(&mut self, vaddr: u32) -> Result<u16, BusError> {
        if (vaddr & 1) != 0 {
            return Err(BusError::AddressError {
                addr: vaddr,
                is_write: false,
            });
        }
        let (paddr, cacheable, _) = self.translate_with_attrs(vaddr, false)?;
        if cacheable && (self.ccr & 1) != 0 && self.is_phys_cacheable(paddr) {
            let mut b = [0u8; 2];
            let mut backing = BusBacking {
                flash: &self.flash,
                ram: &mut self.ram,
            };
            self.ocache.read_bytes(paddr, &mut b, &mut backing);
            return Ok(u16::from_be_bytes(b));
        }
        self.add_p2_wait_states(vaddr, false);
        Ok(self.read16_phys(paddr))
    }

    pub fn read32(&mut self, vaddr: u32) -> Result<u32, BusError> {
        if (vaddr & 3) != 0 {
            return Err(BusError::AddressError {
                addr: vaddr,
                is_write: false,
            });
        }
        let (paddr, cacheable, _) = self.translate_with_attrs(vaddr, false)?;
        if cacheable && (self.ccr & 1) != 0 && self.is_phys_cacheable(paddr) {
            let mut b = [0u8; 4];
            let mut backing = BusBacking {
                flash: &self.flash,
                ram: &mut self.ram,
            };
            self.ocache.read_bytes(paddr, &mut b, &mut backing);
            return Ok(u32::from_be_bytes(b));
        }
        self.add_p2_wait_states(vaddr, true);
        Ok(self.read32_phys(paddr))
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
                return Ok(());
            }
            self.ocache.write_through_update(paddr, &[value]);
        }
        self.add_p2_wait_states(vaddr, false);
        self.write8_phys(paddr, value);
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
                return Ok(());
            }
            self.ocache.write_through_update(paddr, &bytes);
        }
        self.add_p2_wait_states(vaddr, false);
        self.write16_phys(paddr, value);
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
                return Ok(());
            }
            self.ocache.write_through_update(paddr, &bytes);
        }
        self.add_p2_wait_states(vaddr, true);
        self.write32_phys(paddr, value);
        Ok(())
    }

    /// Non-mutating debug read for the inspector UI (reads P1/P2/physical directly).
    pub fn peek8(&self, vaddr: u32) -> u8 {
        let paddr = if vaddr >= 0xE000_0000 {
            vaddr
        } else {
            vaddr & 0x1FFF_FFFF
        };
        if (paddr as usize) < self.flash.len() {
            return self.flash[paddr as usize];
        }
        if (0x0800_0000..0x0800_0000 + self.ram.len() as u32).contains(&paddr) {
            return self.ram[(paddr - 0x0800_0000) as usize];
        }
        if (0xE500_7000..0xE500_7000 + XRAM_SIZE as u32).contains(&paddr) {
            return self.xram[(paddr - 0xE500_7000) as usize];
        }
        if (0xE501_7000..0xE501_7000 + YRAM_SIZE as u32).contains(&paddr) {
            return self.yram[(paddr - 0xE501_7000) as usize];
        }
        if (0xE520_0000..0xE520_0000 + ILRAM_SIZE as u32).contains(&paddr) {
            return self.ilram[(paddr - 0xE520_0000) as usize];
        }
        if (0xFD80_0000..0xFD80_0000 + RSRAM_SIZE as u32).contains(&paddr) {
            return self.rsram[(paddr - 0xFD80_0000) as usize];
        }
        0
    }

    pub fn peek16(&self, vaddr: u32) -> u16 {
        let hi = self.peek8(vaddr) as u16;
        let lo = self.peek8(vaddr.wrapping_add(1)) as u16;
        (hi << 8) | lo
    }

    // ---- Physical / P4 dispatch ----

    fn read8_phys(&mut self, addr: u32) -> u8 {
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

    fn read16_phys(&mut self, addr: u32) -> u16 {
        if (addr as usize) + 1 < self.flash.len() {
            match self.flash_state {
                FlashState::Autoselect => return self.flash_autoselect16(addr),
                FlashState::CfiQuery => return self.flash_cfi16(addr),
                FlashState::ProgramError { status } => return status,
                _ => {}
            }
            let i = addr as usize;
            return u16::from_be_bytes([self.flash[i], self.flash[i + 1]]);
        }
        if (0x0800_0000..0x0810_0000).contains(&addr) {
            let i = ((addr - 0x0800_0000) as usize) % self.ram.len();
            return u16::from_be_bytes([self.ram[i], self.ram[(i + 1) % self.ram.len()]]);
        }
        if (0x0400_0000..0x0500_0000).contains(&addr) {
            let p2 = addr | 0xA000_0000;
            return self.read16_mmio(p2);
        }
        if (0xFE00_8000..0xFE00_8100).contains(&addr) {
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

    fn read32_phys(&mut self, addr: u32) -> u32 {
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
            let idx = ((addr >> 8) & 0x3F) as usize;
            let e = &self.utlb[idx];
            return (e.vpn & 0xFFFF_FC00)
                | (if e.dirty { 1 << 9 } else { 0 })
                | (if e.valid { 1 << 8 } else { 0 })
                | (e.asid as u32);
        }
        if (0xF700_0000..0xF800_0000).contains(&addr) {
            let idx = ((addr >> 8) & 0x3F) as usize;
            let e = &self.utlb[idx];
            return (e.ppn & 0x1FFF_FC00)
                | (if e.valid { 1 << 8 } else { 0 })
                | (((e.size as u32 >> 1) & 1) << 7)
                | (((e.pr as u32) & 3) << 5)
                | (((e.size as u32) & 1) << 4)
                | (if e.c { 1 << 3 } else { 0 })
                | (if e.dirty { 1 << 2 } else { 0 })
                | (if e.shared { 1 << 1 } else { 0 })
                | (if e.wt { 1 } else { 0 });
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
            let idx = ((addr >> 8) & 0x03) as usize;
            let e = &self.itlb[idx];
            return (e.vpn & 0xFFFF_FC00) | (if e.valid { 1 << 8 } else { 0 }) | (e.asid as u32);
        }
        if (0xF300_0000..0xF400_0000).contains(&addr) {
            let idx = ((addr >> 8) & 0x03) as usize;
            let e = &self.itlb[idx];
            return (e.ppn & 0x1FFF_FC00)
                | (if e.valid { 1 << 8 } else { 0 })
                | (((e.size as u32 >> 1) & 1) << 7)
                | (((e.pr as u32) & 3) << 5)
                | (((e.size as u32) & 1) << 4)
                | (if e.c { 1 << 3 } else { 0 })
                | (if e.shared { 1 << 1 } else { 0 });
        }
        // Memory-mapped Operand Cache arrays (0xF400 addr, 0xF500 data)
        if (0xF400_0000..0xF500_0000).contains(&addr) {
            return self.ocache.read_addr_array(addr);
        }
        if (0xF500_0000..0xF600_0000).contains(&addr) {
            return self.ocache.read_data_array(addr);
        }
        if (0xFE00_8000..0xFE00_8100).contains(&addr) {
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

    fn write8_phys(&mut self, addr: u32, value: u8) {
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

    fn write16_phys(&mut self, addr: u32, value: u16) {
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
            if (self.cpg.mstpcr0 & (1 << 21)) != 0 {
                return;
            }
            let aligned = addr & !3;
            let mut val = value;
            if addr == 0xFE00_8060 {
                let prev = (self.mmio_fallback.get(&aligned).copied().unwrap_or(0) >> 16) as u16;
                if (prev & 0x0004) != 0 && (val & 0x0004) == 0 {
                    if (self.dmac_te_read & 0x40) != 0 {
                        self.dmac_te_read &= !0x40;
                    } else {
                        val |= 0x0004;
                    }
                }
            }
            let entry = self.mmio_fallback.entry(aligned).or_insert(0);
            if (addr & 2) == 0 {
                *entry = (*entry & 0x0000_FFFF) | ((val as u32) << 16);
            } else {
                *entry = (*entry & 0xFFFF_0000) | (val as u32);
            }
            // Enabling DMAOR.DME (0xFE00_8060 bit 0) runs any already-armed DMAC channels
            if addr == 0xFE00_8060 && (val & 0x0007) == 0x0001 {
                for chcr_off in [0x2Cu32, 0x3C, 0x4C, 0x5C, 0x7C, 0x8C] {
                    let chcr_addr = 0xFE00_8000 + chcr_off;
                    if let Some(&chcr) = self.mmio_fallback.get(&chcr_addr)
                        && (chcr & 3) == 1
                    {
                        self.write32_dmac(chcr_addr, chcr);
                    }
                }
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

    fn write32_phys(&mut self, addr: u32, value: u32) {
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
            if (self.cpg.mstpcr0 & (1 << 21)) == 0 {
                self.write32_dmac(addr, value);
            }
            return;
        }
        if (0xFEC1_0000..0xFEC1_0100).contains(&addr) || (0xFF2F_0000..0xFF2F_0100).contains(&addr)
        {
            self.mmio_fallback.insert(addr, value);
            return;
        }
        // Memory-mapped I-Cache arrays (0xF000 addr, 0xF100 data)
        if (0xF000_0000..0xF100_0000).contains(&addr) {
            self.icache.write_addr_array(addr, value, |_, _| {});
            return;
        }
        if (0xF100_0000..0xF200_0000).contains(&addr) {
            self.icache.write_data_array(addr, value);
            return;
        }
        // Memory-mapped ITLB arrays (0xF200_0000 addr array, 0xF300_0000 data array)
        if (0xF200_0000..0xF300_0000).contains(&addr) {
            let associative = (addr & 0x80) != 0;
            let vpn = value & 0xFFFF_FC00;
            let asid = (value & 0xFF) as u8;
            let valid = (value & (1 << 8)) != 0;
            if associative {
                let single_vm = (self.mmucr & (1 << 8)) != 0;
                for e in &mut self.itlb {
                    if e.matches(vpn, asid, single_vm) {
                        e.valid = valid;
                    }
                }
            } else {
                let idx = ((addr >> 8) & 0x03) as usize;
                self.itlb[idx].vpn = vpn;
                self.itlb[idx].asid = asid;
                self.itlb[idx].valid = valid;
            }
            return;
        }
        if (0xF300_0000..0xF400_0000).contains(&addr) {
            let idx = ((addr >> 8) & 0x03) as usize;
            let sz = ((((value >> 7) & 1) << 1) | ((value >> 4) & 1)) as u8;
            self.itlb[idx].ppn = value & 0x1FFF_FC00;
            self.itlb[idx].valid = (value & (1 << 8)) != 0;
            self.itlb[idx].pr = ((value >> 5) & 3) as u8;
            self.itlb[idx].c = (value & (1 << 3)) != 0;
            self.itlb[idx].shared = (value & (1 << 1)) != 0;
            self.itlb[idx].size = sz;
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
            let associative = (addr & 0x80) != 0;
            let vpn = value & 0xFFFF_FC00;
            let asid = (value & 0xFF) as u8;
            let valid = (value & (1 << 8)) != 0;
            let dirty = (value & (1 << 9)) != 0;
            if associative {
                let single_vm = (self.mmucr & (1 << 8)) != 0;
                for e in &mut self.utlb {
                    if e.matches(vpn, asid, single_vm) {
                        e.valid = valid;
                        e.dirty = dirty;
                    }
                }
            } else {
                let idx = ((addr >> 8) & 0x3F) as usize;
                self.utlb[idx].vpn = vpn;
                self.utlb[idx].asid = asid;
                self.utlb[idx].valid = valid;
                self.utlb[idx].dirty = dirty;
            }
            return;
        }
        if (0xF700_0000..0xF800_0000).contains(&addr) {
            let idx = ((addr >> 8) & 0x3F) as usize;
            let sz = ((((value >> 7) & 1) << 1) | ((value >> 4) & 1)) as u8;
            self.utlb[idx].ppn = value & 0x1FFF_FC00;
            self.utlb[idx].valid = (value & (1 << 8)) != 0;
            self.utlb[idx].pr = ((value >> 5) & 3) as u8;
            self.utlb[idx].c = (value & (1 << 3)) != 0;
            self.utlb[idx].shared = (value & (1 << 1)) != 0;
            self.utlb[idx].wt = (value & 1) != 0;
            self.utlb[idx].size = sz;
            self.utlb[idx].dirty = (value & (1 << 2)) != 0;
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

    // ---- CCN / MMU control registers ----

    fn read_ccn(&self, addr: u32) -> u32 {
        match addr {
            0xFF00_0000 => self.pteh,
            0xFF00_0004 => self.ptel,
            0xFF00_0008 => self.ttb,
            0xFF00_000C => self.tea,
            0xFF00_0010 => self.mmucr,
            0xFF00_001C => self.ccr,
            0xFF00_0020 => self.tra,
            0xFF00_0024 => self.expevt,
            0xFF00_0028 => self.intevt,
            0xFF00_0030 => 0x1030_0B00, // PVR: SH-4A (SH7305)
            0xFF00_0034 => self.ptea,
            // Verified on real SH7305 silicon: QACR0/QACR1 are unimplemented (always read 0).
            0xFF00_0038 | 0xFF00_003C => 0,
            0xFF00_0044 => 0x0000_2C00, // PRR: SH7305
            0xFF00_0070 => self.pascr,
            0xFF00_0078 => self.irmcr,
            _ => 0,
        }
    }

    fn write_ccn(&mut self, addr: u32, value: u32) {
        match addr {
            0xFF00_0000 => self.pteh = value,
            0xFF00_0004 => self.ptel = value,
            0xFF00_0008 => self.ttb = value,
            0xFF00_000C => self.tea = value,
            0xFF00_0010 => {
                // MMUCR.TI (bit 2): invalidate all UTLB and ITLB entries
                if (value & (1 << 2)) != 0 {
                    for e in &mut self.utlb {
                        e.valid = false;
                    }
                    for e in &mut self.itlb {
                        e.valid = false;
                    }
                }
                self.mmucr = value & !(1 << 2);
            }
            0xFF00_001C => {
                // CCR: ICI (bit 11) and OCI (bit 3) are write-only cache-invalidate triggers that auto-clear
                if (value & 0x0008) != 0 {
                    self.ocache.invalidate_all();
                }
                if (value & 0x0800) != 0 {
                    self.icache.invalidate_all();
                }
                self.ccr = value & !0x0808;
            }
            0xFF00_0020 => self.tra = value,
            0xFF00_0024 => self.expevt = value,
            0xFF00_0028 => self.intevt = value,
            0xFF00_0034 => self.ptea = value,
            0xFF00_0038 | 0xFF00_003C => {} // QACR0/QACR1 unimplemented on SH7305
            0xFF00_0070 => self.pascr = value,
            0xFF00_0078 => self.irmcr = value,
            _ => {}
        }
    }

    /// Ticks the SH7305 RWDT (`0xA452_0000`) at 32.768 kHz `RCLK` divided by `RWTCSR.CKS[2:0]`.
    pub fn tick_wdt(&mut self, cpu_cycles: u32, cpu_hz: u32) {
        // RWTCSR bit 7 (TME = 0x80) enables counting.
        if (self.wdt_csr & 0x80) == 0 || cpu_hz == 0 {
            return;
        }
        const RCLK_HZ: u64 = 32_768;
        const DIVS: [u64; 8] = [1, 64, 128, 256, 512, 1024, 4096, 8192];
        let div = DIVS[(self.wdt_csr & 7) as usize];
        self.wdt_acc += (cpu_cycles as u64) * RCLK_HZ;
        let denom = (cpu_hz as u64) * div;
        let ticks = self.wdt_acc / denom;
        self.wdt_acc %= denom;
        if ticks > 0 {
            let sum = (self.wdt_cnt as u64) + ticks;
            if sum >= 256 {
                // Set IOVF (bit 4) in interval timer mode or WOVF (bit 5) in watchdog mode
                if (self.wdt_csr & 0x40) != 0 {
                    self.wdt_csr |= 0x20;
                } else {
                    self.wdt_csr |= 0x10;
                }
            }
            self.wdt_cnt = (sum & 0xFF) as u8;
        }
    }

    // ---- MMIO peripheral dispatch (0xA4xx_xxxx) ----

    fn read8_mmio(&mut self, addr: u32) -> u8 {
        match addr {
            0xA405_0100..=0xA405_01FF => self.gpio.read8(addr),
            0xA441_0000..=0xA441_002F => {
                if (self.cpg.mstpcr0 & (1 << 7)) == 0 {
                    self.scif.read8(addr - 0xA441_0000)
                } else {
                    0
                }
            }
            0xA449_0000..=0xA449_002F => self.tmu.read8(addr - 0xA449_0000),
            0xA44D_0030..=0xA44D_00EF => self.etmu.read8(addr),
            0xA44B_0000..=0xA44B_001F => self.keysc.read8(addr - 0xA44B_0000),
            0xA44C_0000..=0xA44C_002F => match addr - 0xA44C_0000 {
                0x00 => (self.pmu_ctrl0 >> 8) as u8,
                0x01 => self.pmu_ctrl0 as u8,
                0x04 => (self.pmu_ctrl4 >> 8) as u8,
                0x05 => self.pmu_ctrl4 as u8,
                0x06 => self.pmu_ctrl6,
                0x20 => self.pmu_mode,
                _ => 0,
            },
            0xA4CF_0000..=0xA4CF_00FF => {
                if (self.cpg.mstpcr2 & (1 << 17)) == 0 {
                    let w = self.sdhi_regs[((addr - 0xA4CF_0000) >> 1) as usize & 0x7F];
                    if (addr & 1) == 0 {
                        (w >> 8) as u8
                    } else {
                        w as u8
                    }
                } else {
                    0
                }
            }
            0xA4D8_0000..=0xA4D8_00FF => self.usb.read8(addr - 0xA4D8_0000),
            // Verified live on physical SH7305 silicon: 0xA452_0000..0xA452_0007 (RWDT) always reads 0
            // across all MSTPCR0/MSTPCR2 states and widths (RAZ/WI on SH7305).
            0xA452_0000 | 0xA452_0004 => 0,
            0xA413_FEC0..=0xA413_FEDF => self.rtc.read8(addr - 0xA413_FEC0),
            0xA408_0080..=0xA408_00FF | 0xA414_0024 | 0xA414_0044 | 0xA414_0064 => {
                self.intc.read8(addr)
            }
            _ => {
                let word = self.mmio_fallback.get(&(addr & !3)).copied().unwrap_or(0);
                let shift = (3 - (addr & 3)) * 8;
                let v = (word >> shift) as u8;
                if let Some(a) = &mut self.audit {
                    a.record_unhandled(false, 1, addr, v as u32);
                }
                v
            }
        }
    }

    fn read16_mmio(&mut self, addr: u32) -> u16 {
        match addr {
            0xA405_0100..=0xA405_01FF => self.gpio.read16(addr),
            0xA441_0000..=0xA441_002F => {
                if (self.cpg.mstpcr0 & (1 << 7)) == 0 {
                    self.scif.read16(addr - 0xA441_0000)
                } else {
                    0
                }
            }
            0xA449_0000..=0xA449_002F => self.tmu.read16(addr - 0xA449_0000),
            0xA44A_0000..=0xA44A_007F => self.cmt.read16(addr),
            0xA44B_0000..=0xA44B_001F => self.keysc.read16(addr - 0xA44B_0000),
            0xA44C_0000..=0xA44C_002F => match addr - 0xA44C_0000 {
                0x00 => self.pmu_ctrl0,
                0x04 => self.pmu_ctrl4,
                0x20 => (self.pmu_mode as u16) << 8,
                _ => 0,
            },
            0xA452_0000 | 0xA452_0004 => 0,
            0xA461_0080..=0xA461_009F => self.read16_adc(addr),
            0xA413_FEC0..=0xA413_FEDF => self.rtc.read16(addr - 0xA413_FEC0),
            0xA4CB_0010..=0xA4CB_001F => self.bcd.read16(addr),
            0xA4CF_0000..=0xA4CF_00FF => {
                if (self.cpg.mstpcr2 & (1 << 17)) == 0 {
                    let off = (addr - 0xA4CF_0000) & 0xFE;
                    match off {
                        // SD_INFO2 (+0x1E): bit 13 (SCLKDIVEN) ready when idle
                        0x1E => self.sdhi_regs[(off >> 1) as usize] | 0x2000,
                        _ => self.sdhi_regs[(off >> 1) as usize],
                    }
                } else {
                    0
                }
            }
            0xA4D8_0000..=0xA4D8_00FF => self.usb.read16(addr - 0xA4D8_0000),
            0xA408_0000..=0xA408_007F | 0xA414_0010..=0xA414_003F => self.intc.read16(addr),
            _ => {
                let word = self.mmio_fallback.get(&(addr & !3)).copied().unwrap_or(0);
                let v = if (addr & 2) == 0 {
                    (word >> 16) as u16
                } else {
                    word as u16
                };
                if let Some(a) = &mut self.audit {
                    a.record_unhandled(false, 2, addr, v as u32);
                }
                v
            }
        }
    }

    fn read32_mmio(&mut self, addr: u32) -> u32 {
        match addr {
            0xA415_0000..=0xA415_0064 => self.cpg.read32(addr),
            0xA449_0000..=0xA449_002F => self.tmu.read32(addr - 0xA449_0000),
            0xA44A_0000..=0xA44A_007F => self.cmt.read32(addr),
            0xA44D_0030..=0xA44D_00EF => self.etmu.read32(addr),
            0xA4CB_0010..=0xA4CB_001F => self.bcd.read32(addr),
            0xA4CF_0000..=0xA4CF_00FF => {
                let hi = self.read16_mmio(addr) as u32;
                let lo = self.read16_mmio(addr + 2) as u32;
                (hi << 16) | lo
            }
            0xA4D8_0000..=0xA4D8_00FF => self.usb.read32(addr - 0xA4D8_0000),
            0xA414_0000..=0xA414_00FF => self.intc.read32(addr),
            _ => {
                let v = self.mmio_fallback.get(&addr).copied().unwrap_or(0);
                if let Some(a) = &mut self.audit {
                    a.record_unhandled(false, 4, addr, v);
                }
                v
            }
        }
    }

    /// SH7305 ADC (`0xA461_0080..0xA461_009F`): `ADDRA..ADDRD` (+0x80..+0x86) and `ADCSR` (+0x88).
    /// Populates the selected channel with a healthy battery level (`0xFFC0`) on conversion start (`ADST`).
    fn read16_adc(&self, addr: u32) -> u16 {
        let aligned = addr & !3;
        let word = self.mmio_fallback.get(&aligned).copied().unwrap_or(0);
        if (addr & 2) == 0 {
            (word >> 16) as u16
        } else {
            word as u16
        }
    }

    fn write16_adc(&mut self, addr: u32, value: u16) {
        let mut v = value;
        // Starting conversion (ADST bit 13 = 0x2000) completes immediately:
        // populate selected channel ADDRA..ADDRD with healthy battery voltage, set ADF (bit 15), and clear ADST.
        if addr == 0xA461_0088 && (v & 0x2000) != 0 {
            let ch = (v & 0x0003) as u32;
            let data_addr = 0xA461_0080 + ch * 2;
            let data_word = self.mmio_fallback.entry(data_addr & !3).or_insert(0);
            if (data_addr & 2) == 0 {
                *data_word = (*data_word & 0x0000_FFFF) | (0xFFC0u32 << 16);
            } else {
                *data_word = (*data_word & 0xFFFF_0000) | 0xFFC0u32;
            }
            v = (v & !0x2000) | 0x8000;
        }
        let aligned = addr & !3;
        let entry = self.mmio_fallback.entry(aligned).or_insert(0);
        if (addr & 2) == 0 {
            *entry = (*entry & 0x0000_FFFF) | ((v as u32) << 16);
        } else {
            *entry = (*entry & 0xFFFF_0000) | (v as u32);
        }
    }

    #[inline]
    fn dmac_ch_from_chcr(addr: u32) -> Option<u8> {
        match addr.wrapping_sub(0xFE00_8000) {
            0x2C => Some(0),
            0x3C => Some(1),
            0x4C => Some(2),
            0x5C => Some(3),
            0x7C => Some(4),
            0x8C => Some(5),
            _ => None,
        }
    }

    /// SH7305 DMAC (`0xFE00_8000..0xFE00_80FF`): channels at +0x20, +0x30, +0x40, +0x50, +0x70, +0x80.
    /// Executes synchronous DMA copy when `CHCR.DE` (bit 0) is enabled and `TE` (bit 1) is clear.
    fn write32_dmac(&mut self, addr: u32, mut value: u32) {
        let Some(ch) = Self::dmac_ch_from_chcr(addr) else {
            self.mmio_fallback.insert(addr, value);
            return;
        };
        // Verified live on physical SH7305 silicon: CHCR.TE (bit 1) can only be cleared
        // by writing 0 AFTER reading TE == 1.
        let prev = self.mmio_fallback.get(&addr).copied().unwrap_or(0);
        if (prev & 2) != 0 && (value & 2) == 0 {
            if (self.dmac_te_read & (1 << ch)) != 0 {
                self.dmac_te_read &= !(1 << ch);
            } else {
                value |= 2;
            }
        }
        self.mmio_fallback.insert(addr, value);
        let intevt = match ch {
            0 => 0x800u32,
            1 => 0x820,
            2 => 0x840,
            3 => 0x860,
            4 => 0xB80,
            _ => 0xBA0,
        };
        let de = (value & 1) != 0;
        let te = (value & 2) != 0;
        let ie = (value & 4) != 0;
        if !te {
            self.intc.clear(intevt);
        }
        // Verified on real SH7305 silicon: DMAOR (0xFE00_8060, 16-bit) must have DME=1 and AE=NMIF=0.
        let dmaor = (self.mmio_fallback.get(&0xFE00_8060).copied().unwrap_or(0) >> 16) as u16;
        if !de || te || (dmaor & 0x0007) != 0x0001 {
            return;
        }
        let base = addr - 0x0C;
        let mut sar = self.mmio_fallback.get(&base).copied().unwrap_or(0);
        let mut dar = self.mmio_fallback.get(&(base + 4)).copied().unwrap_or(0);
        let count = self.mmio_fallback.get(&(base + 8)).copied().unwrap_or(0) & 0x00FF_FFFF;

        // TS bits: (bit 20 << 2) | bits 4..3 -> 0=1B, 1=2B, 2=4B, 3=16B, 4=32B
        let ts = (((value >> 20) & 1) << 2) | ((value >> 3) & 3);
        let unit: u32 = match ts {
            0 => 1,
            1 => 2,
            2 => 4,
            3 => 16,
            4 => 32,
            _ => 1,
        };
        let sm = (value >> 12) & 3; // 1=inc, 2=dec, 0=fixed
        let dm = (value >> 14) & 3; // 1=inc, 2=dec, 0=fixed
        // Verified live on SH7305 silicon (`probe silicon-mbt` + `fuzz dmac`):
        // - TS=4 (32B burst): decrement mode (SM/DM == 2) leaves SAR/DAR fixed (no AE).
        // - TS=3 (16B burst): decrement mode steps by -4 per beat; any beat with misaligned
        //   SAR/DAR (bits 3..0 != 0) latches DMAOR.AE (bit 2) and skips that beat's transfer.
        let eff_sm = if ts == 4 && sm == 2 { 0 } else { sm };
        let eff_dm = if ts == 4 && dm == 2 { 0 } else { dm };
        let sm_dec_step = if ts == 3 { 4 } else { unit };
        let dm_dec_step = if ts == 3 { 4 } else { unit };

        let total_transfers = count.min(0x40000);
        if let Some(a) = &mut self.audit
            && a.dmac_ops.len() < 128
        {
            a.dmac_ops.push((addr, sar, dar, count, value));
        }
        for _ in 0..total_transfers {
            // Preserve P4 on-chip RAM addresses (XRAM/YRAM/ILRAM/RSRAM >= 0xE000_0000);
            // mask P1/P2/physical addresses into 29-bit physical space.
            let src_p = if sar >= 0xE000_0000 {
                sar
            } else {
                sar & 0x1FFF_FFFF
            };
            let dst_p = if dar >= 0xE000_0000 {
                dar
            } else {
                dar & 0x1FFF_FFFF
            };
            if ts == 3 && ((src_p & 0xF) != 0 || (dst_p & 0xF) != 0) {
                let dmaor_entry = self.mmio_fallback.entry(0xFE00_8060).or_insert(0);
                *dmaor_entry |= 0x0004 << 16;
            } else {
                match unit {
                    1 => {
                        let b = self.read8_phys(src_p);
                        self.write8_phys(dst_p, b);
                    }
                    2 => {
                        let w = self.read16_phys(src_p);
                        self.write16_phys(dst_p, w);
                    }
                    4 => {
                        let l = self.read32_phys(src_p);
                        self.write32_phys(dst_p, l);
                    }
                    _ => {
                        for k in (0..unit).step_by(4) {
                            let l = self.read32_phys(src_p.wrapping_add(k));
                            self.write32_phys(dst_p.wrapping_add(k), l);
                        }
                    }
                }
            }
            match eff_sm {
                1 => sar = sar.wrapping_add(unit),
                2 => sar = sar.wrapping_sub(sm_dec_step),
                _ => {}
            }
            match eff_dm {
                1 => dar = dar.wrapping_add(unit),
                2 => dar = dar.wrapping_sub(dm_dec_step),
                _ => {}
            }
        }

        self.mmio_fallback.insert(base, sar);
        self.mmio_fallback.insert(base + 4, dar);
        self.mmio_fallback.insert(base + 8, 0);
        // Set TE (bit 1) = Transfer End!
        self.mmio_fallback.insert(addr, value | 2);
        if ie {
            self.intc.raise(intevt);
        }
    }

    /// Synchronizes peripheral IRQ lines into `INTC` immediately on flag/enable writes.
    pub(crate) fn sync_tmu_irqs(&mut self) {
        for (ch, &intevt) in TMU_INT_EVENTS.iter().enumerate() {
            let tcr = self.tmu.channels[ch].tcr;
            if (tcr & (1 << 8)) != 0 && (tcr & (1 << 5)) != 0 {
                self.intc.raise(intevt);
            } else {
                self.intc.clear(intevt);
            }
        }
    }

    pub(crate) fn sync_etmu_irqs(&mut self) {
        for (ch, &intevt) in ETMU_INT_EVENTS.iter().enumerate() {
            if (self.etmu.channels[ch].tcr & 0x03) == 0x03 {
                self.intc.raise(intevt);
            } else {
                self.intc.clear(intevt);
            }
        }
    }

    pub(crate) fn sync_rtc_irqs(&mut self) {
        if self.rtc.is_alarm_irq_pending() {
            self.intc.raise(0xA80);
        } else {
            self.intc.clear(0xA80);
        }
        if self.rtc.is_periodic_irq_pending() {
            self.intc.raise(0xAA0);
        } else {
            self.intc.clear(0xAA0);
        }
        if self.rtc.is_carry_irq_pending() {
            self.intc.raise(0xAC0);
        } else {
            self.intc.clear(0xAC0);
        }
    }

    pub(crate) fn sync_keysc_irq(&mut self) {
        if self.keysc.is_irq_pending() {
            self.intc.raise(0xBE0);
        } else {
            self.intc.clear(0xBE0);
        }
    }

    fn write8_mmio(&mut self, addr: u32, value: u8) {
        match addr {
            0xA405_0100..=0xA405_01FF => self.gpio.write8(addr, value),
            0xA441_0000..=0xA441_002F => {
                if (self.cpg.mstpcr0 & (1 << 7)) == 0 {
                    self.scif.write8(addr - 0xA441_0000, value);
                }
            }
            0xA449_0000..=0xA449_002F => self.tmu.write8(addr - 0xA449_0000, value),
            0xA44D_0030..=0xA44D_00EF => {
                self.etmu.write8(addr, value);
                self.sync_etmu_irqs();
            }
            0xA44B_0000..=0xA44B_001F => {
                self.keysc.write8(addr - 0xA44B_0000, value);
                self.sync_keysc_irq();
            }
            0xA44C_0000..=0xA44C_002F => match addr - 0xA44C_0000 {
                0x00 => self.pmu_ctrl0 = (self.pmu_ctrl0 & 0x00FF) | ((value as u16) << 8),
                0x01 => self.pmu_ctrl0 = (self.pmu_ctrl0 & 0xFF00) | (value as u16),
                0x04 => self.pmu_ctrl4 = (self.pmu_ctrl4 & 0x00FF) | ((value as u16) << 8),
                0x05 => self.pmu_ctrl4 = (self.pmu_ctrl4 & 0xFF00) | (value as u16),
                0x06 => self.pmu_ctrl6 = value,
                0x20 => self.pmu_mode = value,
                _ => {}
            },
            0xA4CF_0000..=0xA4CF_00FF => {
                if (self.cpg.mstpcr2 & (1 << 17)) == 0 {
                    let idx = ((addr - 0xA4CF_0000) >> 1) as usize & 0x7F;
                    if (addr & 1) == 0 {
                        self.sdhi_regs[idx] =
                            (self.sdhi_regs[idx] & 0x00FF) | ((value as u16) << 8);
                    } else {
                        self.sdhi_regs[idx] = (self.sdhi_regs[idx] & 0xFF00) | (value as u16);
                    }
                }
            }
            0xA4D8_0000..=0xA4D8_00FF => {
                self.usb.write8(addr - 0xA4D8_0000, value);
                if self.usb.is_irq_pending() {
                    self.intc.raise(0xA20);
                } else {
                    self.intc.clear(0xA20);
                }
            }
            0xA413_FEC0..=0xA413_FEDF => {
                self.rtc.write8(addr - 0xA413_FEC0, value);
                self.sync_rtc_irqs();
            }
            0xA408_0080..=0xA408_00FF | 0xA414_0024 | 0xA414_0044 | 0xA414_0064 => {
                self.intc.write8(addr, value)
            }
            _ => {
                let aligned = addr & !3;
                let shift = (3 - (addr & 3)) * 8;
                let entry = self.mmio_fallback.entry(aligned).or_insert(0);
                *entry = (*entry & !(0xFF << shift)) | ((value as u32) << shift);
                if let Some(a) = &mut self.audit {
                    a.record_unhandled(true, 1, addr, value as u32);
                }
                self.log_mmio(format!("W8  0x{addr:08X} = 0x{value:02X}"));
            }
        }
    }

    fn write16_mmio(&mut self, addr: u32, value: u16) {
        match addr {
            0xA405_0100..=0xA405_01FF => self.gpio.write16(addr, value),
            0xA441_0000..=0xA441_002F => {
                if (self.cpg.mstpcr0 & (1 << 7)) == 0 {
                    self.scif.write16(addr - 0xA441_0000, value);
                }
            }
            0xA449_0000..=0xA449_002F => {
                self.tmu.write16(addr - 0xA449_0000, value);
                self.sync_tmu_irqs();
            }
            0xA44A_0000..=0xA44A_007F => self.cmt.write16(addr, value),
            0xA44B_0000..=0xA44B_001F => {
                self.keysc.write16(addr - 0xA44B_0000, value);
                self.sync_keysc_irq();
            }
            0xA44C_0000..=0xA44C_002F => match addr - 0xA44C_0000 {
                0x00 => self.pmu_ctrl0 = value,
                0x04 => self.pmu_ctrl4 = value,
                0x06 => {}
                0x20 => self.pmu_mode = (value >> 8) as u8,
                _ => {}
            },
            0xA452_0000 => {
                // RWTCNT requires 0x5A password in upper byte
                if (value >> 8) == 0x5A {
                    self.wdt_cnt = (value & 0xFF) as u8;
                }
            }
            0xA452_0004 => {
                // RWTCSR requires 0xA5 password in upper byte
                if (value >> 8) == 0xA5 {
                    self.wdt_csr = (value & 0xFF) as u8;
                }
            }
            0xA461_0080..=0xA461_009F => self.write16_adc(addr, value),
            0xA413_FEC0..=0xA413_FEDF => {
                self.rtc.write16(addr - 0xA413_FEC0, value);
                self.sync_rtc_irqs();
            }
            0xA4CB_0010..=0xA4CB_001F => self.bcd.write16(addr, value),
            0xA4CF_0000..=0xA4CF_00FF => {
                if (self.cpg.mstpcr2 & (1 << 17)) == 0 {
                    let off = (addr - 0xA4CF_0000) & 0xFE;
                    if off == 0xE0 && (value & 1) == 0 {
                        // SDHI SOFT_RST asserted (active-low)
                        self.sdhi_regs.fill(0);
                        self.dmac_te_read = 0;
                    } else {
                        self.sdhi_regs[(off >> 1) as usize] = value;
                    }
                }
            }
            0xA4D8_0000..=0xA4D8_00FF => {
                self.usb.write16(addr - 0xA4D8_0000, value);
                if self.usb.is_irq_pending() {
                    self.intc.raise(0xA20);
                } else {
                    self.intc.clear(0xA20);
                }
            }
            0xA408_0000..=0xA408_007F | 0xA414_0010..=0xA414_003F => self.intc.write16(addr, value),
            _ => {
                let aligned = addr & !3;
                let entry = self.mmio_fallback.entry(aligned).or_insert(0);
                if (addr & 2) == 0 {
                    *entry = (*entry & 0x0000_FFFF) | ((value as u32) << 16);
                } else {
                    *entry = (*entry & 0xFFFF_0000) | (value as u32);
                }
                if let Some(a) = &mut self.audit {
                    a.record_unhandled(true, 2, addr, value as u32);
                }
                self.log_mmio(format!("W16 0x{addr:08X} = 0x{value:04X}"));
            }
        }
    }

    fn write32_mmio(&mut self, addr: u32, value: u32) {
        match addr {
            0xA415_0000..=0xA415_0064 => {
                if let Some(a) = &mut self.audit
                    && a.cpg_writes.len() < 512
                {
                    a.cpg_writes.push((addr, value));
                }
                self.cpg.write32(addr, value);
            }
            0xA449_0000..=0xA449_002F => self.tmu.write32(addr - 0xA449_0000, value),
            0xA44A_0000..=0xA44A_007F => self.cmt.write32(addr, value),
            0xA44D_0030..=0xA44D_00EF => self.etmu.write32(addr, value),
            0xA4CB_0010..=0xA4CB_001F => self.bcd.write32(addr, value),
            0xA4CF_0000..=0xA4CF_00FF => {
                self.write16_mmio(addr, (value >> 16) as u16);
                self.write16_mmio(addr + 2, value as u16);
            }
            0xA4D8_0000..=0xA4D8_00FF => {
                self.usb.write32(addr - 0xA4D8_0000, value);
                if self.usb.is_irq_pending() {
                    self.intc.raise(0xA20);
                } else {
                    self.intc.clear(0xA20);
                }
            }
            0xA414_0000..=0xA414_00FF => self.intc.write32(addr, value),
            _ => {
                self.mmio_fallback.insert(addr, value);
                if let Some(a) = &mut self.audit {
                    a.record_unhandled(true, 4, addr, value);
                }
                self.log_mmio(format!("W32 0x{addr:08X} = 0x{value:08X}"));
            }
        }
    }

    // ---- NOR Flash (AMD/Spansion S29GL032N command set) ----

    fn flash_read8(&self, offset: usize) -> u8 {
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
        }
    }

    fn flash_write_cmd(&mut self, addr: u32, value: u16, width: usize) {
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
            self.flash_state = FlashState::ReadArray;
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
    use super::*;

    #[test]
    fn mmu_utlb_translates_p0_pages() {
        let mut bus = Bus::new();
        bus.ram[0x1234] = 0xAB;

        // Map virtual 0x0030_0000 -> physical 0x0800_1000 (4 KiB page, PR=1 priv RW, D=1)
        bus.pteh = 0x0030_0000;
        bus.ptel = 0x0800_1000 | (1 << 8) | (1 << 5) | (1 << 4) | (1 << 2); // V=1, PR=1, SZ0=1, D=1
        bus.ldtlb();
        bus.mmucr |= 1; // Enable MMU (AT=1)

        assert_eq!(bus.read8(0x0030_0234), Ok(0xAB));
        assert!(matches!(
            bus.read8(0x0040_0000),
            Err(BusError::TlbMiss {
                addr: 0x0040_0000,
                is_write: false
            })
        ));

        // User mode cannot read PR=1 page -> TlbProtection
        bus.privileged = false;
        assert!(matches!(
            bus.read8(0x0030_0234),
            Err(BusError::TlbProtection {
                addr: 0x0030_0234,
                is_write: false
            })
        ));
        // User mode cannot access P1/P2 -> AddressError
        assert!(matches!(
            bus.read8(0x8800_0000),
            Err(BusError::AddressError {
                addr: 0x8800_0000,
                is_write: false
            })
        ));

        // Clean writable page (PR=3, D=0) raises InitialPageWrite on write
        bus.privileged = true;
        bus.pteh = 0x0031_0000;
        bus.ptel = 0x0800_2000 | (1 << 8) | (3 << 5) | (1 << 4); // V=1, PR=3, SZ0=1, D=0
        bus.ldtlb();
        assert_eq!(
            bus.write8(0x0031_0000, 0x55),
            Err(BusError::InitialPageWrite { addr: 0x0031_0000 })
        );

        // Associative UTLB purge invalidates matching entry
        bus.write32(0xF600_0080, 0x0030_0000).unwrap(); // A=1, V=0
        assert!(matches!(
            bus.read8(0x0030_0234),
            Err(BusError::TlbMiss { .. })
        ));
    }

    #[test]
    fn dmac_copies_memory_and_sets_te() {
        let mut bus = Bus::new();
        for i in 0..16u8 {
            bus.ram[0x100 + i as usize] = 0xA0 + i;
        }
        // Channel 4 base = 0xFE00_8070 (SAR, DAR, TCR, CHCR)
        bus.write32(0xFE00_8070, 0x8800_0100).unwrap();
        bus.write32(0xFE00_8074, 0x8800_0200).unwrap();
        bus.write32(0xFE00_8078, 4).unwrap(); // 4 x 4-byte transfers
        // With DMAOR.DME = 0, channel stays idle (TE = 0, no copy)
        bus.write32(0xFE00_807C, (1 << 14) | (1 << 12) | (2 << 3) | 1)
            .unwrap();
        assert_eq!(bus.read32(0xFE00_807C).unwrap() & 2, 0);
        assert_eq!(bus.ram[0x200], 0);

        // Enabling DMAOR.DME = 1 executes the armed channel immediately
        bus.write16(0xFE00_8060, 0x0001).unwrap();
        assert_eq!(bus.read32(0xFE00_807C).unwrap() & 2, 2); // TE set
        assert_eq!(&bus.ram[0x200..0x210], &bus.ram[0x100..0x110]);
    }

    #[test]
    fn dmac_copies_from_p4_xram_without_masking_high_bits() {
        let mut bus = Bus::new();
        bus.write16(0xFE00_8060, 0x0001).unwrap(); // DMAOR.DME = 1
        for i in 0..32u8 {
            bus.xram[i as usize] = 0x50 + i;
        }
        // Channel 4: fixed SAR = 0xE500_7000 (XRAM), inc DAR = 0x0800_0400, 2x 32B burst
        bus.write32(0xFE00_8070, 0xE500_7000).unwrap();
        bus.write32(0xFE00_8074, 0x0800_0400).unwrap();
        bus.write32(0xFE00_8078, 2).unwrap();
        // TS=4 (bit 20 = 1 -> 32B), DM=1 (bits 15..14), SM=0 (fixed), DE=1
        bus.write32(0xFE00_807C, (1 << 20) | (1 << 14) | 1).unwrap();

        assert_eq!(&bus.ram[0x400..0x420], &bus.xram[0..32]);
        assert_eq!(&bus.ram[0x420..0x440], &bus.xram[0..32]);
    }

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
    fn cmt_and_adc_complete_with_healthy_battery() {
        let mut bus = Bus::new();
        // CMT5 counts at Pphi/32 and sets CMF on compare match while keeping STR5 set
        bus.write16(0xA44A_0060, 0x0005).unwrap();
        bus.write32(0xA44A_0064, 0).unwrap();
        bus.write32(0xA44A_0068, 10).unwrap();
        bus.write16(0xA44A_0000, 0x0020).unwrap();
        bus.cmt.tick(10 * 32);
        assert_eq!(bus.read16(0xA44A_0000).unwrap(), 0x0020);
        assert_eq!(bus.read16(0xA44A_0060).unwrap(), 0x8005);
        assert_eq!(bus.read16(0xA44A_0004).unwrap(), 0x0000);

        // ADC channel 1 (ADDRB at 0xA461_0082) converts while unused channel 0 (ADDRA) stays 0
        bus.write16(0xA461_0088, 0x2041).unwrap();
        assert_eq!(bus.read16(0xA461_0088).unwrap(), 0x8041); // ADF set, ADST auto-cleared
        assert_eq!(bus.read16(0xA461_0080).unwrap(), 0x0000);
        assert_eq!(bus.read16(0xA461_0082).unwrap(), 0xFFC0);
    }

    #[test]
    fn backlight_tracks_port_n_bit_4_active_low() {
        let mut bus = Bus::new();
        assert!(!bus.is_backlight_on());
        bus.write8(0xA405_0138, 0x07).unwrap();
        assert!(bus.is_backlight_on());
        bus.write8(0xA405_0138, 0x17).unwrap();
        assert!(!bus.is_backlight_on());
        // Writing Port N must preserve Port P hardware-ID strap pin at 0xA405_013A
        assert_eq!(bus.read8(0xA405_013A).unwrap() & 1, 1);
    }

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

    #[test]
    fn dmac_clock_gating_and_te_read_before_clear() {
        let mut bus = Bus::new();
        // Gate DMAC OFF via MSTPCR0 bit 21 -> writes ignored and reads return 0
        bus.write32(0xA415_0030, 1 << 21).unwrap();
        bus.write32(0xFE00_8028, 4).unwrap();
        assert_eq!(bus.read32(0xFE00_8028).unwrap(), 0);

        // Un-gate DMAC and run a 4-byte copy
        bus.write32(0xA415_0030, 0).unwrap();
        bus.write32(0xA800_0100, 0xCAFE_BABE).unwrap();
        bus.write16(0xFE00_8060, 0x0001).unwrap(); // DMAOR.DME = 1
        bus.write32(0xFE00_8020, 0x0800_0100).unwrap();
        bus.write32(0xFE00_8024, 0x0800_0200).unwrap();
        bus.write32(0xFE00_8028, 1).unwrap();
        bus.write32(0xFE00_802C, 0x0000_5411).unwrap(); // 4B inc/inc DE=1
        assert_eq!(bus.read32(0xA800_0200).unwrap(), 0xCAFE_BABE);

        // Writing 0 to CHCR0 WITHOUT reading TE==1 first must keep TE=1 (verified on SH7305 silicon)
        bus.write32(0xFE00_802C, 0).unwrap();
        assert_eq!(bus.read32(0xFE00_802C).unwrap() & 2, 2); // now TE==1 has been read
        bus.write32(0xFE00_802C, 0).unwrap();
        assert_eq!(bus.read32(0xFE00_802C).unwrap() & 2, 0); // now cleared
    }

    #[test]
    fn mmu_ldtlb_preserves_urc_and_accesses_increment_urc() {
        let mut bus = Bus::new();
        bus.mmucr = (63 << 18) | (62 << 10) | 1; // URB=63, URC=62, AT=1
        bus.pteh = 0x0200_0055;
        bus.ptel = 0x0800_1000 | 0x0176;
        bus.ldtlb();
        // Verified on SH7305 silicon: LDTLB does not increment URC
        assert_eq!((bus.mmucr >> 10) & 0x3F, 62);
        // Accessing UTLB increments URC (wrapping 62 -> 0 at URB=63)
        let _ = bus.read32(0x0200_0000);
        assert_eq!((bus.mmucr >> 10) & 0x3F, 0);
    }

    #[test]
    fn sdhi_clock_gating_and_pmu_registers() {
        let mut bus = Bus::new();
        // SDHI gated OFF by MSTPCR2 bit 17 -> reads 0
        bus.write32(0xA415_0038, 1 << 17).unwrap();
        bus.write16(0xA4CF_0020, 0x031D).unwrap();
        assert_eq!(bus.read16(0xA4CF_0020).unwrap(), 0);
        // Un-gate SDHI
        bus.write32(0xA415_0038, 0).unwrap();
        bus.write16(0xA4CF_0020, 0x031D).unwrap();
        assert_eq!(bus.read16(0xA4CF_0020).unwrap(), 0x031D);

        // PMU 0xA44C registers
        bus.write16(0xA44C_0004, 0xC000).unwrap();
        bus.write8(0xA44C_0006, 0x20).unwrap();
        assert_eq!(bus.read16(0xA44C_0004).unwrap(), 0xC000);
        assert_eq!(bus.read8(0xA44C_0006).unwrap(), 0x20);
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

    #[test]
    fn itlb_refill_lrui_invalidation_and_mmu_fault_codes() {
        let mut bus = Bus::new();
        // Populate 5 UTLB pages (0x0100_0000..0x0100_4000 -> phys 0x0800_1000..0x0800_5000)
        for i in 0u32..5 {
            bus.mmucr = (i << 10) | 1;
            bus.pteh = 0x0100_0000 + i * 0x1000;
            bus.ptel = (0x0800_1000 + i * 0x1000) | 0x0176; // V=1, PR=3, SZ=4K, D=1, SH=1
            bus.ldtlb();
            bus.write16(0xA800_1000 + i * 0x1000, 0xE000 | (i as u16))
                .unwrap();
        }
        // Fetch pages 0, 1, 2, 3 -> fills all 4 ITLB ways in LRU order
        for i in 0u32..4 {
            assert_eq!(
                bus.fetch16(0x0100_0000 + i * 0x1000).unwrap(),
                0xE000 | (i as u16)
            );
        }
        // Touch page 0 again so page 1 becomes the LRU victim
        assert_eq!(bus.fetch16(0x0100_0000).unwrap(), 0xE000);
        // Fetch page 4 -> must evict page 1 (way 1), preserving pages 0, 2, 3
        assert_eq!(bus.fetch16(0x0100_4000).unwrap(), 0xE004);
        let itlb_vpns: Vec<u32> = bus.itlb.iter().map(|e| e.vpn).collect();
        assert!(itlb_vpns.contains(&0x0100_0000));
        assert!(!itlb_vpns.contains(&0x0100_1000));
        assert!(itlb_vpns.contains(&0x0100_4000));

        // Associative ITLB invalidation via 0xF200_0080 clears matching entry
        bus.write32(0xF200_0080, 0x0100_4000).unwrap(); // V=0
        assert!(!bus.itlb.iter().any(|e| e.valid && e.vpn == 0x0100_4000));

        // Unmapped address -> TlbMiss
        assert_eq!(
            bus.read32(0x0300_0000),
            Err(BusError::TlbMiss {
                addr: 0x0300_0000,
                is_write: false
            })
        );

        // Clean page (D=0, PR=3) -> write triggers InitialPageWrite
        bus.mmucr = (10 << 10) | 1;
        bus.pteh = 0x0200_0000;
        bus.ptel = 0x0800_6000 | 0x0172; // V=1, PR=3, SZ=4K, D=0, SH=1
        bus.ldtlb();
        assert_eq!(
            bus.write32(0x0200_0000, 0x1234),
            Err(BusError::InitialPageWrite { addr: 0x0200_0000 })
        );

        // Privileged-only page (PR=1) accessed in user mode -> TlbProtection
        bus.mmucr = (11 << 10) | 1;
        bus.pteh = 0x0200_1000;
        bus.ptel = 0x0800_7000 | 0x0136; // V=1, PR=1 (priv RW), SZ=4K, D=1, SH=1
        bus.ldtlb();
        bus.privileged = false;
        assert_eq!(
            bus.read32(0x0200_1000),
            Err(BusError::TlbProtection {
                addr: 0x0200_1000,
                is_write: false
            })
        );
    }

    #[test]
    fn dmac_dme_gating_and_rwdt_raz_wi() {
        let mut bus = Bus::new();
        bus.write32(0xA800_0100, 0x1357_2468).unwrap();

        // Arm channel 0 while DMAOR.DME == 0 -> transfer must NOT run yet
        bus.write16(0xFE00_8060, 0x0000).unwrap(); // DME = 0
        bus.write32(0xFE00_8020, 0x0800_0100).unwrap();
        bus.write32(0xFE00_8024, 0x0800_0200).unwrap();
        bus.write32(0xFE00_8028, 1).unwrap();
        bus.write32(0xFE00_802C, 0x0000_5411).unwrap(); // DE = 1
        assert_eq!(bus.read32(0xA800_0200).unwrap(), 0);
        assert_eq!(bus.read32(0xFE00_802C).unwrap() & 2, 0); // TE still 0

        // Setting DMAOR.DME = 1 immediately fires the armed channel
        bus.write16(0xFE00_8060, 0x0001).unwrap();
        assert_eq!(bus.read32(0xA800_0200).unwrap(), 0x1357_2468);
        assert_eq!(bus.read32(0xFE00_802C).unwrap() & 2, 2); // TE now 1

        // RWDT (0xA452_0000 / 0xA452_0004) is RAZ/WI on SH7305 silicon
        bus.write16(0xA452_0000, 0x5A55).unwrap();
        bus.write16(0xA452_0004, 0xA580).unwrap();
        assert_eq!(bus.read8(0xA452_0000).unwrap(), 0);
        assert_eq!(bus.read16(0xA452_0000).unwrap(), 0);
        assert_eq!(bus.read8(0xA452_0004).unwrap(), 0);
        assert_eq!(bus.read16(0xA452_0004).unwrap(), 0);
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    fn any_tlb_entry() -> TlbEntry {
        TlbEntry {
            vpn: kani::any(),
            asid: kani::any(),
            valid: kani::any(),
            shared: kani::any(),
            ppn: kani::any(),
            size: kani::any(),
            dirty: kani::any(),
            pr: kani::any(),
            c: kani::any(),
            wt: kani::any(),
        }
    }

    #[kani::proof]
    fn verify_tlb_page_mask_asid_and_translate() {
        let entry = any_tlb_entry();
        let vaddr: u32 = kani::any();
        let asid: u8 = kani::any();
        let single_vm: bool = kani::any();

        let mask = entry.page_mask();
        // Page mask must be one of the 4 SH-4A page sizes (1K, 4K, 64K, 1M) with contiguous bits.
        let expected_mask = match entry.size & 3 {
            0 => 0xFFFF_FC00,
            1 => 0xFFFF_F000,
            2 => 0xFFFF_0000,
            _ => 0xFFF0_0000,
        };
        assert_eq!(mask, expected_mask);
        assert_eq!((!mask).wrapping_add(1) & !mask, 0); // !mask is 2^k - 1

        // Translation preserves intra-page offset and substitutes PPN above the mask.
        let paddr = entry.translate(vaddr);
        assert_eq!(paddr & !mask, vaddr & !mask);
        assert_eq!(paddr & mask, entry.ppn & mask);

        // Matching requires valid bit, ASID/SH/SV agreement, and VPN match under page_mask.
        let matched = entry.matches(vaddr, asid, single_vm);
        if !entry.valid {
            assert!(!matched);
        }
        if !single_vm && !entry.shared && entry.asid != asid {
            assert!(!matched);
        }
        if matched {
            assert!(entry.valid);
            assert!(single_vm || entry.shared || entry.asid == asid);
            assert_eq!(entry.vpn & mask, vaddr & mask);
        }
    }

    #[kani::proof]
    fn verify_tlb_privilege_monotonicity() {
        let entry = any_tlb_entry();
        let is_write: bool = kani::any();
        let privileged: bool = kani::any();

        // Privilege monotonicity: anything allowed in user mode is also allowed in kernel mode.
        if entry.allows(is_write, false) {
            assert!(entry.allows(is_write, true));
        }
        // Write implies read: write permission always implies read permission at the same privilege.
        if entry.allows(true, privileged) {
            assert!(entry.allows(false, privileged));
        }
        // PR bits 1..0: PR < 2 forbids user mode; even PR forbids writes.
        if (entry.pr & 3) < 2 {
            assert!(!entry.allows(is_write, false));
        }
        if (entry.pr & 1) == 0 {
            assert!(!entry.allows(true, privileged));
        }
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn verify_itlb_lru_matrix_exact_recency() {
        // Any 6-bit LRUI value always yields a valid way index 0..4.
        let raw_lrui: u32 = kani::any();
        assert!(Bus::pick_itlb_lru_victim(raw_lrui) < 4);

        // Starting from the canonical LRU order [0, 1, 2, 3] (0=LRU, 3=MRU) reached by
        // touching 0, 1, 2, 3 in order, verify the 6-bit LRUI matrix matches exact LRU
        // across any sequence of 5 symbolic way accesses.
        let mut lrui = 0u32;
        let mut order: [usize; 4] = [0, 1, 2, 3];
        for w in 0..4 {
            lrui = Bus::update_itlb_lrui(lrui, w);
        }
        assert_eq!(Bus::pick_itlb_lru_victim(lrui), order[0]);

        for _ in 0..5 {
            let way: usize = kani::any();
            kani::assume(way < 4);
            lrui = Bus::update_itlb_lrui(lrui, way);

            // Move `way` to MRU position (index 3) in the reference recency queue.
            let pos = if order[0] == way {
                0
            } else if order[1] == way {
                1
            } else if order[2] == way {
                2
            } else {
                3
            };
            for i in pos..3 {
                order[i] = order[i + 1];
            }
            order[3] = way;

            let victim = Bus::pick_itlb_lru_victim(lrui);
            assert_eq!(victim, order[0]);
            assert_ne!(victim, way);
        }
    }

    #[kani::proof]
    fn verify_utlb_urc_increment_and_wrap() {
        let mmucr: u32 = kani::any();
        let next = Bus::next_utlb_urc(mmucr);

        // Only bits 15..10 (URC) may change.
        assert_eq!(next & !(0x3F << 10), mmucr & !(0x3F << 10));

        let urc = (mmucr >> 10) & 0x3F;
        let urb = (mmucr >> 18) & 0x3F;
        let next_urc = (next >> 10) & 0x3F;
        assert!(next_urc < 64);

        if urb == 0 {
            assert_eq!(next_urc, (urc + 1) & 0x3F);
        } else {
            assert!(next_urc < urb);
            if urc + 1 >= urb {
                assert_eq!(next_urc, 0);
            } else {
                assert_eq!(next_urc, urc + 1);
            }
        }
    }
}
