//! SH7305 (SH-4A) 32 KiB 4-way set-associative Operand Cache (O-Cache) and
//! Instruction Cache (I-Cache).
//!
//! Geometry:
//! - 256 sets × 4 ways × 32-byte cache lines = 32 KiB per cache
//! - Line offset: physical bits 4..0
//! - Set index:   physical bits 12..5
//! - Tag:         physical bits 28..13 (`TAG_MASK = 0x1FFF_E000`)
//!
//! Supports `CCR` enable/invalidate/copy-back/write-through modes, `OCBI`/`OCBP`/
//! `OCBWB`/`ICBI` cache instructions, and memory-mapped cache address/data arrays
//! at `0xF000_0000..0xF1FF_FFFF` (I-Cache) and `0xF400_0000..0xF5FF_FFFF` (O-Cache).

pub const CACHE_SETS: usize = 256;
pub const CACHE_WAYS: usize = 4;
pub const CACHE_LINE_BYTES: usize = 32;
pub const TAG_MASK: u32 = 0x1FFF_E000;
const BIT_VALID: u32 = 1 << 0;
const BIT_DIRTY: u32 = 1 << 1;

#[derive(Clone)]
pub struct CacheSet {
    /// Per-way metadata: `(paddr & TAG_MASK) | (dirty << 1) | valid`.
    pub(crate) meta: [u32; CACHE_WAYS],
    /// Replacement way cursor (0..4).
    pub(crate) next_way: u8,
    /// 4 ways × 32-byte line payload.
    pub(crate) data: [[u8; CACHE_LINE_BYTES]; CACHE_WAYS],
}

impl Default for CacheSet {
    fn default() -> Self {
        Self {
            meta: [0; CACHE_WAYS],
            next_way: 0,
            data: [[0; CACHE_LINE_BYTES]; CACHE_WAYS],
        }
    }
}

/// Backing memory interface used by `Cache` on line fills and dirty evictions.
pub trait CacheMem {
    fn read_line(&self, line_paddr: u32, dst: &mut [u8; CACHE_LINE_BYTES]);
    fn write_line(&mut self, line_paddr: u32, src: &[u8; CACHE_LINE_BYTES]);
}

#[derive(Clone)]
pub struct Cache {
    pub(crate) sets: Vec<CacheSet>,
}

impl Default for Cache {
    fn default() -> Self {
        Self::new()
    }
}

impl Cache {
    pub fn new() -> Self {
        Self {
            sets: vec![CacheSet::default(); CACHE_SETS],
        }
    }

    pub fn invalidate_all(&mut self) {
        for s in &mut self.sets {
            s.meta = [0; CACHE_WAYS];
            s.next_way = 0;
        }
    }

    #[inline]
    fn split(paddr: u32) -> (usize, u32, usize) {
        let set = ((paddr >> 5) & 0xFF) as usize;
        let tag = paddr & TAG_MASK;
        let off = (paddr & 0x1F) as usize;
        (set, tag, off)
    }

    #[inline]
    fn find_way(&self, set: usize, tag: u32) -> Option<usize> {
        let meta = &self.sets[set].meta;
        for (way, &m) in meta.iter().enumerate() {
            if (m & (TAG_MASK | BIT_VALID)) == (tag | BIT_VALID) {
                return Some(way);
            }
        }
        None
    }

    /// Picks an invalid way if available, otherwise advances the per-set replacement cursor.
    fn pick_victim(&mut self, set: usize) -> usize {
        let s = &mut self.sets[set];
        for (way, &m) in s.meta.iter().enumerate() {
            if (m & BIT_VALID) == 0 {
                return way;
            }
        }
        let way = (s.next_way as usize) & (CACHE_WAYS - 1);
        s.next_way = s.next_way.wrapping_add(1) & (CACHE_WAYS as u8 - 1);
        way
    }

    /// Reads 1, 2, or 4 bytes from cache, filling a line on miss (and writing back a dirty victim if needed).
    #[inline]
    pub fn read_bytes<M: CacheMem>(&mut self, paddr: u32, out: &mut [u8], mem: &mut M) {
        let (set, tag, off) = Self::split(paddr);
        let way = if let Some(w) = self.find_way(set, tag) {
            w
        } else {
            let w = self.pick_victim(set);
            let old = self.sets[set].meta[w];
            if (old & (BIT_VALID | BIT_DIRTY)) == (BIT_VALID | BIT_DIRTY) {
                let victim_addr = (old & TAG_MASK) | ((set as u32) << 5);
                mem.write_line(victim_addr, &self.sets[set].data[w]);
            }
            let line_addr = paddr & !0x1F;
            mem.read_line(line_addr, &mut self.sets[set].data[w]);
            self.sets[set].meta[w] = tag | BIT_VALID;
            w
        };
        out.copy_from_slice(&self.sets[set].data[way][off..off + out.len()]);
    }

