//! SH-4A MMU (64-entry UTLB + 4-entry ITLB), CCN registers (`0xFF00_0000`),
//! and memory-mapped TLB arrays (`0xF200_0000..0xF7FF_FFFF`).

use super::{Bus, BusError};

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
    pub(super) fn page_mask(&self) -> u32 {
        match self.size & 3 {
            0 => 0xFFFF_FC00, // 1 KiB
            1 => 0xFFFF_F000, // 4 KiB
            2 => 0xFFFF_0000, // 64 KiB
            _ => 0xFFF0_0000, // 1 MiB
        }
    }

    pub(super) fn matches(&self, vaddr: u32, current_asid: u8, single_vm: bool) -> bool {
        if !self.valid {
            return false;
        }
        if !single_vm && !self.shared && self.asid != current_asid {
            return false;
        }
        let mask = self.page_mask();
        (self.vpn & mask) == (vaddr & mask)
    }

    pub(super) fn allows(&self, is_write: bool, privileged: bool) -> bool {
        match self.pr & 3 {
            0 => privileged && !is_write,
            1 => privileged,
            2 => !is_write,
            _ => true,
        }
    }

    pub(super) fn translate(&self, vaddr: u32) -> u32 {
        let mask = self.page_mask();
        (self.ppn & mask) | (vaddr & !mask)
    }
}

