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
        (0..CACHE_WAYS).find(|&way| (meta[way] & (TAG_MASK | BIT_VALID)) == (tag | BIT_VALID))
    }

    /// Picks an invalid way if available, otherwise advances the per-set replacement cursor.
    fn pick_victim(&mut self, set: usize) -> usize {
        let s = &mut self.sets[set];
        if let Some(way) = (0..CACHE_WAYS).find(|&way| (s.meta[way] & BIT_VALID) == 0) {
            return way;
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

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    /// Compact 5-line backing memory for set 0 (tracks byte 0 of each 32-byte line;
    /// 5 distinct tags force 4-way evictions while keeping CBMC state minimal).
    struct SmallMem {
        byte0: [u8; 5],
    }

    impl SmallMem {
        fn line_idx(line_paddr: u32) -> usize {
            ((line_paddr >> 13) & 0x7) as usize
        }
    }

    impl CacheMem for SmallMem {
        fn read_line(&self, line_paddr: u32, dst: &mut [u8; CACHE_LINE_BYTES]) {
            let idx = Self::line_idx(line_paddr);
            assert!(idx < self.byte0.len());
            dst[0] = self.byte0[idx];
        }

        fn write_line(&mut self, line_paddr: u32, src: &[u8; CACHE_LINE_BYTES]) {
            let idx = Self::line_idx(line_paddr);
            assert!(idx < self.byte0.len());
            self.byte0[idx] = src[0];
        }
    }

    fn check_set_invariants(s: &CacheSet) {
        assert!((s.next_way as usize) < CACHE_WAYS);
        for w in 0..CACHE_WAYS {
            let m = s.meta[w];
            // No garbage bits outside TAG_MASK | BIT_VALID | BIT_DIRTY.
            assert_eq!(m & !(TAG_MASK | BIT_VALID | BIT_DIRTY), 0);
            // Dirty implies valid.
            if (m & BIT_DIRTY) != 0 {
                assert_ne!(m & BIT_VALID, 0);
            }
            // No duplicate valid tags in the same set.
            if (m & BIT_VALID) != 0 {
                for w2 in (w + 1)..CACHE_WAYS {
                    let m2 = s.meta[w2];
                    if (m2 & BIT_VALID) != 0 {
                        assert_ne!(m & TAG_MASK, m2 & TAG_MASK);
                    }
                }
            }
        }
    }

    fn effective_byte0(cache: &Cache, mem: &SmallMem, line_idx: usize) -> u8 {
        let tag = (line_idx as u32) << 13;
        if let Some(way) = cache.find_way(0, tag) {
            cache.sets[0].data[way][0]
        } else {
            mem.byte0[line_idx]
        }
    }

    #[kani::proof]
    fn verify_cache_address_split_and_array_bounds() {
        let paddr: u32 = kani::any();
        let (set, tag, off) = Cache::split(paddr);

        assert!(set < CACHE_SETS);
        assert!(off < CACHE_LINE_BYTES);
        assert_eq!(tag & (BIT_VALID | BIT_DIRTY), 0);
        // Reconstructing line physical address from tag + set matches physical bits 28..5.
        assert_eq!(tag | ((set as u32) << 5), paddr & 0x1FFF_FFE0);

        // Address/data array index extraction is always in bounds for arbitrary MMIO addresses.
        let mmio_addr: u32 = kani::any();
        let arr_set = ((mmio_addr >> 5) & 0xFF) as usize;
        let arr_way = ((mmio_addr >> 13) & 0x03) as usize;
        let arr_off = (mmio_addr & 0x1C) as usize;
        assert!(arr_set < CACHE_SETS);
        assert!(arr_way < CACHE_WAYS);
        assert!(arr_off + 4 <= CACHE_LINE_BYTES);
    }

    fn verify_inductive_cache_step(op: u8) {
        // Inductive proof over ALL reachable states of a 4-way set (all 256 sets are identical):
        // Assume an arbitrary valid 4-way CacheSet coherent with 5 aliasing backing lines,
        // execute `op` at ANY aliasing line, and prove structural invariants + coherence hold.
        let mut set0 = CacheSet::default();
        let next_way: u8 = kani::any();
        kani::assume((next_way as usize) < CACHE_WAYS);
        set0.next_way = next_way;

        let mut mem = SmallMem { byte0: [0u8; 5] };
        let mut ref_mem = [0u8; 5];

        for l in 0..5 {
            let b: u8 = kani::any();
            mem.byte0[l] = b;
            ref_mem[l] = b;
        }

        // Populate an arbitrary valid CacheSet state (symbolic valid/dirty/distinct tags).
        let mut way_lines = [0usize; CACHE_WAYS];
        for w in 0..CACHE_WAYS {
            let valid: bool = kani::any();
            if valid {
                let line_idx: usize = kani::any();
                kani::assume(line_idx < 5);
                for prev in 0..w {
                    if (set0.meta[prev] & BIT_VALID) != 0 {
                        kani::assume(way_lines[prev] != line_idx);
                    }
                }
                way_lines[w] = line_idx;
                let dirty: bool = kani::any();
                set0.meta[w] =
                    ((line_idx as u32) << 13) | BIT_VALID | if dirty { BIT_DIRTY } else { 0 };
                let line_byte: u8 = if dirty {
                    kani::any()
                } else {
                    mem.byte0[line_idx]
                };
                set0.data[w][0] = line_byte;
                ref_mem[line_idx] = line_byte;
            }
        }

        let mut cache = Cache { sets: vec![set0] };
        check_set_invariants(&cache.sets[0]);

        let line_idx: usize = kani::any();
        kani::assume(line_idx < 5);
        let paddr = (line_idx as u32) << 13;

        match op {
            0 => {
                // Cached read (hit or miss + possible dirty victim writeback).
                let mut got = [0u8; 1];
                cache.read_bytes(paddr, &mut got, &mut mem);
                assert_eq!(got[0], ref_mem[line_idx]);
            }
            1 => {
                // Copy-back write (write-allocate on miss + possible dirty victim writeback).
                let val: u8 = kani::any();
                cache.write_copyback(paddr, &[val], &mut mem);
                ref_mem[line_idx] = val;
            }
            2 => {
                // Write-through update (no write-allocate) + backing RAM write.
                let val: u8 = kani::any();
                cache.write_through_update(paddr, &[val]);
                mem.byte0[line_idx] = val;
                ref_mem[line_idx] = val;
            }
            3 => {
                // OCBI: invalidates line without writeback -> effective view reverts to backing RAM.
                cache.invalidate_line(paddr);
                assert!(cache.find_way(0, (line_idx as u32) << 13).is_none());
                ref_mem[line_idx] = mem.byte0[line_idx];
            }
            4 => {
                // OCBP: writeback if dirty + invalidate -> backing RAM matches reference.
                cache.purge_line(paddr, |base, line| mem.write_line(base, line));
                assert!(cache.find_way(0, (line_idx as u32) << 13).is_none());
                assert_eq!(mem.byte0[line_idx], ref_mem[line_idx]);
            }
            5 => {
                // OCBWB: writeback if dirty + clear dirty bit -> backing RAM matches reference.
                cache.writeback_line(paddr, |base, line| mem.write_line(base, line));
                if let Some(w) = cache.find_way(0, (line_idx as u32) << 13) {
                    assert_eq!(cache.sets[0].meta[w] & BIT_DIRTY, 0);
                }
                assert_eq!(mem.byte0[line_idx], ref_mem[line_idx]);
            }
            _ => {
                // Associative purge via address array (bit 3 = 1).
                let keep_valid: bool = kani::any();
                let keep_dirty: bool = kani::any();
                let addr = 0xF400_0008; // set 0, associative=1
                let val = ((line_idx as u32) << 13)
                    | if keep_valid { BIT_VALID } else { 0 }
                    | if keep_dirty { BIT_DIRTY } else { 0 };
                cache.write_addr_array(addr, val, |base, line| mem.write_line(base, line));
                // V=0, U=1 invalidates without write-back (same as OCBI), reverting view to RAM.
                if !keep_valid && keep_dirty {
                    ref_mem[line_idx] = mem.byte0[line_idx];
                }
            }
        }

        // Post-step structural invariants hold unconditionally.
        check_set_invariants(&cache.sets[0]);

        // Every clean cached line still matches backing RAM, and every line's effective
        // view matches reference memory.
        for w in 0..CACHE_WAYS {
            let m = cache.sets[0].meta[w];
            if (m & BIT_VALID) != 0 && (m & BIT_DIRTY) == 0 {
                let idx = SmallMem::line_idx(m & TAG_MASK);
                assert_eq!(cache.sets[0].data[w][0], mem.byte0[idx]);
            }
        }
        for l in 0..5 {
            assert_eq!(effective_byte0(&cache, &mem, l), ref_mem[l]);
        }
    }

    #[kani::proof]
    #[kani::solver(cadical)]
    fn verify_cache_read_write_coherence() {
        let op: u8 = kani::any();
        kani::assume(op < 3);
        verify_inductive_cache_step(op);
    }

    #[kani::proof]
    #[kani::solver(cadical)]
    fn verify_cache_maintenance_coherence() {
        let op: u8 = kani::any();
        kani::assume((3..7).contains(&op));
        verify_inductive_cache_step(op);
    }
}