    /// Writes 1, 2, or 4 bytes in copy-back mode (write-allocate on miss).
    #[inline]
    pub fn write_copyback<M: CacheMem>(&mut self, paddr: u32, bytes: &[u8], mem: &mut M) {
        let (set, tag, off) = Self::split(paddr);
        let way = if let Some(w) = self.find_way(set, tag) {
            w
        } else {
            let w = self.pick_victim(set);
            let old = self.sets[set].meta[w];
            if (old & (BIT_VALID | BIT_DIRTY)) == (BIT_VALID | BIT_DIRTY) {
                let victim_addr = (old & TAG_MASK) | ((set as u32) << 5);
                mem.write_line(victim_addr, &self.sets[set].data[w]);
            }
            let line_addr = paddr & !0x1F;
            mem.read_line(line_addr, &mut self.sets[set].data[w]);
            self.sets[set].meta[w] = tag | BIT_VALID;
            w
        };
        self.sets[set].data[way][off..off + bytes.len()].copy_from_slice(bytes);
        self.sets[set].meta[way] |= BIT_DIRTY;
    }

    /// Updates a matching cache line on write-through (no write-allocate on miss).
    pub fn write_through_update(&mut self, paddr: u32, bytes: &[u8]) {
        let (set, tag, off) = Self::split(paddr);
        if let Some(way) = self.find_way(set, tag) {
            self.sets[set].data[way][off..off + bytes.len()].copy_from_slice(bytes);
        }
    }

    /// `OCBI @Rn` / `ICBI @Rn`: invalidates matching line without write-back.
    pub fn invalidate_line(&mut self, paddr: u32) {
        let (set, tag, _) = Self::split(paddr);
        if let Some(way) = self.find_way(set, tag) {
            self.sets[set].meta[way] = 0;
        }
    }

    /// `OCBP @Rn`: writes back dirty matching line and invalidates it.
    pub fn purge_line<W>(&mut self, paddr: u32, mut write_line: W)
    where
        W: FnMut(u32, &[u8; CACHE_LINE_BYTES]),
    {
        let (set, tag, _) = Self::split(paddr);
        if let Some(way) = self.find_way(set, tag) {
            let m = self.sets[set].meta[way];
            if (m & BIT_DIRTY) != 0 {
                let line_addr = (m & TAG_MASK) | ((set as u32) << 5);
                write_line(line_addr, &self.sets[set].data[way]);
            }
            self.sets[set].meta[way] = 0;
        }
    }

    /// `OCBWB @Rn`: writes back dirty matching line and clears its dirty bit (keeps valid).
    pub fn writeback_line<W>(&mut self, paddr: u32, mut write_line: W)
    where
        W: FnMut(u32, &[u8; CACHE_LINE_BYTES]),
    {
        let (set, tag, _) = Self::split(paddr);
        if let Some(way) = self.find_way(set, tag) {
            let m = self.sets[set].meta[way];
            if (m & BIT_DIRTY) != 0 {
                let line_addr = (m & TAG_MASK) | ((set as u32) << 5);
                write_line(line_addr, &self.sets[set].data[way]);
                self.sets[set].meta[way] = m & !BIT_DIRTY;
            }
        }
    }

    /// Flushes all dirty lines to backing storage (keeping cache contents intact).
    pub fn writeback_all<W>(&self, mut write_line: W)
    where
        W: FnMut(u32, &[u8; CACHE_LINE_BYTES]),
    {
        for (set, s) in self.sets.iter().enumerate() {
            for way in 0..CACHE_WAYS {
                let m = s.meta[way];
                if (m & (BIT_VALID | BIT_DIRTY)) == (BIT_VALID | BIT_DIRTY) {
                    let line_addr = (m & TAG_MASK) | ((set as u32) << 5);
                    write_line(line_addr, &s.data[way]);
                }
            }
        }
    }

    /// Memory-mapped address array read (`0xF000_xxxx` I-Cache, `0xF400_xxxx` O-Cache).
    pub fn read_addr_array(&self, addr: u32) -> u32 {
        let set = ((addr >> 5) & 0xFF) as usize;
        let way = ((addr >> 13) & 0x03) as usize;
        self.sets[set].meta[way]
    }