impl Bus {
    /// Pure UTLB `MMUCR.URC` increment step (bits 15..10), wrapping to 0 at `URB` (if > 0) or 64.
    /// Verified on physical SH7305 silicon: `LDTLB` itself does NOT modify `URC` — UTLB accesses
    /// increment `URC` instead.
    #[inline]
    pub(super) fn next_utlb_urc(mmucr: u32) -> u32 {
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
    pub(super) fn tick_utlb_urc(&mut self) {
        self.mmucr = Self::next_utlb_urc(self.mmucr);
    }

    /// Executes the SH-4A `LDTLB` instruction using current `PTEH`, `PTEL`, and `MMUCR.URC`.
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

    /// Translates virtual address to `(physical_address, cacheable, copy_back)`.
    pub(super) fn translate_with_attrs(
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
                // Per SH-4A spec: when MMUCR.AT == 1, PTEL.WT alone selects copy-back vs write-through.
                let cb = !entry.wt;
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

    /// Non-mutating debug virtual-to-physical translation (`(paddr, cacheable)`).
    /// Returns `None` if MMU is enabled (`MMUCR.AT = 1`) and `vaddr` is an unmapped P0/P3 page.
    pub fn peek_translate(&self, vaddr: u32) -> Option<(u32, bool)> {
        if vaddr >= 0xE000_0000 {
            return Some((vaddr, false));
        }
        if (0x8000_0000..0xA000_0000).contains(&vaddr) {
            return Some((vaddr & 0x1FFF_FFFF, true));
        }
        if (0xA000_0000..0xC000_0000).contains(&vaddr) {
            return Some((vaddr & 0x1FFF_FFFF, false));
        }
        if (self.mmucr & 1) == 0 {
            return Some((vaddr & 0x1FFF_FFFF, true));
        }
        let asid = (self.pteh & 0xFF) as u8;
        let single_vm = (self.mmucr & (1 << 8)) != 0;
        for entry in &self.utlb {
            if entry.matches(vaddr, asid, single_vm) {
                return Some((entry.translate(vaddr), entry.c));
            }
        }
        None
    }

    /// Updates a 6-bit SH-4A ITLB LRU matrix (`MMUCR[31:26]`) when `way` (0..4) is accessed.
    #[inline]
    pub(super) fn update_itlb_lrui(mut lrui: u32, way: usize) -> u32 {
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
    pub(super) fn pick_itlb_lru_victim(lrui: u32) -> usize {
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
    pub(super) fn touch_itlb_lru(&mut self, way: usize) {
        let lrui = Self::update_itlb_lrui(self.mmucr >> 26, way);
        self.mmucr = (self.mmucr & !(0x3F << 26)) | (lrui << 26);
    }

    /// Selects the ITLB replacement victim using `MMUCR.LRUI` (`[31:26]`).
    pub(super) fn itlb_lru_victim(&self) -> usize {
        Self::pick_itlb_lru_victim(self.mmucr >> 26)
    }

    /// Looks up or installs a 512 MiB P1/P2 ITLB region entry and updates `MMUCR.LRUI`.
    /// Verified live on SH7305 silicon (`0xF200_0x00`/`0xF300_0x00` & `lrui-itlb`):
    /// P1 installs `addr=0x8000_0100, data=0x0000_019A`; P2 installs `addr=0xA000_0100, data=0x0000_0192`.
    #[inline]
    pub(super) fn touch_itlb_region(&mut self, region_vpn: u32, cacheable: bool) {
        for i in 0..4 {
            let e = &self.itlb[i];
            if e.valid && e.vpn == region_vpn {
                self.touch_itlb_lru(i);
                return;
            }
        }
        let victim = self.itlb_lru_victim();
        self.itlb[victim] = TlbEntry {
            vpn: region_vpn,
            asid: 0,
            valid: true,
            shared: true,
            ppn: 0,
            size: 3,
            dirty: false,
            pr: 0,
            c: cacheable,
            wt: false,
        };
        self.touch_itlb_lru(victim);
    }

    // ---- Memory-mapped ITLB / UTLB arrays (0xF200..0xF3FF, 0xF600..0xF7FF) ----

    pub(super) fn read_itlb_addr_array(&self, addr: u32) -> u32 {
        let idx = ((addr >> 8) & 0x03) as usize;
        let e = &self.itlb[idx];
        (e.vpn & 0xFFFF_FC00) | (if e.valid { 1 << 8 } else { 0 }) | (e.asid as u32)
    }

    pub(super) fn read_itlb_data_array(&self, addr: u32) -> u32 {
        let idx = ((addr >> 8) & 0x03) as usize;
        let e = &self.itlb[idx];
        // Verified live on SH7305 silicon: ITLB only stores 1-bit PR (bit 6 = user exec); bit 5 always reads 0.
        (e.ppn & 0x1FFF_FC00)
            | (if e.valid { 1 << 8 } else { 0 })
            | (((e.size as u32 >> 1) & 1) << 7)
            | (((e.pr as u32) & 2) << 5)
            | (((e.size as u32) & 1) << 4)
            | (if e.c { 1 << 3 } else { 0 })
            | (if e.shared { 1 << 1 } else { 0 })
    }

    pub(super) fn write_itlb_addr_array(&mut self, addr: u32, value: u32) {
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
    }

    pub(super) fn write_itlb_data_array(&mut self, addr: u32, value: u32) {
        let idx = ((addr >> 8) & 0x03) as usize;
        let sz = ((((value >> 7) & 1) << 1) | ((value >> 4) & 1)) as u8;
        self.itlb[idx].ppn = value & 0x1FFF_FC00;
        self.itlb[idx].valid = (value & (1 << 8)) != 0;
        self.itlb[idx].pr = ((value >> 5) & 2) as u8;
        self.itlb[idx].c = (value & (1 << 3)) != 0;
        self.itlb[idx].shared = (value & (1 << 1)) != 0;
        self.itlb[idx].size = sz;
    }

    pub(super) fn read_utlb_addr_array(&self, addr: u32) -> u32 {
        let idx = ((addr >> 8) & 0x3F) as usize;
        let e = &self.utlb[idx];
        (e.vpn & 0xFFFF_FC00)
            | (if e.dirty { 1 << 9 } else { 0 })
            | (if e.valid { 1 << 8 } else { 0 })
            | (e.asid as u32)
    }

    pub(super) fn read_utlb_data_array(&self, addr: u32) -> u32 {
        let idx = ((addr >> 8) & 0x3F) as usize;
        let e = &self.utlb[idx];
        (e.ppn & 0x1FFF_FC00)
            | (if e.valid { 1 << 8 } else { 0 })
            | (((e.size as u32 >> 1) & 1) << 7)
            | (((e.pr as u32) & 3) << 5)
            | (((e.size as u32) & 1) << 4)
            | (if e.c { 1 << 3 } else { 0 })
            | (if e.dirty { 1 << 2 } else { 0 })
            | (if e.shared { 1 << 1 } else { 0 })
            | (if e.wt { 1 } else { 0 })
    }

    pub(super) fn write_utlb_addr_array(&mut self, addr: u32, value: u32) {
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
            // Per SH-4A spec: associative UTLB write simultaneously searches ITLB and updates V.
            for e in &mut self.itlb {
                if e.matches(vpn, asid, single_vm) {
                    e.valid = valid;
                }
            }
        } else {
            let idx = ((addr >> 8) & 0x3F) as usize;
            self.utlb[idx].vpn = vpn;
            self.utlb[idx].asid = asid;
            self.utlb[idx].valid = valid;
            self.utlb[idx].dirty = dirty;
        }
    }

    pub(super) fn write_utlb_data_array(&mut self, addr: u32, value: u32) {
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
    }

    // ---- CCN / MMU control registers (0xFF00_0000..0xFF00_00FF) ----

    pub(super) fn read_ccn(&self, addr: u32) -> u32 {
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

    pub(super) fn write_ccn(&mut self, addr: u32, value: u32) {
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
}

#[cfg(test)]
mod tests {
    use super::super::{Bus, BusError};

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
        // Verified live on SH7305 silicon: ITLB data array 0xF300 exposes only 1-bit PR (bit 6); bit 5 reads 0
        assert_eq!(bus.read32(0xF300_0000).unwrap() & 0x3FF, 0x0152);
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
    fn p1_and_p2_fetches_populate_itlb_and_update_lrui_even_when_at_is_zero() {
        let mut bus = Bus::new();
        bus.mmucr = 0; // AT = 0, LRUI = 0
        bus.write16(0xA800_0000, 0x0009).unwrap();

        // P2 fetch with LRUI=0 fills ITLB way 3 with P2 region entry (0xA000_0100 / 0x0000_0192)
        assert_eq!(bus.fetch16(0xA800_0000).unwrap(), 0x0009);
        assert_eq!(bus.read32(0xF200_0300).unwrap(), 0xA000_0100);
        assert_eq!(bus.read32(0xF300_0300).unwrap(), 0x0000_0192);
        assert_eq!(bus.mmucr >> 26, 0b00_1011);

        // P1 fetch next fills ITLB way 2 (victim of 0b00_1011) with P1 region entry (0x8000_0100 / 0x0000_019A)
        assert_eq!(bus.fetch16(0x8800_0000).unwrap(), 0x0009);
        assert_eq!(bus.read32(0xF200_0200).unwrap(), 0x8000_0100);
        assert_eq!(bus.read32(0xF300_0200).unwrap(), 0x0000_019A);
        assert_eq!(bus.mmucr >> 26, 0b01_1110);

        // Re-fetching from P2 hits way 3 without replacing way 2
        assert_eq!(bus.fetch16(0xA800_0000).unwrap(), 0x0009);
        assert_eq!(bus.read32(0xF200_0200).unwrap(), 0x8000_0100);
        assert_eq!(bus.mmucr >> 26, 0b01_1111);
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