    /// Memory-mapped address array write (supports associative purge when bit 3 = 1).
    pub fn write_addr_array<W>(&mut self, addr: u32, value: u32, mut write_line: W)
    where
        W: FnMut(u32, &[u8; CACHE_LINE_BYTES]),
    {
        let set = ((addr >> 5) & 0xFF) as usize;
        let associative = (addr & 0x08) != 0;
        if associative {
            let tag = value & TAG_MASK;
            let new_flags = value & (BIT_VALID | BIT_DIRTY);
            if let Some(way) = self.find_way(set, tag) {
                let m = self.sets[set].meta[way];
                if (m & BIT_DIRTY) != 0 && (new_flags & BIT_DIRTY) == 0 {
                    let line_addr = (m & TAG_MASK) | ((set as u32) << 5);
                    write_line(line_addr, &self.sets[set].data[way]);
                }
                if (new_flags & BIT_VALID) == 0 {
                    self.sets[set].meta[way] = 0;
                } else {
                    self.sets[set].meta[way] = (m & TAG_MASK) | new_flags;
                }
            }
        } else {
            let way = ((addr >> 13) & 0x03) as usize;
            self.sets[set].meta[way] = value & (TAG_MASK | BIT_VALID | BIT_DIRTY);
        }
    }

    /// Memory-mapped data array read (`0xF100_xxxx` I-Cache, `0xF500_xxxx` O-Cache).
    pub fn read_data_array(&self, addr: u32) -> u32 {
        let set = ((addr >> 5) & 0xFF) as usize;
        let way = ((addr >> 13) & 0x03) as usize;
        let off = (addr & 0x1C) as usize;
        u32::from_be_bytes([
            self.sets[set].data[way][off],
            self.sets[set].data[way][off + 1],
            self.sets[set].data[way][off + 2],
            self.sets[set].data[way][off + 3],
        ])
    }

    /// Memory-mapped data array write (`0xF100_xxxx` I-Cache, `0xF500_xxxx` O-Cache).
    pub fn write_data_array(&mut self, addr: u32, value: u32) {
        let set = ((addr >> 5) & 0xFF) as usize;
        let way = ((addr >> 13) & 0x03) as usize;
        let off = (addr & 0x1C) as usize;
        self.sets[set].data[way][off..off + 4].copy_from_slice(&value.to_be_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct VecMem(Vec<u8>);
    impl CacheMem for VecMem {
        fn read_line(&self, line_paddr: u32, dst: &mut [u8; CACHE_LINE_BYTES]) {
            let i = line_paddr as usize;
            dst.copy_from_slice(&self.0[i..i + CACHE_LINE_BYTES]);
        }
        fn write_line(&mut self, line_paddr: u32, src: &[u8; CACHE_LINE_BYTES]) {
            let i = line_paddr as usize;
            self.0[i..i + CACHE_LINE_BYTES].copy_from_slice(src);
        }
    }

    #[test]
    fn ocache_copyback_ocbi_ocbwb_and_ocbp_coherence() {
        let mut mem = VecMem(vec![0u8; 4096]);
        mem.0[0x100..0x104].copy_from_slice(&0x1122_3344u32.to_be_bytes());

        let mut cache = Cache::new();

        // Write 0xAABB_CCDD into cached copy-back line without flushing -> backing still has old value!
        cache.write_copyback(0x100, &0xAABB_CCDDu32.to_be_bytes(), &mut mem);
        assert_eq!(&mem.0[0x100..0x104], &0x1122_3344u32.to_be_bytes());

        // Cached read sees new value
        let mut got = [0u8; 4];
        cache.read_bytes(0x100, &mut got, &mut mem);
        assert_eq!(got, 0xAABB_CCDDu32.to_be_bytes());

        // OCBWB writes back to backing RAM while keeping line valid
        cache.writeback_line(0x100, |base, line| mem.write_line(base, line));
        assert_eq!(&mem.0[0x100..0x104], &0xAABB_CCDDu32.to_be_bytes());

        // Modify in cache, then OCBI discards dirty data -> next read reloads backing RAM!
        cache.write_copyback(0x100, &0xDEAD_BEEFu32.to_be_bytes(), &mut mem);
        cache.invalidate_line(0x100);
        cache.read_bytes(0x100, &mut got, &mut mem);
        assert_eq!(got, 0xAABB_CCDDu32.to_be_bytes());

        // Modify in cache, then OCBP writes back AND invalidates
        cache.write_copyback(0x100, &0xCAFE_BABEu32.to_be_bytes(), &mut mem);
        cache.purge_line(0x100, |base, line| mem.write_line(base, line));
        assert_eq!(&mem.0[0x100..0x104], &0xCAFE_BABEu32.to_be_bytes());
    }
}
