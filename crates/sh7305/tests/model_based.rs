//! Model-based (stateful property) tests for stateful SH7305 subsystems:
//! - O-Cache + Bus coherence (P0/P1/P2, copy-back/write-through, mirrors, cache ops)
//! - NOR Flash S29GL032N command state machine
//! - MMU / UTLB + ITLB translation, faults, and array ops
//! - Savestate round-trip behavioral equivalence
//! - SCIF0 FIFO + status/IRQ state machine
//! - INTC priority & masking arbitration
//! - T6K11/ML9801 LCD controller VRAM & cursor model

use proptest::prelude::*;
use proptest_state_machine::{ReferenceStateMachine, StateMachineTest, prop_state_machine};

use sh7305::Machine;
use sh7305::bus::{Bus, BusError, RAM_SIZE};
use sh7305::intc::Intc;
use sh7305::lcd::{LCD_HEIGHT, LCD_VISIBLE_COLS, Lcd};
use sh7305::scif::Scif;

// ============================================================================
// 1. O-Cache + Bus Coherence Model
// ============================================================================

/// We focus on a small set of physical RAM offsets that intentionally alias
/// across the 4 ways of set 0 (every 8 KiB = 256 sets * 32B) and across the
/// 512 KiB RAM mirror (0x0800_0000 vs 0x0808_0000), plus one address in set 1.
const CACHE_TEST_BASES: [u32; 7] = [
    0x0800_0000, // set 0, way candidate A
    0x0800_2000, // set 0, way candidate B
    0x0800_4000, // set 0, way candidate C
    0x0800_6000, // set 0, way candidate D
    0x0800_8000, // set 0, way candidate E (forces 4-way eviction!)
    0x0808_0000, // 512 KiB mirror of 0x0800_0000 (different physical tag!)
    0x0800_0020, // set 1
];

#[derive(Clone, Copy, Debug)]
enum Space {
    P0, // 0x08xx_xxxx: cached (copy-back if CCR.WT==0, write-through if CCR.WT==1)
    P1, // 0x88xx_xxxx: cached, write-through on SH7305
    P2, // 0xA8xx_xxxx: uncached direct to RAM
}

impl Space {
    fn vaddr(self, paddr: u32) -> u32 {
        match self {
            Space::P0 => paddr,
            Space::P1 => paddr | 0x8000_0000,
            Space::P2 => paddr | 0xA000_0000,
        }
    }
}

#[derive(Clone, Debug)]
enum CacheBusTransition {
    Write8 {
        space: Space,
        base_idx: usize,
        off: u8,
        val: u8,
    },
    Write16 {
        space: Space,
        base_idx: usize,
        off: u8,
        val: u16,
    },
    Write32 {
        space: Space,
        base_idx: usize,
        off: u8,
        val: u32,
    },
    Read8 {
        space: Space,
        base_idx: usize,
        off: u8,
    },
    Read16 {
        space: Space,
        base_idx: usize,
        off: u8,
    },
    Read32 {
        space: Space,
        base_idx: usize,
        off: u8,
    },
    Ocbi {
        space: Space,
        base_idx: usize,
    },
    Ocbp {
        space: Space,
        base_idx: usize,
    },
    Ocbwb {
        space: Space,
        base_idx: usize,
    },
    AssocPurge {
        base_idx: usize,
        keep_valid: bool,
        keep_dirty: bool,
    },
    SetCcr {
        oce: bool,
        wt: bool,
        oci: bool,
    },
}

#[derive(Clone, Debug, Default)]
struct RefCacheLine {
    valid: bool,
    dirty: bool,
    tag: u32,
    data: [u8; 32],
}

#[derive(Clone, Debug)]
struct CacheBusRef {
    ram: Vec<u8>,
    /// Model 2 sets (set 0 and set 1) × 4 ways.
    sets: [[RefCacheLine; 4]; 2],
    next_way: [usize; 2],
    oce: bool,
    wt: bool,
}

impl CacheBusRef {
    fn new() -> Self {
        Self {
            ram: vec![0; RAM_SIZE],
            sets: Default::default(),
            next_way: [0; 2],
            oce: true,
            wt: false,
        }
    }

    fn set_idx(paddr: u32) -> usize {
        let s = ((paddr >> 5) & 0xFF) as usize;
        assert!(s < 2);
        s
    }

    fn tag(paddr: u32) -> u32 {
        paddr & 0x1FFF_E000
    }

    fn ram_off(paddr: u32) -> usize {
        ((paddr - 0x0800_0000) as usize) % RAM_SIZE
    }

    fn fill_line(&self, line_paddr: u32) -> [u8; 32] {
        let off = Self::ram_off(line_paddr);
        let mut buf = [0u8; 32];
        buf.copy_from_slice(&self.ram[off..off + 32]);
        buf
    }

    fn flush_line(&mut self, line_paddr: u32, data: &[u8; 32]) {
        let off = Self::ram_off(line_paddr);
        self.ram[off..off + 32].copy_from_slice(data);
    }

    fn find_way(&self, set: usize, tag: u32) -> Option<usize> {
        self.sets[set].iter().position(|l| l.valid && l.tag == tag)
    }

    fn allocate(&mut self, paddr: u32) -> usize {
        let set = Self::set_idx(paddr);
        let tag = Self::tag(paddr);
        if let Some(w) = self.find_way(set, tag) {
            return w;
        }
        let way = if let Some(empty) = self.sets[set].iter().position(|l| !l.valid) {
            empty
        } else {
            let w = self.next_way[set];
            self.next_way[set] = (w + 1) & 3;
            w
        };
        if self.sets[set][way].valid && self.sets[set][way].dirty {
            let victim_paddr = self.sets[set][way].tag | ((set as u32) << 5);
            let data = self.sets[set][way].data;
            self.flush_line(victim_paddr, &data);
        }
        let filled = self.fill_line(paddr & !0x1F);
        self.sets[set][way] = RefCacheLine {
            valid: true,
            dirty: false,
            tag,
            data: filled,
        };
        way
    }

    fn read_bytes(&mut self, space: Space, paddr: u32, len: usize) -> Vec<u8> {
        let cacheable = !matches!(space, Space::P2);
        if cacheable && self.oce {
            let set = Self::set_idx(paddr);
            let off = (paddr & 0x1F) as usize;
            let way = self.allocate(paddr);
            self.sets[set][way].data[off..off + len].to_vec()
        } else {
            let base = Self::ram_off(paddr);
            (0..len).map(|i| self.ram[(base + i) % RAM_SIZE]).collect()
        }
    }

    fn write_bytes(&mut self, space: Space, paddr: u32, bytes: &[u8]) {
        let (cacheable, cb) = match space {
            Space::P0 => (true, !self.wt),
            Space::P1 => (true, false),
            Space::P2 => (false, false),
        };
        if cacheable && self.oce {
            if cb {
                let set = Self::set_idx(paddr);
                let off = (paddr & 0x1F) as usize;
                let way = self.allocate(paddr);
                self.sets[set][way].data[off..off + bytes.len()].copy_from_slice(bytes);
                self.sets[set][way].dirty = true;
                return;
            }
            let set = Self::set_idx(paddr);
            let tag = Self::tag(paddr);
            if let Some(way) = self.find_way(set, tag) {
                let off = (paddr & 0x1F) as usize;
                self.sets[set][way].data[off..off + bytes.len()].copy_from_slice(bytes);
            }
        }
        let base = Self::ram_off(paddr);
        for (i, &b) in bytes.iter().enumerate() {
            self.ram[(base + i) % RAM_SIZE] = b;
        }
    }

    fn ocbi(&mut self, paddr: u32) {
        let set = Self::set_idx(paddr);
        let tag = Self::tag(paddr);
        if let Some(way) = self.find_way(set, tag) {
            self.sets[set][way].valid = false;
            self.sets[set][way].dirty = false;
        }
    }

    fn ocbp(&mut self, paddr: u32) {
        let set = Self::set_idx(paddr);
        let tag = Self::tag(paddr);
        if let Some(way) = self.find_way(set, tag) {
            if self.sets[set][way].dirty {
                let line_paddr = tag | ((set as u32) << 5);
                let data = self.sets[set][way].data;
                self.flush_line(line_paddr, &data);
            }
            self.sets[set][way].valid = false;
            self.sets[set][way].dirty = false;
        }
    }

    fn ocbwb(&mut self, paddr: u32) {
        let set = Self::set_idx(paddr);
        let tag = Self::tag(paddr);
        if let Some(way) = self.find_way(set, tag)
            && self.sets[set][way].dirty
        {
            let line_paddr = tag | ((set as u32) << 5);
            let data = self.sets[set][way].data;
            self.flush_line(line_paddr, &data);
            self.sets[set][way].dirty = false;
        }
    }

    fn assoc_purge(&mut self, paddr: u32, keep_valid: bool, keep_dirty: bool) {
        let set = Self::set_idx(paddr);
        let tag = Self::tag(paddr);
        if let Some(way) = self.find_way(set, tag) {
            if self.sets[set][way].dirty && !keep_dirty {
                let line_paddr = tag | ((set as u32) << 5);
                let data = self.sets[set][way].data;
                self.flush_line(line_paddr, &data);
            }
            if !keep_valid {
                self.sets[set][way].valid = false;
                self.sets[set][way].dirty = false;
            } else {
                self.sets[set][way].dirty = keep_dirty;
            }
        }
    }

    fn invalidate_all(&mut self) {
        for s in &mut self.sets {
            for l in s.iter_mut() {
                l.valid = false;
                l.dirty = false;
            }
        }
        self.next_way = [0; 2];
    }
}

fn arb_space() -> impl Strategy<Value = Space> {
    prop_oneof![Just(Space::P0), Just(Space::P1), Just(Space::P2)]
}

struct CacheBusSm;

impl ReferenceStateMachine for CacheBusSm {
    type State = CacheBusRef;
    type Transition = CacheBusTransition;

    fn init_state() -> BoxedStrategy<Self::State> {
        Just(CacheBusRef::new()).boxed()
    }

    fn transitions(_state: &Self::State) -> BoxedStrategy<Self::Transition> {
        let base = 0..CACHE_TEST_BASES.len();
        prop_oneof![
            4 => (arb_space(), base.clone(), 0u8..32, any::<u8>()).prop_map(|(space, base_idx, off, val)| {
                CacheBusTransition::Write8 { space, base_idx, off, val }
            }),
            3 => (arb_space(), base.clone(), (0u8..16).prop_map(|x| x * 2), any::<u16>()).prop_map(|(space, base_idx, off, val)| {
                CacheBusTransition::Write16 { space, base_idx, off, val }
            }),
            3 => (arb_space(), base.clone(), (0u8..8).prop_map(|x| x * 4), any::<u32>()).prop_map(|(space, base_idx, off, val)| {
                CacheBusTransition::Write32 { space, base_idx, off, val }
            }),
            4 => (arb_space(), base.clone(), 0u8..32).prop_map(|(space, base_idx, off)| {
                CacheBusTransition::Read8 { space, base_idx, off }
            }),
            3 => (arb_space(), base.clone(), (0u8..16).prop_map(|x| x * 2)).prop_map(|(space, base_idx, off)| {
                CacheBusTransition::Read16 { space, base_idx, off }
            }),
            3 => (arb_space(), base.clone(), (0u8..8).prop_map(|x| x * 4)).prop_map(|(space, base_idx, off)| {
                CacheBusTransition::Read32 { space, base_idx, off }
            }),
            2 => (arb_space(), base.clone()).prop_map(|(space, base_idx)| CacheBusTransition::Ocbi { space, base_idx }),
            2 => (arb_space(), base.clone()).prop_map(|(space, base_idx)| CacheBusTransition::Ocbp { space, base_idx }),
            2 => (arb_space(), base.clone()).prop_map(|(space, base_idx)| CacheBusTransition::Ocbwb { space, base_idx }),
            1 => (base, any::<bool>(), any::<bool>()).prop_map(|(base_idx, keep_valid, keep_dirty)| {
                CacheBusTransition::AssocPurge { base_idx, keep_valid, keep_dirty }
            }),
            1 => (any::<bool>(), any::<bool>(), any::<bool>()).prop_map(|(oce, wt, oci)| {
                CacheBusTransition::SetCcr { oce, wt, oci }
            }),
        ]
        .boxed()
    }

    fn apply(mut state: Self::State, transition: &Self::Transition) -> Self::State {
        match *transition {
            CacheBusTransition::Write8 {
                space,
                base_idx,
                off,
                val,
            } => {
                state.write_bytes(space, CACHE_TEST_BASES[base_idx] + off as u32, &[val]);
            }
            CacheBusTransition::Write16 {
                space,
                base_idx,
                off,
                val,
            } => {
                state.write_bytes(
                    space,
                    CACHE_TEST_BASES[base_idx] + off as u32,
                    &val.to_be_bytes(),
                );
            }
            CacheBusTransition::Write32 {
                space,
                base_idx,
                off,
                val,
            } => {
                state.write_bytes(
                    space,
                    CACHE_TEST_BASES[base_idx] + off as u32,
                    &val.to_be_bytes(),
                );
            }
            CacheBusTransition::Read8 {
                space,
                base_idx,
                off,
            } => {
                let _ = state.read_bytes(space, CACHE_TEST_BASES[base_idx] + off as u32, 1);
            }
            CacheBusTransition::Read16 {
                space,
                base_idx,
                off,
            } => {
                let _ = state.read_bytes(space, CACHE_TEST_BASES[base_idx] + off as u32, 2);
            }
            CacheBusTransition::Read32 {
                space,
                base_idx,
                off,
            } => {
                let _ = state.read_bytes(space, CACHE_TEST_BASES[base_idx] + off as u32, 4);
            }
            CacheBusTransition::Ocbi { space, base_idx } => {
                if !matches!(space, Space::P2) {
                    state.ocbi(CACHE_TEST_BASES[base_idx]);
                }
            }
            CacheBusTransition::Ocbp { space, base_idx } => {
                if !matches!(space, Space::P2) {
                    state.ocbp(CACHE_TEST_BASES[base_idx]);
                }
            }
            CacheBusTransition::Ocbwb { space, base_idx } => {
                if !matches!(space, Space::P2) {
                    state.ocbwb(CACHE_TEST_BASES[base_idx]);
                }
            }
            CacheBusTransition::AssocPurge {
                base_idx,
                keep_valid,
                keep_dirty,
            } => {
                state.assoc_purge(CACHE_TEST_BASES[base_idx], keep_valid, keep_dirty);
            }
            CacheBusTransition::SetCcr { oce, wt, oci } => {
                if oci {
                    state.invalidate_all();
                }
                state.oce = oce;
                state.wt = wt;
            }
        }
        state
    }
}

struct CacheBusSut {
    bus: Bus,
}

impl StateMachineTest for CacheBusSut {
    type SystemUnderTest = Self;
    type Reference = CacheBusSm;

    fn init_test(
        _ref_state: &<Self::Reference as ReferenceStateMachine>::State,
    ) -> Self::SystemUnderTest {
        let mut bus = Bus::new();
        bus.write32(0xFF00_001C, 0x0000_0001).unwrap(); // OCE=1, WT=0
        Self { bus }
    }

    fn apply(
        mut state: Self::SystemUnderTest,
        ref_state: &<Self::Reference as ReferenceStateMachine>::State,
        transition: <Self::Reference as ReferenceStateMachine>::Transition,
    ) -> Self::SystemUnderTest {
        // Compute expected read before mutating ref_state? `ref_state` is ALREADY post-transition!
        // So for reads we compare post-transition observable values and direct backing RAM.
        match transition {
            CacheBusTransition::Write8 {
                space,
                base_idx,
                off,
                val,
            } => {
                let vaddr = space.vaddr(CACHE_TEST_BASES[base_idx] + off as u32);
                state.bus.write8(vaddr, val).unwrap();
            }
            CacheBusTransition::Write16 {
                space,
                base_idx,
                off,
                val,
            } => {
                let vaddr = space.vaddr(CACHE_TEST_BASES[base_idx] + off as u32);
                state.bus.write16(vaddr, val).unwrap();
            }
            CacheBusTransition::Write32 {
                space,
                base_idx,
                off,
                val,
            } => {
                let vaddr = space.vaddr(CACHE_TEST_BASES[base_idx] + off as u32);
                state.bus.write32(vaddr, val).unwrap();
            }
            CacheBusTransition::Read8 {
                space,
                base_idx,
                off,
            } => {
                let paddr = CACHE_TEST_BASES[base_idx] + off as u32;
                let got = state.bus.read8(space.vaddr(paddr)).unwrap();
                let mut ref_copy = ref_state.clone();
                let exp = ref_copy.read_bytes(space, paddr, 1)[0];
                assert_eq!(got, exp, "Read8 mismatch at {space:?} 0x{paddr:08X}");
            }
            CacheBusTransition::Read16 {
                space,
                base_idx,
                off,
            } => {
                let paddr = CACHE_TEST_BASES[base_idx] + off as u32;
                let got = state.bus.read16(space.vaddr(paddr)).unwrap();
                let mut ref_copy = ref_state.clone();
                let b = ref_copy.read_bytes(space, paddr, 2);
                let exp = u16::from_be_bytes([b[0], b[1]]);
                assert_eq!(got, exp, "Read16 mismatch at {space:?} 0x{paddr:08X}");
            }
            CacheBusTransition::Read32 {
                space,
                base_idx,
                off,
            } => {
                let paddr = CACHE_TEST_BASES[base_idx] + off as u32;
                let got = state.bus.read32(space.vaddr(paddr)).unwrap();
                let mut ref_copy = ref_state.clone();
                let b = ref_copy.read_bytes(space, paddr, 4);
                let exp = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
                assert_eq!(got, exp, "Read32 mismatch at {space:?} 0x{paddr:08X}");
            }
            CacheBusTransition::Ocbi { space, base_idx } => {
                state
                    .bus
                    .ocbi(space.vaddr(CACHE_TEST_BASES[base_idx]))
                    .unwrap();
            }
            CacheBusTransition::Ocbp { space, base_idx } => {
                state
                    .bus
                    .ocbp(space.vaddr(CACHE_TEST_BASES[base_idx]))
                    .unwrap();
            }
            CacheBusTransition::Ocbwb { space, base_idx } => {
                state
                    .bus
                    .ocbwb(space.vaddr(CACHE_TEST_BASES[base_idx]))
                    .unwrap();
            }
            CacheBusTransition::AssocPurge {
                base_idx,
                keep_valid,
                keep_dirty,
            } => {
                let paddr = CACHE_TEST_BASES[base_idx];
                let set = (paddr >> 5) & 0xFF;
                let addr = 0xF400_0000 | (set << 5) | 0x08;
                let val = (paddr & 0x1FFF_E000)
                    | if keep_valid { 1 } else { 0 }
                    | if keep_dirty { 2 } else { 0 };
                state.bus.write32(addr, val).unwrap();
            }
            CacheBusTransition::SetCcr { oce, wt, oci } => {
                let mut ccr = 0u32;
                if oce {
                    ccr |= 1 << 0;
                }
                if wt {
                    ccr |= 1 << 1;
                }
                if oci {
                    ccr |= 1 << 3;
                }
                state.bus.write32(0xFF00_001C, ccr).unwrap();
            }
        }
        state
    }

    fn check_invariants(
        state: &Self::SystemUnderTest,
        ref_state: &<Self::Reference as ReferenceStateMachine>::State,
    ) {
        // Backing RAM must match reference backing RAM on every tracked line!
        for &base in &CACHE_TEST_BASES {
            let off = CacheBusRef::ram_off(base);
            assert_eq!(
                &state.bus.ram[off..off + 32],
                &ref_state.ram[off..off + 32],
                "Backing RAM diverged at line 0x{base:08X} (ram_off=0x{off:X})"
            );
        }
        // Check cache coherence when reading P2 vs P0 after cloning and purging all tracked lines.
        let mut bus_flushed = state.bus.clone();
        let mut ref_flushed = ref_state.clone();
        for &base in &CACHE_TEST_BASES {
            bus_flushed.ocbp(base).unwrap();
            ref_flushed.ocbp(base);
        }
        for &base in &CACHE_TEST_BASES {
            let off = CacheBusRef::ram_off(base);
            assert_eq!(
                &bus_flushed.ram[off..off + 32],
                &ref_flushed.ram[off..off + 32],
                "Post-flush RAM diverged at line 0x{base:08X}"
            );
        }
    }
}

prop_state_machine! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn mbt_ocache_bus_coherence(sequential 1..40 => CacheBusSut);
}

// ============================================================================
// 2. NOR Flash (S29GL032N) Command State Machine Model
// ============================================================================

/// Work inside 4 sectors (sectors 4..8, i.e. 0x04_0000..0x08_0000) so we stay
/// compact and fast while testing cross-sector dirty tracking & erases.
const FLASH_BASE_SECTOR: usize = 4;
const FLASH_NUM_SECTORS: usize = 4;
const FLASH_SECTOR_SIZE: usize = 0x1_0000;
const FLASH_TRACKED_WORDS: usize = 16; // first 16 16-bit words per sector

#[derive(Clone, Debug, PartialEq, Eq)]
enum RefFlashMode {
    ReadArray,
    Autoselect,
    CfiQuery,
    ProgramError(u16),
    UnlockBypass,
}

#[derive(Clone, Debug)]
enum FlashTransition {
    Program16 {
        sector: usize,
        word_idx: usize,
        val: u16,
    },
    Program8 {
        sector: usize,
        byte_idx: usize,
        val: u8,
    },
    /// Write32 during ReadArray or Program — tests how 32-bit flash accesses behave!
    Read16 {
        sector: usize,
        word_idx: usize,
        cached: bool,
    },
    Read32 {
        sector: usize,
        word_idx: usize,
        cached: bool,
    },
    Read8 {
        sector: usize,
        byte_idx: usize,
        cached: bool,
    },
    SectorErase {
        sector: usize,
    },
    WriteBuffer {
        sector: usize,
        entries: Vec<(usize, u16)>,
        confirm: bool,
    },
    EnterAutoselect,
    EnterCfi,
    EnterUnlockBypass,
    BypassProgram16 {
        sector: usize,
        word_idx: usize,
        val: u16,
    },
    BypassSectorErase {
        sector: usize,
    },
    BypassWriteBuffer {
        sector: usize,
        entries: Vec<(usize, u16)>,
        confirm: bool,
    },
    BypassExit,
    ResetF0,
    TakeDirty,
}

#[derive(Clone, Debug)]
struct NorFlashRef {
    /// Tracked bytes: FLASH_NUM_SECTORS * (FLASH_TRACKED_WORDS * 2)
    mem: Vec<u8>,
    mode: RefFlashMode,
    dirty_mask: u64,
}

impl NorFlashRef {
    fn new() -> Self {
        Self {
            mem: vec![0xFF; FLASH_NUM_SECTORS * FLASH_TRACKED_WORDS * 2],
            mode: RefFlashMode::ReadArray,
            dirty_mask: 0,
        }
    }

    fn paddr(sector: usize, byte_off: usize) -> u32 {
        ((FLASH_BASE_SECTOR + sector) * FLASH_SECTOR_SIZE + byte_off) as u32
    }

    fn idx(sector: usize, byte_off: usize) -> usize {
        sector * (FLASH_TRACKED_WORDS * 2) + byte_off
    }

    fn program16(&mut self, sector: usize, word_idx: usize, val: u16) -> Option<u16> {
        let off = Self::idx(sector, word_idx * 2);
        let cur = u16::from_be_bytes([self.mem[off], self.mem[off + 1]]);
        let failed = (!cur & val) != 0;
        let next = (cur & val).to_be_bytes();
        self.mem[off] = next[0];
        self.mem[off + 1] = next[1];
        self.dirty_mask |= 1u64 << (FLASH_BASE_SECTOR + sector);
        if failed {
            Some((!val & 0x0080) | 0x0020)
        } else {
            None
        }
    }

    fn program8(&mut self, sector: usize, byte_idx: usize, val: u8) -> Option<u16> {
        let off = Self::idx(sector, byte_idx);
        let cur = self.mem[off];
        let failed = (!cur & val) != 0;
        self.mem[off] = cur & val;
        self.dirty_mask |= 1u64 << (FLASH_BASE_SECTOR + sector);
        if failed {
            Some(((!val & 0x80) | 0x20) as u16)
        } else {
            None
        }
    }

    fn erase_sector(&mut self, sector: usize) {
        let start = sector * (FLASH_TRACKED_WORDS * 2);
        let end = start + FLASH_TRACKED_WORDS * 2;
        self.mem[start..end].fill(0xFF);
        self.dirty_mask |= 1u64 << (FLASH_BASE_SECTOR + sector);
    }

    fn expected_read16(&self, sector: usize, word_idx: usize) -> u16 {
        let paddr = Self::paddr(sector, word_idx * 2);
        match self.mode {
            RefFlashMode::ReadArray | RefFlashMode::UnlockBypass => {
                let off = Self::idx(sector, word_idx * 2);
                u16::from_be_bytes([self.mem[off], self.mem[off + 1]])
            }
            RefFlashMode::Autoselect => match paddr & 0xFF {
                0x00 => 0x0001,
                0x02 => 0x227E,
                0x04 => 0x0000,
                0x1C => 0x221A,
                0x1E => 0x2201,
                _ => 0x0000,
            },
            RefFlashMode::CfiQuery => match (paddr >> 1) & 0xFF {
                0x10 => b'Q' as u16,
                0x11 => b'R' as u16,
                0x12 => b'Y' as u16,
                0x13 => 0x0002,
                0x15 => 0x0040,
                0x27 => 0x0016,
                0x28 => 0x0002,
                0x2A => 0x0005,
                0x2C => 0x0001,
                0x2D => 0x003F,
                0x30 => 0x0001,
                _ => 0x0000,
            },
            RefFlashMode::ProgramError(status) => status,
        }
    }
}

struct NorFlashSm;

impl ReferenceStateMachine for NorFlashSm {
    type State = NorFlashRef;
    type Transition = FlashTransition;

    fn init_state() -> BoxedStrategy<Self::State> {
        Just(NorFlashRef::new()).boxed()
    }

    fn transitions(state: &Self::State) -> BoxedStrategy<Self::Transition> {
        let sec = 0..FLASH_NUM_SECTORS;
        let word = 0..FLASH_TRACKED_WORDS;
        let word32 = (0..(FLASH_TRACKED_WORDS / 2)).prop_map(|w| w * 2);
        let byte = 0..(FLASH_TRACKED_WORDS * 2);
        // Include interesting values like 0x00F0, 0xFFFF, 0x0000, 0xA55A alongside random
        let val16 = prop_oneof![
            1 => Just(0x00F0u16),
            1 => Just(0xFFFFu16),
            1 => Just(0x0000u16),
            3 => any::<u16>(),
        ];
        let val8 = prop_oneof![
            1 => Just(0xF0u8),
            1 => Just(0xFFu8),
            1 => Just(0x00u8),
            3 => any::<u8>(),
        ];

        match state.mode {
            RefFlashMode::ReadArray | RefFlashMode::Autoselect | RefFlashMode::CfiQuery => {
                prop_oneof![
                    4 => (sec.clone(), word.clone(), val16.clone()).prop_map(|(sector, word_idx, val)| {
                        FlashTransition::Program16 { sector, word_idx, val }
                    }),
                    2 => (sec.clone(), byte.clone(), val8).prop_map(|(sector, byte_idx, val)| {
                        FlashTransition::Program8 { sector, byte_idx, val }
                    }),
                    3 => (sec.clone(), word.clone(), any::<bool>()).prop_map(|(sector, word_idx, cached)| {
                        FlashTransition::Read16 { sector, word_idx, cached }
                    }),
                    2 => (sec.clone(), word32, any::<bool>()).prop_map(|(sector, word_idx, cached)| {
                        FlashTransition::Read32 { sector, word_idx, cached }
                    }),
                    2 => (sec.clone(), byte, any::<bool>()).prop_map(|(sector, byte_idx, cached)| {
                        FlashTransition::Read8 { sector, byte_idx, cached }
                    }),
                    2 => sec.clone().prop_map(|sector| FlashTransition::SectorErase { sector }),
                    2 => (
                        sec,
                        prop::collection::vec((word, val16), 1..=6),
                        any::<bool>(),
                    ).prop_map(|(sector, entries, confirm)| {
                        FlashTransition::WriteBuffer { sector, entries, confirm }
                    }),
                    1 => Just(FlashTransition::EnterAutoselect),
                    1 => Just(FlashTransition::EnterCfi),
                    1 => Just(FlashTransition::EnterUnlockBypass),
                    1 => Just(FlashTransition::ResetF0),
                    1 => Just(FlashTransition::TakeDirty),
                ]
                .boxed()
            }
            RefFlashMode::UnlockBypass => {
                prop_oneof![
                    4 => (sec.clone(), word.clone(), val16.clone()).prop_map(|(sector, word_idx, val)| {
                        FlashTransition::BypassProgram16 { sector, word_idx, val }
                    }),
                    2 => sec.clone().prop_map(|sector| FlashTransition::BypassSectorErase { sector }),
                    2 => (
                        sec.clone(),
                        prop::collection::vec((word.clone(), val16), 1..=4),
                        any::<bool>(),
                    ).prop_map(|(sector, entries, confirm)| {
                        FlashTransition::BypassWriteBuffer { sector, entries, confirm }
                    }),
                    2 => (sec, word, any::<bool>()).prop_map(|(sector, word_idx, cached)| {
                        FlashTransition::Read16 { sector, word_idx, cached }
                    }),
                    2 => Just(FlashTransition::BypassExit),
                    1 => Just(FlashTransition::ResetF0),
                ]
                .boxed()
            }
            RefFlashMode::ProgramError(_) => {
                prop_oneof![
                    2 => (sec.clone(), word, any::<bool>()).prop_map(|(sector, word_idx, cached)| {
                        FlashTransition::Read16 { sector, word_idx, cached }
                    }),
                    2 => (sec.clone(), word32, any::<bool>()).prop_map(|(sector, word_idx, cached)| {
                        FlashTransition::Read32 { sector, word_idx, cached }
                    }),
                    2 => (sec, byte, any::<bool>()).prop_map(|(sector, byte_idx, cached)| {
                        FlashTransition::Read8 { sector, byte_idx, cached }
                    }),
                    4 => Just(FlashTransition::ResetF0),
                ]
                .boxed()
            }
        }
    }

    fn preconditions(state: &Self::State, transition: &Self::Transition) -> bool {
        match state.mode {
            RefFlashMode::ReadArray | RefFlashMode::Autoselect | RefFlashMode::CfiQuery => {
                !matches!(
                    transition,
                    FlashTransition::BypassProgram16 { .. }
                        | FlashTransition::BypassSectorErase { .. }
                        | FlashTransition::BypassWriteBuffer { .. }
                        | FlashTransition::BypassExit
                )
            }
            RefFlashMode::UnlockBypass => matches!(
                transition,
                FlashTransition::BypassProgram16 { .. }
                    | FlashTransition::BypassSectorErase { .. }
                    | FlashTransition::BypassWriteBuffer { .. }
                    | FlashTransition::Read16 { .. }
                    | FlashTransition::BypassExit
                    | FlashTransition::ResetF0
            ),
            RefFlashMode::ProgramError(_) => matches!(
                transition,
                FlashTransition::Read16 { .. }
                    | FlashTransition::Read32 { .. }
                    | FlashTransition::Read8 { .. }
                    | FlashTransition::ResetF0
            ),
        }
    }

    fn apply(mut state: Self::State, transition: &Self::Transition) -> Self::State {
        match transition {
            FlashTransition::Program16 {
                sector,
                word_idx,
                val,
            } => {
                state.mode = match state.program16(*sector, *word_idx, *val) {
                    Some(st) => RefFlashMode::ProgramError(st),
                    None => RefFlashMode::ReadArray,
                };
            }
            FlashTransition::Program8 {
                sector,
                byte_idx,
                val,
            } => {
                state.mode = match state.program8(*sector, *byte_idx, *val) {
                    Some(st) => RefFlashMode::ProgramError(st),
                    None => RefFlashMode::ReadArray,
                };
            }
            FlashTransition::Read16 { .. }
            | FlashTransition::Read32 { .. }
            | FlashTransition::Read8 { .. } => {}
            FlashTransition::SectorErase { sector } => {
                state.erase_sector(*sector);
                state.mode = RefFlashMode::ReadArray;
            }
            FlashTransition::WriteBuffer {
                sector,
                entries,
                confirm,
            } => {
                let mut err = None;
                if *confirm {
                    for &(w, v) in entries {
                        if let Some(st) = state.program16(*sector, w, v) {
                            err = Some(st);
                        }
                    }
                }
                state.mode = match err {
                    Some(st) => RefFlashMode::ProgramError(st),
                    None => RefFlashMode::ReadArray,
                };
            }
            FlashTransition::EnterAutoselect => {
                state.mode = RefFlashMode::Autoselect;
            }
            FlashTransition::EnterCfi => {
                state.mode = RefFlashMode::CfiQuery;
            }
            FlashTransition::EnterUnlockBypass => {
                state.mode = RefFlashMode::UnlockBypass;
            }
            FlashTransition::BypassProgram16 {
                sector,
                word_idx,
                val,
            } => {
                state.mode = match state.program16(*sector, *word_idx, *val) {
                    Some(st) => RefFlashMode::ProgramError(st),
                    None => RefFlashMode::UnlockBypass,
                };
            }
            FlashTransition::BypassSectorErase { sector } => {
                state.erase_sector(*sector);
                state.mode = RefFlashMode::UnlockBypass;
            }
            FlashTransition::BypassWriteBuffer {
                sector,
                entries,
                confirm,
            } => {
                let mut err = None;
                if *confirm {
                    for &(w, v) in entries {
                        if let Some(st) = state.program16(*sector, w, v) {
                            err = Some(st);
                        }
                    }
                }
                // On S29GL032N, Unlock Bypass Write-to-Buffer returns to UnlockBypass on completion.
                state.mode = match err {
                    Some(st) => RefFlashMode::ProgramError(st),
                    None => RefFlashMode::UnlockBypass,
                };
            }
            FlashTransition::BypassExit | FlashTransition::ResetF0 => {
                state.mode = RefFlashMode::ReadArray;
            }
            FlashTransition::TakeDirty => {
                state.dirty_mask = 0;
            }
        }
        state
    }
}

struct NorFlashSut {
    bus: Bus,
}

impl NorFlashSut {
    fn unlock(&mut self) {
        self.bus.write16(0xA000_0AAA, 0x00AA).unwrap();
        self.bus.write16(0xA000_0554, 0x0055).unwrap();
    }
}

impl StateMachineTest for NorFlashSut {
    type SystemUnderTest = Self;
    type Reference = NorFlashSm;

    fn init_test(
        _ref_state: &<Self::Reference as ReferenceStateMachine>::State,
    ) -> Self::SystemUnderTest {
        let mut bus = Bus::new();
        // Enable O-Cache so cached reads (P1) exercise flash-vs-cache behavior too!
        bus.write32(0xFF00_001C, 0x0000_0001).unwrap();
        Self { bus }
    }

    fn apply(
        mut state: Self::SystemUnderTest,
        ref_state: &<Self::Reference as ReferenceStateMachine>::State,
        transition: <Self::Reference as ReferenceStateMachine>::Transition,
    ) -> Self::SystemUnderTest {
        match transition {
            FlashTransition::Program16 {
                sector,
                word_idx,
                val,
            } => {
                let paddr = NorFlashRef::paddr(sector, word_idx * 2);
                state.unlock();
                state.bus.write16(0xA000_0AAA, 0x00A0).unwrap();
                state.bus.write16(0xA000_0000 | paddr, val).unwrap();
                // Real software invalidates O-Cache after flashing
                state.bus.ocbi(0x8000_0000 | paddr).unwrap();
            }
            FlashTransition::Program8 {
                sector,
                byte_idx,
                val,
            } => {
                let paddr = NorFlashRef::paddr(sector, byte_idx);
                state.unlock();
                state.bus.write16(0xA000_0AAA, 0x00A0).unwrap();
                state.bus.write8(0xA000_0000 | paddr, val).unwrap();
                state.bus.ocbi(0x8000_0000 | paddr).unwrap();
            }
            FlashTransition::Read16 {
                sector,
                word_idx,
                cached,
            } => {
                let paddr = NorFlashRef::paddr(sector, word_idx * 2);
                // Only use cached reads in ReadArray mode (real drivers always read status/CFI/ID via P2 uncached)
                let base = if cached && ref_state.mode == RefFlashMode::ReadArray {
                    0x8000_0000
                } else {
                    0xA000_0000
                };
                let got = state.bus.read16(base | paddr).unwrap();
                let exp = ref_state.expected_read16(sector, word_idx);
                assert_eq!(
                    got, exp,
                    "Flash Read16 mismatch (mode={:?}, cached={cached}, paddr=0x{paddr:08X})",
                    ref_state.mode
                );
            }
            FlashTransition::Read32 {
                sector,
                word_idx,
                cached,
            } => {
                let paddr = NorFlashRef::paddr(sector, word_idx * 2);
                let base = if cached && ref_state.mode == RefFlashMode::ReadArray {
                    0x8000_0000
                } else {
                    0xA000_0000
                };
                let got = state.bus.read32(base | paddr).unwrap();
                let hi = ref_state.expected_read16(sector, word_idx) as u32;
                let lo = ref_state.expected_read16(sector, word_idx + 1) as u32;
                let exp = (hi << 16) | lo;
                assert_eq!(
                    got, exp,
                    "Flash Read32 mismatch (mode={:?}, cached={cached}, paddr=0x{paddr:08X})",
                    ref_state.mode
                );
            }
            FlashTransition::Read8 {
                sector,
                byte_idx,
                cached,
            } => {
                let paddr = NorFlashRef::paddr(sector, byte_idx);
                let base = if cached && ref_state.mode == RefFlashMode::ReadArray {
                    0x8000_0000
                } else {
                    0xA000_0000
                };
                let got = state.bus.read8(base | paddr).unwrap();
                let w = ref_state.expected_read16(sector, byte_idx / 2);
                let exp = if (byte_idx & 1) == 0 {
                    (w >> 8) as u8
                } else {
                    w as u8
                };
                assert_eq!(
                    got, exp,
                    "Flash Read8 mismatch (mode={:?}, cached={cached}, paddr=0x{paddr:08X})",
                    ref_state.mode
                );
            }
            FlashTransition::SectorErase { sector } => {
                let paddr = NorFlashRef::paddr(sector, 0);
                state.unlock();
                state.bus.write16(0xA000_0AAA, 0x0080).unwrap();
                state.unlock();
                state.bus.write16(0xA000_0000 | paddr, 0x0030).unwrap();
                state.bus.ocbi(0x8000_0000 | paddr).unwrap();
            }
            FlashTransition::WriteBuffer {
                sector,
                entries,
                confirm,
            } => {
                let sec_paddr = NorFlashRef::paddr(sector, 0);
                state.unlock();
                state.bus.write16(0xA000_0000 | sec_paddr, 0x0025).unwrap();
                state
                    .bus
                    .write16(0xA000_0000 | sec_paddr, (entries.len() - 1) as u16)
                    .unwrap();
                for &(w, v) in &entries {
                    let paddr = NorFlashRef::paddr(sector, w * 2);
                    state.bus.write16(0xA000_0000 | paddr, v).unwrap();
                }
                let confirm_cmd = if confirm { 0x0029 } else { 0x00F0 };
                state
                    .bus
                    .write16(0xA000_0000 | sec_paddr, confirm_cmd)
                    .unwrap();
                state.bus.ocbi(0x8000_0000 | sec_paddr).unwrap();
            }
            FlashTransition::EnterAutoselect => {
                state.unlock();
                state.bus.write16(0xA000_0AAA, 0x0090).unwrap();
            }
            FlashTransition::EnterCfi => {
                state.bus.write16(0xA000_00AA, 0x0098).unwrap();
            }
            FlashTransition::EnterUnlockBypass => {
                state.unlock();
                state.bus.write16(0xA000_0AAA, 0x0020).unwrap();
            }
            FlashTransition::BypassProgram16 {
                sector,
                word_idx,
                val,
            } => {
                let paddr = NorFlashRef::paddr(sector, word_idx * 2);
                state.bus.write16(0xA000_0000, 0x00A0).unwrap();
                state.bus.write16(0xA000_0000 | paddr, val).unwrap();
                state.bus.ocbi(0x8000_0000 | paddr).unwrap();
            }
            FlashTransition::BypassSectorErase { sector } => {
                let paddr = NorFlashRef::paddr(sector, 0);
                state.bus.write16(0xA000_0000, 0x0080).unwrap();
                state.bus.write16(0xA000_0000 | paddr, 0x0030).unwrap();
                state.bus.ocbi(0x8000_0000 | paddr).unwrap();
            }
            FlashTransition::BypassWriteBuffer {
                sector,
                entries,
                confirm,
            } => {
                let sec_paddr = NorFlashRef::paddr(sector, 0);
                state.bus.write16(0xA000_0000 | sec_paddr, 0x0025).unwrap();
                state
                    .bus
                    .write16(0xA000_0000 | sec_paddr, (entries.len() - 1) as u16)
                    .unwrap();
                for &(w, v) in &entries {
                    let paddr = NorFlashRef::paddr(sector, w * 2);
                    state.bus.write16(0xA000_0000 | paddr, v).unwrap();
                }
                let confirm_cmd = if confirm { 0x0029 } else { 0x00F0 };
                state
                    .bus
                    .write16(0xA000_0000 | sec_paddr, confirm_cmd)
                    .unwrap();
                state.bus.ocbi(0x8000_0000 | sec_paddr).unwrap();
            }
            FlashTransition::BypassExit => {
                state.bus.write16(0xA000_0000, 0x0090).unwrap();
                state.bus.write16(0xA000_0000, 0x0000).unwrap();
            }
            FlashTransition::ResetF0 => {
                state.bus.write16(0xA000_0000, 0x00F0).unwrap();
            }
            FlashTransition::TakeDirty => {
                let got = state.bus.take_flash_dirty();
                // ref_state already cleared dirty_mask, so we check dirty_mask in check_invariants
                let _ = got;
            }
        }
        state
    }

    fn check_invariants(
        state: &Self::SystemUnderTest,
        ref_state: &<Self::Reference as ReferenceStateMachine>::State,
    ) {
        assert_eq!(
            state.bus.flash_dirty_sectors, ref_state.dirty_mask,
            "flash_dirty_sectors mismatch"
        );
        for s in 0..FLASH_NUM_SECTORS {
            let paddr = NorFlashRef::paddr(s, 0) as usize;
            let r_off = NorFlashRef::idx(s, 0);
            assert_eq!(
                &state.bus.flash[paddr..paddr + FLASH_TRACKED_WORDS * 2],
                &ref_state.mem[r_off..r_off + FLASH_TRACKED_WORDS * 2],
                "Flash backing bytes diverged in sector {}",
                FLASH_BASE_SECTOR + s
            );
        }
    }
}

prop_state_machine! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn mbt_nor_flash_fsm(sequential 1..35 => NorFlashSut);
}

// ============================================================================
// 3. MMU / UTLB + ITLB State Machine Model
// ============================================================================

/// Virtual pages in P0 (0x0030_0000..0x0030_4000) and P3 (0xC000_0000..0xC000_4000)
const MMU_VPNS: [u32; 4] = [0x0030_0000, 0x0030_1000, 0xC000_0000, 0xC000_1000];
/// Physical RAM pages (4 KiB aligned)
const MMU_PPNS: [u32; 4] = [0x0801_0000, 0x0801_1000, 0x0801_2000, 0x0801_3000];

#[derive(Clone, Copy, Debug, Default)]
struct RefTlbEntry {
    vpn: u32,
    asid: u8,
    valid: bool,
    shared: bool,
    ppn: u32,
    size: u8,
    dirty: bool,
    pr: u8,
}

impl RefTlbEntry {
    fn mask(self) -> u32 {
        match self.size & 3 {
            0 => 0xFFFF_FC00,
            1 => 0xFFFF_F000,
            2 => 0xFFFF_0000,
            _ => 0xFFF0_0000,
        }
    }
    fn matches(self, vaddr: u32, asid: u8, sv: bool) -> bool {
        self.valid
            && (sv || self.shared || self.asid == asid)
            && (self.vpn & self.mask()) == (vaddr & self.mask())
    }
    fn allows(self, is_write: bool, priv_mode: bool) -> bool {
        match self.pr & 3 {
            0 => priv_mode && !is_write,
            1 => priv_mode,
            2 => !is_write,
            _ => true,
        }
    }
    fn translate(self, vaddr: u32) -> u32 {
        let m = self.mask();
        (self.ppn & m) | (vaddr & !m)
    }
}

#[derive(Clone, Debug)]
enum MmuTransition {
    MapPage {
        vpn_idx: usize,
        ppn_idx: usize,
        asid: u8,
        size: u8,
        pr: u8,
        dirty: bool,
        shared: bool,
        valid: bool,
        urc: u8,
    },
    SetAsid(u8),
    SetMmucr {
        at: bool,
        sv: bool,
        ti: bool,
        sqmd: bool,
        urb: u8,
    },
    SetPriv(bool),
    AssocInvalidateUtlb {
        vpn_idx: usize,
        asid: u8,
    },
    DataAccess {
        vaddr: u32,
        is_write: bool,
    },
    FetchAccess {
        vaddr: u32,
    },
}

#[derive(Clone, Debug)]
struct MmuRef {
    utlb: Vec<RefTlbEntry>,
    itlb: Vec<RefTlbEntry>,
    asid: u8,
    at: bool,
    sv: bool,
    sqmd: bool,
    priv_mode: bool,
    urc: u8,
    urb: u8,
    last_err: Option<BusError>,
    last_paddr: Option<u32>,
}

impl MmuRef {
    fn new() -> Self {
        Self {
            utlb: vec![RefTlbEntry::default(); 64],
            itlb: Vec::new(),
            asid: 0,
            at: false,
            sv: false,
            sqmd: false,
            priv_mode: true,
            urc: 0,
            urb: 0,
            last_err: None,
            last_paddr: None,
        }
    }

    fn tick_urc(&mut self) {
        self.urc = if self.urb > 0 && self.urc + 1 >= self.urb {
            0
        } else {
            (self.urc + 1) & 0x3F
        };
    }

    fn expected_data(&mut self, vaddr: u32, is_write: bool) -> Result<u32, BusError> {
        if (0xE000_0000..0xE400_0000).contains(&vaddr) {
            if !self.priv_mode && self.sqmd {
                return Err(BusError::AddressError {
                    addr: vaddr,
                    is_write,
                });
            }
            return Ok(vaddr);
        }
        if !self.priv_mode && vaddr >= 0x8000_0000 {
            return Err(BusError::AddressError {
                addr: vaddr,
                is_write,
            });
        }
        if vaddr >= 0xE000_0000 {
            return Ok(vaddr);
        }
        if (0x8000_0000..0xC000_0000).contains(&vaddr) || !self.at {
            return Ok(vaddr & 0x1FFF_FFFF);
        }
        self.tick_urc();
        for &e in &self.utlb {
            if e.matches(vaddr, self.asid, self.sv) {
                if !e.allows(is_write, self.priv_mode) {
                    return Err(BusError::TlbProtection {
                        addr: vaddr,
                        is_write,
                    });
                }
                if is_write && !e.dirty {
                    return Err(BusError::InitialPageWrite { addr: vaddr });
                }
                return Ok(e.translate(vaddr));
            }
        }
        Err(BusError::TlbMiss {
            addr: vaddr,
            is_write,
        })
    }

    fn expected_fetch(&mut self, vaddr: u32) -> Result<u32, BusError> {
        if (vaddr & 1) != 0 {
            return Err(BusError::AddressError {
                addr: vaddr,
                is_write: false,
            });
        }
        if (0x8000_0000..0xC000_0000).contains(&vaddr) {
            if !self.priv_mode {
                return Err(BusError::AddressError {
                    addr: vaddr,
                    is_write: false,
                });
            }
            return Ok(vaddr & 0x1FFF_FFFF);
        }
        if vaddr >= 0xE000_0000 {
            if !self.priv_mode {
                return Err(BusError::AddressError {
                    addr: vaddr,
                    is_write: false,
                });
            }
            return Ok(vaddr);
        }
        if !self.at {
            // Note: in user mode, P3 (0xC000_0000..0xDFFF_FFFF) must still fault!
            if !self.priv_mode && vaddr >= 0x8000_0000 {
                return Err(BusError::AddressError {
                    addr: vaddr,
                    is_write: false,
                });
            }
            return Ok(vaddr & 0x1FFF_FFFF);
        }
        // In user mode, P3 (0xC000_0000..0xDFFF_FFFF) is privileged kernel space on SH-4A!
        if !self.priv_mode && vaddr >= 0x8000_0000 {
            return Err(BusError::AddressError {
                addr: vaddr,
                is_write: false,
            });
        }
        // Check ITLB first (true 4-way LRU queue: front=LRU, back=MRU), else refill from UTLB
        if let Some(pos) = self
            .itlb
            .iter()
            .position(|e| e.matches(vaddr, self.asid, self.sv))
        {
            let e = self.itlb.remove(pos);
            self.itlb.push(e);
            if !e.allows(false, self.priv_mode) {
                return Err(BusError::TlbProtection {
                    addr: vaddr,
                    is_write: false,
                });
            }
            return Ok(e.translate(vaddr));
        }
        self.tick_urc();
        if let Some(&e) = self
            .utlb
            .iter()
            .find(|e| e.matches(vaddr, self.asid, self.sv))
        {
            if self.itlb.len() == 4 {
                self.itlb.remove(0);
            }
            self.itlb.push(e);
            if !e.allows(false, self.priv_mode) {
                return Err(BusError::TlbProtection {
                    addr: vaddr,
                    is_write: false,
                });
            }
            return Ok(e.translate(vaddr));
        }
        Err(BusError::TlbMiss {
            addr: vaddr,
            is_write: false,
        })
    }
}

struct MmuSm;

impl ReferenceStateMachine for MmuSm {
    type State = MmuRef;
    type Transition = MmuTransition;

    fn init_state() -> BoxedStrategy<Self::State> {
        Just(MmuRef::new()).boxed()
    }

    fn transitions(_state: &Self::State) -> BoxedStrategy<Self::Transition> {
        let vaddr_strat = prop_oneof![
            3 => (0..MMU_VPNS.len(), 0u32..8).prop_map(|(i, o)| MMU_VPNS[i] + o * 4),
            1 => Just(0x8801_0000u32), // P1
            1 => Just(0xA801_0000u32), // P2
            1 => Just(0xE000_0000u32), // Store Queue window
        ];
        prop_oneof![
            3 => (
                0..MMU_VPNS.len(),
                0..MMU_PPNS.len(),
                0u8..3,
                Just(1u8), // 4 KiB pages
                0u8..4,
                any::<bool>(),
                any::<bool>(),
                any::<bool>(),
                0u8..4,
            ).prop_map(|(vpn_idx, ppn_idx, asid, size, pr, dirty, shared, valid, urc)| {
                MmuTransition::MapPage { vpn_idx, ppn_idx, asid, size, pr, dirty, shared, valid, urc }
            }),
            2 => (0u8..3).prop_map(MmuTransition::SetAsid),
            2 => (any::<bool>(), any::<bool>(), any::<bool>(), any::<bool>(), 0u8..5).prop_map(|(at, sv, ti, sqmd, urb)| {
                MmuTransition::SetMmucr { at, sv, ti, sqmd, urb }
            }),
            2 => any::<bool>().prop_map(MmuTransition::SetPriv),
            1 => (0..MMU_VPNS.len(), 0u8..3).prop_map(|(vpn_idx, asid)| MmuTransition::AssocInvalidateUtlb { vpn_idx, asid }),
            4 => (vaddr_strat.clone(), any::<bool>()).prop_map(|(vaddr, is_write)| MmuTransition::DataAccess { vaddr, is_write }),
            4 => vaddr_strat.prop_map(|vaddr| MmuTransition::FetchAccess { vaddr }),
        ]
        .boxed()
    }

    fn apply(mut state: Self::State, transition: &Self::Transition) -> Self::State {
        state.last_err = None;
        state.last_paddr = None;
        match *transition {
            MmuTransition::MapPage {
                vpn_idx,
                ppn_idx,
                asid,
                size,
                pr,
                dirty,
                shared,
                valid,
                urc,
            } => {
                // Keep our UTLB slots distinct per vpn_idx to avoid multi-hit undefined SH-4A behavior
                let slot = (urc as usize) & 3;
                state.urc = slot as u8;
                state.asid = asid;
                state.utlb[slot] = RefTlbEntry {
                    vpn: MMU_VPNS[vpn_idx],
                    asid,
                    valid,
                    shared,
                    ppn: MMU_PPNS[ppn_idx],
                    size,
                    dirty,
                    pr,
                };
            }
            MmuTransition::SetAsid(a) => {
                state.asid = a;
            }
            MmuTransition::SetMmucr {
                at,
                sv,
                ti,
                sqmd,
                urb,
            } => {
                if ti {
                    for e in &mut state.utlb {
                        e.valid = false;
                    }
                    state.itlb.clear();
                }
                state.at = at;
                state.sv = sv;
                state.sqmd = sqmd;
                state.urb = urb;
            }
            MmuTransition::SetPriv(p) => {
                state.priv_mode = p;
            }
            MmuTransition::AssocInvalidateUtlb { vpn_idx, asid } => {
                let vpn = MMU_VPNS[vpn_idx];
                let sv = state.sv;
                for e in &mut state.utlb {
                    if e.matches(vpn, asid, sv) {
                        e.valid = false;
                    }
                }
            }
            MmuTransition::DataAccess { vaddr, is_write } => {
                match state.expected_data(vaddr, is_write) {
                    Ok(p) => state.last_paddr = Some(p),
                    Err(e) => state.last_err = Some(e),
                }
            }
            MmuTransition::FetchAccess { vaddr } => match state.expected_fetch(vaddr) {
                Ok(p) => state.last_paddr = Some(p),
                Err(e) => state.last_err = Some(e),
            },
        }
        state
    }
}

struct MmuSut {
    bus: Bus,
}

impl StateMachineTest for MmuSut {
    type SystemUnderTest = Self;
    type Reference = MmuSm;

    fn init_test(
        _ref_state: &<Self::Reference as ReferenceStateMachine>::State,
    ) -> Self::SystemUnderTest {
        let mut bus = Bus::new();
        // Stamp each physical RAM page with a unique 16-bit marker so we can verify translated target!
        for (i, &ppn) in MMU_PPNS.iter().enumerate() {
            for off in (0..32u32).step_by(2) {
                let marker = (((i as u16) + 1) << 8) | (off as u16);
                bus.write16(0xA000_0000 | (ppn + off), marker).unwrap();
            }
        }
        Self { bus }
    }

    fn apply(
        mut state: Self::SystemUnderTest,
        ref_state: &<Self::Reference as ReferenceStateMachine>::State,
        transition: <Self::Reference as ReferenceStateMachine>::Transition,
    ) -> Self::SystemUnderTest {
        match transition {
            MmuTransition::MapPage {
                vpn_idx,
                ppn_idx,
                asid,
                size,
                pr,
                dirty,
                shared,
                valid,
                urc,
            } => {
                let saved_priv = state.bus.privileged;
                state.bus.privileged = true;
                let slot = (urc as u32) & 3;
                let mmucr = (state.bus.mmucr & !(0x3F << 10)) | (slot << 10);
                state.bus.write32(0xFF00_0010, mmucr).unwrap();
                state
                    .bus
                    .write32(0xFF00_0000, MMU_VPNS[vpn_idx] | (asid as u32))
                    .unwrap();
                let ptel = MMU_PPNS[ppn_idx]
                    | if valid { 1 << 8 } else { 0 }
                    | ((((size >> 1) & 1) as u32) << 7)
                    | (((pr & 3) as u32) << 5)
                    | (((size & 1) as u32) << 4)
                    | if dirty { 1 << 2 } else { 0 }
                    | if shared { 1 << 1 } else { 0 };
                state.bus.write32(0xFF00_0004, ptel).unwrap();
                state.bus.ldtlb();
                state.bus.privileged = saved_priv;
            }
            MmuTransition::SetAsid(a) => {
                let saved_priv = state.bus.privileged;
                state.bus.privileged = true;
                let pteh = (state.bus.pteh & !0xFF) | (a as u32);
                state.bus.write32(0xFF00_0000, pteh).unwrap();
                state.bus.privileged = saved_priv;
            }
            MmuTransition::SetMmucr {
                at,
                sv,
                ti,
                sqmd,
                urb,
            } => {
                let saved_priv = state.bus.privileged;
                state.bus.privileged = true;
                let mut v = state.bus.mmucr & (0x3F << 10); // preserve URC
                if at {
                    v |= 1 << 0;
                }
                if ti {
                    v |= 1 << 2;
                }
                if sv {
                    v |= 1 << 8;
                }
                if sqmd {
                    v |= 1 << 9;
                }
                v |= ((urb as u32) & 0x3F) << 18;
                state.bus.write32(0xFF00_0010, v).unwrap();
                state.bus.privileged = saved_priv;
            }
            MmuTransition::SetPriv(p) => {
                state.bus.privileged = p;
            }
            MmuTransition::AssocInvalidateUtlb { vpn_idx, asid } => {
                let saved_priv = state.bus.privileged;
                state.bus.privileged = true;
                // Associative write to UTLB addr array (bit 7 = 1, valid = 0)
                state
                    .bus
                    .write32(0xF600_0080, MMU_VPNS[vpn_idx] | (asid as u32))
                    .unwrap();
                state.bus.privileged = saved_priv;
            }
            MmuTransition::DataAccess { vaddr, is_write } => {
                let res = state.bus.translate(vaddr, is_write);
                match (res, ref_state.last_paddr, ref_state.last_err) {
                    (Ok(got_p), Some(exp_p), None) => {
                        assert_eq!(got_p, exp_p, "Data translate mismatch for 0x{vaddr:08X}");
                    }
                    (Err(got_e), None, Some(exp_e)) => {
                        assert_eq!(got_e, exp_e, "Data fault mismatch for 0x{vaddr:08X}");
                    }
                    other => panic!(
                        "Data access mismatch for 0x{vaddr:08X} (priv={}, at={}): {other:?}",
                        ref_state.priv_mode, ref_state.at
                    ),
                }
            }
            MmuTransition::FetchAccess { vaddr } => {
                let res = state.bus.fetch16(vaddr);
                match (res, ref_state.last_paddr, ref_state.last_err) {
                    (Ok(_), Some(_), None) => {}
                    (Err(got_e), None, Some(exp_e)) => {
                        assert_eq!(got_e, exp_e, "Fetch fault mismatch for 0x{vaddr:08X}");
                    }
                    other => panic!(
                        "Fetch access mismatch for 0x{vaddr:08X} (priv={}, at={}): {other:?}",
                        ref_state.priv_mode, ref_state.at
                    ),
                }
            }
        }
        state
    }
}

prop_state_machine! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn mbt_mmu_utlb_itlb(sequential 1..30 => MmuSut);
}

// ============================================================================
// 4. Savestate Round-Trip Equivalence (Stateful Metamorphic Test)
// ============================================================================

#[derive(Clone, Debug)]
enum MachineOp {
    StepCycles(u32),
    StepInstruction,
    KeyEvent {
        row: u8,
        col: u8,
        pressed: bool,
    },
    EnableKeyscIrq,
    WriteRamP0 {
        off: u16,
        val: u32,
    },
    WriteRamP2 {
        off: u16,
        val: u32,
    },
    WriteLcd {
        sel: u8,
        data: u8,
    },
    ScifLoopback {
        byte: u8,
    },
    ToggleVbus(bool),
    WriteTmu {
        tcor: u32,
        start: bool,
    },
    WriteCmt {
        cmcor: u32,
        free_run: bool,
        start: bool,
    },
    WriteEtmu {
        tcor: u32,
        start: bool,
    },
    WriteBcd {
        a: u32,
        b: u32,
        cmd: u16,
    },
    EnableCache,
}

fn arb_machine_op() -> impl Strategy<Value = MachineOp> {
    prop_oneof![
        3 => (1u32..512).prop_map(MachineOp::StepCycles),
        3 => Just(MachineOp::StepInstruction),
        2 => (0u8..10, 0u8..7, any::<bool>()).prop_map(|(row, col, pressed)| MachineOp::KeyEvent { row, col, pressed }),
        1 => Just(MachineOp::EnableKeyscIrq),
        2 => ((0u16..256).prop_map(|x| x * 4), any::<u32>()).prop_map(|(off, val)| MachineOp::WriteRamP0 { off, val }),
        2 => ((0u16..256).prop_map(|x| x * 4), any::<u32>()).prop_map(|(off, val)| MachineOp::WriteRamP2 { off, val }),
        2 => (prop_oneof![Just(0u8), Just(1), Just(4), Just(5), Just(6), Just(7)], any::<u8>()).prop_map(|(sel, data)| MachineOp::WriteLcd { sel, data }),
        1 => any::<u8>().prop_map(|byte| MachineOp::ScifLoopback { byte }),
        1 => any::<bool>().prop_map(MachineOp::ToggleVbus),
        1 => (100u32..5000, any::<bool>()).prop_map(|(tcor, start)| MachineOp::WriteTmu { tcor, start }),
        1 => (10u32..500, any::<bool>(), any::<bool>()).prop_map(|(cmcor, free_run, start)| MachineOp::WriteCmt { cmcor, free_run, start }),
        1 => (5u32..200, any::<bool>()).prop_map(|(tcor, start)| MachineOp::WriteEtmu { tcor, start }),
        1 => (Just(0x1234_5678u32), Just(0x8765_4321u32), 0u16..8).prop_map(|(a, b, cmd)| MachineOp::WriteBcd { a, b, cmd }),
        1 => Just(MachineOp::EnableCache),
    ]
}

fn apply_machine_op(m: &mut Machine, op: &MachineOp) {
    match *op {
        MachineOp::StepCycles(c) => {
            m.step_cycles(c);
        }
        MachineOp::StepInstruction => {
            m.step_instruction();
        }
        MachineOp::KeyEvent { row, col, pressed } => {
            m.set_key(row, col, pressed);
        }
        MachineOp::EnableKeyscIrq => {
            // Enable KEYSC + all KIUINTREG interrupt masks + unmask KEYSC in INTC (IMCR5.7) + IPRF prio 5
            let _ = m.bus.write16(0xA44B_000C, 0x8000);
            let _ = m.bus.write16(0xA44B_0014, 0xFF00);
            let _ = m.bus.write16(0xA408_0014, 0x5000);
            let _ = m.bus.write8(0xA408_00D4, 0x80);
        }
        MachineOp::WriteRamP0 { off, val } => {
            let _ = m.bus.write32(0x0804_0000 + off as u32, val);
        }
        MachineOp::WriteRamP2 { off, val } => {
            let _ = m.bus.write32(0xA804_0000 + off as u32, val);
        }
        MachineOp::WriteLcd { sel, data } => {
            m.bus.lcd.write_select(sel);
            m.bus.lcd.write_data(data);
        }
        MachineOp::ScifLoopback { byte } => {
            let _ = m.bus.write16(0xA441_0018, 0x0001); // LOOP=1
            let _ = m.bus.write16(0xA441_0008, 0x0030); // TE|RE
            let _ = m.bus.write8(0xA441_000C, byte);
        }
        MachineOp::ToggleVbus(v) => {
            m.bus.usb.set_vbus(v);
        }
        MachineOp::WriteTmu { tcor, start } => {
            let _ = m.bus.write32(0xA449_0008, tcor);
            let _ = m.bus.write32(0xA449_000C, tcor);
            let _ = m.bus.write8(0xA449_0004, if start { 1 } else { 0 });
        }
        MachineOp::WriteCmt {
            cmcor,
            free_run,
            start,
        } => {
            let cmcsr = 0x0004 | if free_run { 0x0100 } else { 0 };
            let _ = m.bus.write16(0xA44A_0010, cmcsr);
            let _ = m.bus.write32(0xA44A_0014, 0);
            let _ = m.bus.write32(0xA44A_0018, cmcor);
            let _ = m.bus.write16(0xA44A_0000, if start { 1 } else { 0 });
        }
        MachineOp::WriteEtmu { tcor, start } => {
            let _ = m.bus.write32(0xA44D_0034, tcor);
            let _ = m.bus.write32(0xA44D_0038, tcor);
            let _ = m.bus.write8(0xA44D_003C, 0x01);
            let _ = m.bus.write8(0xA44D_0030, if start { 1 } else { 0 });
        }
        MachineOp::WriteBcd { a, b, cmd } => {
            let _ = m.bus.write32(0xA4CB_0014, a);
            let _ = m.bus.write32(0xA4CB_0018, b);
            let _ = m.bus.write16(0xA4CB_0010, cmd);
        }
        MachineOp::EnableCache => {
            let _ = m.bus.write32(0xFF00_001C, 0x0000_0101);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn mbt_savestate_behavioral_equivalence(
        prefix in prop::collection::vec(arb_machine_op(), 1..25),
        suffix in prop::collection::vec(arb_machine_op(), 1..15),
    ) {
        let mut orig = Machine::new();
        orig.load_test_rom();
        for op in &prefix {
            apply_machine_op(&mut orig, op);
        }
        // Release keys before snapshot (state.rs intentionally releases live pressed keys on restore)
        orig.clear_keys();

        let blob = orig.export_state();
        let mut restored = Machine::new();
        restored.load_test_rom();
        restored.import_state(&blob).expect("import_state must succeed");

        // Flush orig's O-cache lines in our test window so P0/P2 views start coherent like restored's
        // (export_state deliberately writes back O-cache to RAM and import_state invalidates O-cache).
        for off in (0u32..1024).step_by(32) {
            let _ = orig.bus.ocbp(0x0804_0000 + off);
        }

        // Run identical suffix on both machines
        for op in &suffix {
            apply_machine_op(&mut orig, op);
            apply_machine_op(&mut restored, op);
        }

        // Compare observable machine state
        prop_assert_eq!(orig.cpu.pc, restored.cpu.pc, "PC diverged after savestate");
        prop_assert_eq!(orig.cpu.sr, restored.cpu.sr, "SR diverged after savestate");
        prop_assert_eq!(orig.cpu.r, restored.cpu.r, "GPRs diverged after savestate");
        prop_assert_eq!(orig.cpu.cycles, restored.cpu.cycles, "cycles diverged after savestate");
        prop_assert_eq!(orig.cpu.sleeping, restored.cpu.sleeping, "sleeping diverged after savestate");

        let mut fb1 = [0u8; LCD_HEIGHT * LCD_VISIBLE_COLS];
        let mut fb2 = [0u8; LCD_HEIGHT * LCD_VISIBLE_COLS];
        orig.copy_framebuffer(&mut fb1);
        restored.copy_framebuffer(&mut fb2);
        prop_assert_eq!(fb1, fb2, "Framebuffer diverged after savestate");

        // Compare RAM via P0 reads (with cache) AND P2 reads (uncached)
        for off in (0u32..1024).step_by(4) {
            let a = 0x0804_0000 + off;
            prop_assert_eq!(
                orig.bus.read32(a),
                restored.bus.read32(a),
                "Cached RAM diverged at 0x{:08X}", a
            );
        }

        // Compare peripheral observable registers + INTC arbitration
        prop_assert_eq!(orig.bus.read16(0xA441_0010), restored.bus.read16(0xA441_0010), "SCIF SCFSR diverged");
        prop_assert_eq!(orig.bus.read16(0xA441_001C), restored.bus.read16(0xA441_001C), "SCIF SCFDR diverged");
        prop_assert_eq!(orig.bus.read16(0xA4D8_0040), restored.bus.read16(0xA4D8_0040), "USB INTSTS0 diverged");
        prop_assert_eq!(orig.bus.read32(0xA449_000C), restored.bus.read32(0xA449_000C), "TMU0 TCNT diverged");
        prop_assert_eq!(orig.bus.read32(0xA44A_0014), restored.bus.read32(0xA44A_0014), "CMT0 CMCNT diverged");
        prop_assert_eq!(orig.bus.read32(0xA44D_0038), restored.bus.read32(0xA44D_0038), "ETMU0 TCNT diverged");
        prop_assert_eq!(orig.bus.read32(0xA4CB_001C), restored.bus.read32(0xA4CB_001C), "BCD FASDR diverged");
        prop_assert_eq!(orig.bus.keysc.is_irq_pending(), restored.bus.keysc.is_irq_pending(), "KEYSC irq_pending diverged");
        prop_assert_eq!(orig.bus.intc.highest_pending(0), restored.bus.intc.highest_pending(0), "INTC highest_pending diverged");
    }
}

// ============================================================================
// 5. SCIF0 FIFO + Status/IRQ State Machine Model
// ============================================================================

#[derive(Clone, Debug)]
enum ScifTransition {
    WriteScscr {
        tie: bool,
        rie: bool,
        te: bool,
        re: bool,
    },
    WriteScfcr {
        rtrg: u8,
        ttrg: u8,
        tfrst: bool,
        rfrst: bool,
        loopback: bool,
    },
    WriteTx(u8),
    ReceiveExternal(u8),
    ReadRx,
    ClearScfsr(u16),
    ClearSclsr(u16),
}

#[derive(Clone, Debug)]
struct ScifRef {
    tie: bool,
    rie: bool,
    te: bool,
    re: bool,
    rtrg: u8,
    ttrg: u8,
    tfrst: bool,
    rfrst: bool,
    loopback: bool,
    tx: Vec<u8>,
    rx: Vec<u8>,
    tdfe: bool,
    tend: bool,
    rdf: bool,
    dr: bool,
    orer: bool,
    last_rx: Option<u8>,
}

impl ScifRef {
    fn new() -> Self {
        Self {
            tie: false,
            rie: false,
            te: false,
            re: false,
            rtrg: 0,
            ttrg: 0,
            tfrst: false,
            rfrst: false,
            loopback: false,
            tx: Vec::new(),
            rx: Vec::new(),
            tdfe: true,
            tend: true,
            rdf: false,
            dr: false,
            orer: false,
            last_rx: None,
        }
    }

    fn tx_trig(&self) -> usize {
        match self.ttrg & 3 {
            0 => 8,
            1 => 4,
            2 => 2,
            _ => 0,
        }
    }

    fn rx_trig(&self) -> usize {
        match self.rtrg & 3 {
            0 => 1,
            1 => 4,
            2 => 8,
            _ => 14,
        }
    }

    fn refresh(&mut self) {
        self.tdfe = self.tx.len() <= self.tx_trig();
        self.tend = self.tx.is_empty();
        if self.rx.len() >= self.rx_trig() {
            self.rdf = true;
        }
        if !self.rx.is_empty() {
            self.dr = true;
        }
    }

    fn push_rx(&mut self, b: u8) {
        if self.rfrst {
            return;
        }
        if self.rx.len() >= 16 {
            self.orer = true;
        } else {
            self.rx.push(b);
        }
    }

    fn drain_tx(&mut self) {
        if !self.te {
            return;
        }
        let drained = std::mem::take(&mut self.tx);
        for b in drained {
            if self.loopback && self.re {
                self.push_rx(b);
            }
        }
        self.refresh();
    }

    fn irq_pending(&self) -> bool {
        (self.tie && self.tdfe) || (self.rie && (self.rdf || self.dr))
    }
}

struct ScifSm;

impl ReferenceStateMachine for ScifSm {
    type State = ScifRef;
    type Transition = ScifTransition;

    fn init_state() -> BoxedStrategy<Self::State> {
        Just(ScifRef::new()).boxed()
    }

    fn transitions(_state: &Self::State) -> BoxedStrategy<Self::Transition> {
        prop_oneof![
            2 => (any::<bool>(), any::<bool>(), any::<bool>(), any::<bool>()).prop_map(|(tie, rie, te, re)| {
                ScifTransition::WriteScscr { tie, rie, te, re }
            }),
            2 => (0u8..4, 0u8..4, any::<bool>(), any::<bool>(), any::<bool>()).prop_map(|(rtrg, ttrg, tfrst, rfrst, loopback)| {
                ScifTransition::WriteScfcr { rtrg, ttrg, tfrst, rfrst, loopback }
            }),
            4 => any::<u8>().prop_map(ScifTransition::WriteTx),
            3 => any::<u8>().prop_map(ScifTransition::ReceiveExternal),
            4 => Just(ScifTransition::ReadRx),
            2 => any::<u16>().prop_map(ScifTransition::ClearScfsr),
            1 => any::<u16>().prop_map(ScifTransition::ClearSclsr),
        ]
        .boxed()
    }

    fn apply(mut state: Self::State, transition: &Self::Transition) -> Self::State {
        state.last_rx = None;
        match *transition {
            ScifTransition::WriteScscr { tie, rie, te, re } => {
                state.tie = tie;
                state.rie = rie;
                state.te = te;
                state.re = re;
                state.drain_tx();
            }
            ScifTransition::WriteScfcr {
                rtrg,
                ttrg,
                tfrst,
                rfrst,
                loopback,
            } => {
                state.rtrg = rtrg;
                state.ttrg = ttrg;
                state.tfrst = tfrst;
                state.rfrst = rfrst;
                state.loopback = loopback;
                if tfrst {
                    state.tx.clear();
                }
                if rfrst {
                    state.rx.clear();
                    state.rdf = false;
                    state.dr = false;
                }
                state.refresh();
            }
            ScifTransition::WriteTx(b) => {
                if !state.tfrst && state.tx.len() < 16 {
                    state.tx.push(b);
                }
                state.drain_tx();
                state.refresh();
            }
            ScifTransition::ReceiveExternal(b) => {
                if state.re {
                    state.push_rx(b);
                    state.refresh();
                }
            }
            ScifTransition::ReadRx => {
                let v = if state.rx.is_empty() {
                    0
                } else {
                    state.rx.remove(0)
                };
                state.last_rx = Some(v);
                // Note: reading SCFRDR pops the FIFO; SH-4A hardware requires software to clear RDF/DR via SCFSR W0C,
                // OR does SCFRDR clear them? We check FIFO count & data exactness.
            }
            ScifTransition::ClearScfsr(mask) => {
                if (mask & (1 << 1)) == 0 {
                    state.rdf = false;
                }
                if (mask & (1 << 0)) == 0 {
                    state.dr = false;
                }
                state.refresh();
            }
            ScifTransition::ClearSclsr(mask) => {
                if (mask & 1) == 0 {
                    state.orer = false;
                }
            }
        }
        state
    }
}

struct ScifSut(Scif);

impl StateMachineTest for ScifSut {
    type SystemUnderTest = Self;
    type Reference = ScifSm;

    fn init_test(
        _ref_state: &<Self::Reference as ReferenceStateMachine>::State,
    ) -> Self::SystemUnderTest {
        Self(Scif::new())
    }

    fn apply(
        mut state: Self::SystemUnderTest,
        ref_state: &<Self::Reference as ReferenceStateMachine>::State,
        transition: <Self::Reference as ReferenceStateMachine>::Transition,
    ) -> Self::SystemUnderTest {
        match transition {
            ScifTransition::WriteScscr { tie, rie, te, re } => {
                let mut v = 0u16;
                if tie {
                    v |= 1 << 7;
                }
                if rie {
                    v |= 1 << 6;
                }
                if te {
                    v |= 1 << 5;
                }
                if re {
                    v |= 1 << 4;
                }
                state.0.write16(0x08, v);
            }
            ScifTransition::WriteScfcr {
                rtrg,
                ttrg,
                tfrst,
                rfrst,
                loopback,
            } => {
                let mut v = ((rtrg as u16) << 6) | ((ttrg as u16) << 4);
                if tfrst {
                    v |= 1 << 2;
                }
                if rfrst {
                    v |= 1 << 1;
                }
                if loopback {
                    v |= 1 << 0;
                }
                state.0.write16(0x18, v);
            }
            ScifTransition::WriteTx(b) => {
                state.0.write8(0x0C, b);
            }
            ScifTransition::ReceiveExternal(b) => {
                state.0.receive_byte(b);
            }
            ScifTransition::ReadRx => {
                let got = state.0.read8(0x14);
                assert_eq!(Some(got), ref_state.last_rx, "SCFRDR byte mismatch");
            }
            ScifTransition::ClearScfsr(mask) => {
                state.0.write16(0x10, mask);
            }
            ScifTransition::ClearSclsr(mask) => {
                state.0.write16(0x24, mask);
            }
        }
        state
    }

    fn check_invariants(
        state: &Self::SystemUnderTest,
        ref_state: &<Self::Reference as ReferenceStateMachine>::State,
    ) {
        let scfdr = state.0.read16(0x1C);
        let exp_scfdr = ((ref_state.tx.len() as u16) << 8) | (ref_state.rx.len() as u16);
        assert_eq!(scfdr, exp_scfdr, "SCFDR count mismatch");

        let scfsr = state.0.read16(0x10);
        assert_eq!(
            (scfsr & (1 << 6)) != 0,
            ref_state.tend,
            "SCFSR.TEND mismatch"
        );
        assert_eq!(
            (scfsr & (1 << 5)) != 0,
            ref_state.tdfe,
            "SCFSR.TDFE mismatch"
        );
        assert_eq!((scfsr & (1 << 1)) != 0, ref_state.rdf, "SCFSR.RDF mismatch");
        assert_eq!((scfsr & (1 << 0)) != 0, ref_state.dr, "SCFSR.DR mismatch");

        assert_eq!(
            (state.0.read16(0x24) & 1) != 0,
            ref_state.orer,
            "SCLSR.ORER mismatch"
        );
        assert_eq!(
            state.0.is_irq_pending(),
            ref_state.irq_pending(),
            "SCIF IRQ mismatch"
        );
    }
}

prop_state_machine! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn mbt_scif_fifo_and_flags(sequential 1..40 => ScifSut);
}

// ============================================================================
// 6. T6K11/ML9801 LCD Controller Model
// ============================================================================

#[derive(Clone, Debug)]
enum LcdTransition {
    SetDisplayOn(bool),
    SetCounterMode { inc: bool, row_axis: bool },
    SetRow(u8),
    SetCol(u8),
    SetStartLine(u8),
    WritePixelByte(u8),
    ReadPixelByte,
    SetContrast(u8),
}

#[derive(Clone, Debug)]
struct LcdRef {
    ram: [[u8; 16]; 64],
    row: u8,
    col: u8,
    inc: bool,
    row_axis: bool,
    display_on: bool,
    start_line: u8,
    contrast: u8,
    last_read: Option<u8>,
}

impl LcdRef {
    fn new() -> Self {
        Self {
            ram: [[0; 16]; 64],
            row: 0,
            col: 0,
            inc: true,
            row_axis: false,
            display_on: true,
            start_line: 0,
            contrast: 39,
            last_read: None,
        }
    }

    fn step(&mut self) {
        if self.row_axis {
            self.row = if self.inc {
                (self.row + 1) & 63
            } else {
                self.row.wrapping_sub(1) & 63
            };
        } else if self.inc {
            self.col = (self.col + 1) % 20;
        } else {
            self.col = if self.col == 0 { 19 } else { self.col - 1 };
        }
    }
}

struct LcdSm;

impl ReferenceStateMachine for LcdSm {
    type State = LcdRef;
    type Transition = LcdTransition;

    fn init_state() -> BoxedStrategy<Self::State> {
        Just(LcdRef::new()).boxed()
    }

    fn transitions(_state: &Self::State) -> BoxedStrategy<Self::Transition> {
        prop_oneof![
            1 => any::<bool>().prop_map(LcdTransition::SetDisplayOn),
            2 => (any::<bool>(), any::<bool>()).prop_map(|(inc, row_axis)| LcdTransition::SetCounterMode { inc, row_axis }),
            3 => (0u8..64).prop_map(LcdTransition::SetRow),
            3 => (0u8..32).prop_map(LcdTransition::SetCol), // includes out-of-range 20..31 to test clamping
            2 => (0u8..64).prop_map(LcdTransition::SetStartLine),
            5 => any::<u8>().prop_map(LcdTransition::WritePixelByte),
            4 => Just(LcdTransition::ReadPixelByte),
            1 => (0u8..64).prop_map(LcdTransition::SetContrast),
        ]
        .boxed()
    }

    fn apply(mut state: Self::State, transition: &Self::Transition) -> Self::State {
        state.last_read = None;
        match *transition {
            LcdTransition::SetDisplayOn(on) => state.display_on = on,
            LcdTransition::SetCounterMode { inc, row_axis } => {
                state.inc = inc;
                state.row_axis = row_axis;
            }
            LcdTransition::SetRow(r) => state.row = r & 63,
            LcdTransition::SetCol(c) => state.col = (c & 0x1F).min(19),
            LcdTransition::SetStartLine(s) => state.start_line = s & 63,
            LcdTransition::WritePixelByte(b) => {
                if state.col < 16 {
                    state.ram[state.row as usize][state.col as usize] = b;
                }
                state.step();
            }
            LcdTransition::ReadPixelByte => {
                let v = if state.col < 16 {
                    state.ram[state.row as usize][state.col as usize]
                } else {
                    0
                };
                state.step();
                state.last_read = Some(v);
            }
            LcdTransition::SetContrast(c) => state.contrast = c & 63,
        }
        state
    }
}

struct LcdSut(Lcd);

impl StateMachineTest for LcdSut {
    type SystemUnderTest = Self;
    type Reference = LcdSm;

    fn init_test(
        _ref_state: &<Self::Reference as ReferenceStateMachine>::State,
    ) -> Self::SystemUnderTest {
        Self(Lcd::new())
    }

    fn apply(
        mut state: Self::SystemUnderTest,
        ref_state: &<Self::Reference as ReferenceStateMachine>::State,
        transition: <Self::Reference as ReferenceStateMachine>::Transition,
    ) -> Self::SystemUnderTest {
        match transition {
            LcdTransition::SetDisplayOn(on) => {
                state.0.write_select(0x00);
                state.0.write_data(if on { 0x01 } else { 0x00 });
            }
            LcdTransition::SetCounterMode { inc, row_axis } => {
                state.0.write_select(0x01);
                let v = if inc { 1 } else { 0 } | if row_axis { 2 } else { 0 };
                state.0.write_data(v);
            }
            LcdTransition::SetRow(r) => {
                state.0.write_select(0x04);
                state.0.write_data(0x80 | r);
            }
            LcdTransition::SetCol(c) => {
                state.0.write_select(0x04);
                state.0.write_data(c & 0x1F);
            }
            LcdTransition::SetStartLine(s) => {
                state.0.write_select(0x05);
                state.0.write_data(0xC0 | s);
            }
            LcdTransition::WritePixelByte(b) => {
                state.0.write_select(0x07);
                state.0.write_data(b);
            }
            LcdTransition::ReadPixelByte => {
                state.0.write_select(0x07);
                let got = state.0.read_data();
                assert_eq!(Some(got), ref_state.last_read, "LCD VRAM read mismatch");
            }
            LcdTransition::SetContrast(c) => {
                state.0.write_select(0x06);
                state.0.write_data(0x80 | c);
            }
        }
        state
    }

    fn check_invariants(
        state: &Self::SystemUnderTest,
        ref_state: &<Self::Reference as ReferenceStateMachine>::State,
    ) {
        assert_eq!(state.0.is_on(), ref_state.display_on);
        assert_eq!(
            state.0.read_status(),
            if ref_state.display_on { 0xFD } else { 0xDD }
        );
        assert_eq!(state.0.contrast(), ref_state.contrast);
        let mut fb = [0u8; LCD_HEIGHT * LCD_VISIBLE_COLS];
        state.0.copy_packed_framebuffer(&mut fb);
        for y in 0..64 {
            let src_row = (y + ref_state.start_line as usize) & 63;
            for col in 0..16 {
                let exp = if ref_state.display_on {
                    ref_state.ram[src_row][col]
                } else {
                    0
                };
                assert_eq!(
                    fb[y * 16 + col],
                    exp,
                    "LCD framebuffer mismatch at row={y} col={col}"
                );
            }
        }
    }
}

prop_state_machine! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn mbt_lcd_controller(sequential 1..50 => LcdSut);
}

// ============================================================================
// 7. INTC Priority & Mask Arbitration Model
// ============================================================================

/// Representative SH7305 interrupt sources covering IPRA/IPRE/IPRF/IPRG/IPRK/INTPRI00 & IMR/INTMSK00.
const INTC_SOURCES: [u32; 8] = [
    0x400, // TMU0: IPRA[15:12], IMR4.4
    0x420, // TMU1: IPRA[11:8],  IMR4.5
    0x620, // IRQ1: INTPRI00[27:24] (default 15 if 0), INTMSK00.6
    0x800, // DMAC0: IPRE[15:12], IMR1.0
    0xBE0, // KEYSC: IPRF[15:12], IMR5.7
    0xA20, // USB:   IPRF[7:4],   IMR9.1
    0xC00, // SCIF0: IPRG[15:12], IMR? (not masked in is_masked -> always unmasked)
    0xAA0, // RTC PRI: IPRK[15:12], IMR10.1
];

#[derive(Clone, Debug)]
enum IntcTransition {
    Raise(usize),
    Clear(usize),
    TriggerIrq1,
    ClearIrq1Req,
    SetPriority { src_idx: usize, level: u8 },
    SetMask { src_idx: usize, masked: bool },
}

#[derive(Clone, Debug)]
struct IntcRef {
    pending: [bool; 8],
    prio: [u8; 8],
    masked: [bool; 8],
}

impl IntcRef {
    fn new() -> Self {
        let mut masked = [true; 8];
        masked[6] = false; // SCIF0 (0xC00) has no IMR bit mapped in Intc::is_masked
        Self {
            pending: [false; 8],
            prio: [0; 8],
            masked,
        }
    }

    fn effective_prio(&self, idx: usize) -> u8 {
        if idx == 2 && self.prio[idx] == 0 {
            15 // IRQ1 defaults to 15 when INTPRI00 nibble is 0
        } else {
            self.prio[idx]
        }
    }

    fn expected_highest(&self, imask: u8) -> Option<(u32, u8)> {
        let mut best: Option<(u32, u8)> = None;
        // Iterate in ascending intevt order to match BTreeMap tie-breaking
        let mut order: Vec<usize> = (0..8).collect();
        order.sort_by_key(|&i| INTC_SOURCES[i]);
        for i in order {
            if !self.pending[i] || self.masked[i] {
                continue;
            }
            let lvl = self.effective_prio(i);
            if lvl > imask && best.is_none_or(|(_, bl)| lvl > bl) {
                best = Some((INTC_SOURCES[i], lvl));
            }
        }
        best
    }
}

struct IntcSm;

impl ReferenceStateMachine for IntcSm {
    type State = IntcRef;
    type Transition = IntcTransition;

    fn init_state() -> BoxedStrategy<Self::State> {
        Just(IntcRef::new()).boxed()
    }

    fn transitions(_state: &Self::State) -> BoxedStrategy<Self::Transition> {
        prop_oneof![
            3 => (0..8usize).prop_map(IntcTransition::Raise),
            3 => (0..8usize).prop_map(IntcTransition::Clear),
            1 => Just(IntcTransition::TriggerIrq1),
            1 => Just(IntcTransition::ClearIrq1Req),
            3 => (0..8usize, 0u8..16).prop_map(|(src_idx, level)| IntcTransition::SetPriority { src_idx, level }),
            3 => (0..8usize, any::<bool>()).prop_map(|(src_idx, masked)| IntcTransition::SetMask { src_idx, masked }),
        ]
        .boxed()
    }

    fn apply(mut state: Self::State, transition: &Self::Transition) -> Self::State {
        match *transition {
            IntcTransition::Raise(i) => state.pending[i] = true,
            IntcTransition::Clear(i) => state.pending[i] = false,
            IntcTransition::TriggerIrq1 => state.pending[2] = true,
            IntcTransition::ClearIrq1Req => state.pending[2] = false,
            IntcTransition::SetPriority { src_idx, level } => state.prio[src_idx] = level & 0xF,
            IntcTransition::SetMask { src_idx, masked } => {
                if src_idx != 6 {
                    state.masked[src_idx] = masked;
                }
            }
        }
        state
    }
}

struct IntcSut(Intc);

impl StateMachineTest for IntcSut {
    type SystemUnderTest = Self;
    type Reference = IntcSm;

    fn init_test(
        _ref_state: &<Self::Reference as ReferenceStateMachine>::State,
    ) -> Self::SystemUnderTest {
        Self(Intc::new())
    }

    fn apply(
        mut state: Self::SystemUnderTest,
        _ref_state: &<Self::Reference as ReferenceStateMachine>::State,
        transition: <Self::Reference as ReferenceStateMachine>::Transition,
    ) -> Self::SystemUnderTest {
        match transition {
            IntcTransition::Raise(i) => state.0.raise(INTC_SOURCES[i]),
            IntcTransition::Clear(i) => state.0.clear(INTC_SOURCES[i]),
            IntcTransition::TriggerIrq1 => state.0.trigger_irq1(),
            IntcTransition::ClearIrq1Req => state.0.write8(0xA414_0024, 0x00),
            IntcTransition::SetPriority { src_idx, level } => {
                let lvl = (level & 0xF) as u16;
                match src_idx {
                    0 => {
                        let cur = state.0.read16(0xA408_0000);
                        state.0.write16(0xA408_0000, (cur & 0x0FFF) | (lvl << 12));
                    }
                    1 => {
                        let cur = state.0.read16(0xA408_0000);
                        state.0.write16(0xA408_0000, (cur & 0xF0FF) | (lvl << 8));
                    }
                    2 => {
                        let cur = state.0.read32(0xA414_0010);
                        state
                            .0
                            .write32(0xA414_0010, (cur & 0xF0FF_FFFF) | ((lvl as u32) << 24));
                    }
                    3 => {
                        let cur = state.0.read16(0xA408_0010);
                        state.0.write16(0xA408_0010, (cur & 0x0FFF) | (lvl << 12));
                    }
                    4 => {
                        let cur = state.0.read16(0xA408_0014);
                        state.0.write16(0xA408_0014, (cur & 0x0FFF) | (lvl << 12));
                    }
                    5 => {
                        let cur = state.0.read16(0xA408_0014);
                        state.0.write16(0xA408_0014, (cur & 0xFF0F) | (lvl << 4));
                    }
                    6 => {
                        let cur = state.0.read16(0xA408_0018);
                        state.0.write16(0xA408_0018, (cur & 0x0FFF) | (lvl << 12));
                    }
                    7 => {
                        let cur = state.0.read16(0xA408_0028);
                        state.0.write16(0xA408_0028, (cur & 0x0FFF) | (lvl << 12));
                    }
                    _ => unreachable!(),
                }
            }
            IntcTransition::SetMask { src_idx, masked } => {
                let (set_addr, clr_addr, bit) = match src_idx {
                    0 => (0xA408_0090u32, 0xA408_00D0u32, 1u8 << 4),
                    1 => (0xA408_0090, 0xA408_00D0, 1 << 5),
                    2 => (0xA414_0044, 0xA414_0064, 0x40),
                    3 => (0xA408_0084, 0xA408_00C4, 1 << 0),
                    4 => (0xA408_0094, 0xA408_00D4, 1 << 7),
                    5 => (0xA408_00A4, 0xA408_00E4, 1 << 1),
                    6 => return state,
                    7 => (0xA408_00A8, 0xA408_00E8, 1 << 1),
                    _ => unreachable!(),
                };
                if masked {
                    state.0.write8(set_addr, bit);
                } else {
                    state.0.write8(clr_addr, bit);
                }
            }
        }
        state
    }

    fn check_invariants(
        state: &Self::SystemUnderTest,
        ref_state: &<Self::Reference as ReferenceStateMachine>::State,
    ) {
        for imask in 0..=15 {
            let got = state.0.highest_pending(imask).map(|p| (p.intevt, p.level));
            let exp = ref_state.expected_highest(imask);
            assert_eq!(got, exp, "INTC highest_pending({imask}) mismatch");
        }
    }
}

prop_state_machine! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn mbt_intc_arbitration(sequential 1..40 => IntcSut);
}

// ============================================================================
// 8. Timer Tick-Chunking Invariance (CMT, TMU, ETMU, RTC)
// ============================================================================

use sh7305::cmt::Cmt;
use sh7305::etmu::Etmu;
use sh7305::rtc::Rtc;
use sh7305::tmu::Tmu;

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn mbt_cmt_tick_chunking_invariance(
        cmcor in 1u32..64,
        init_cnt in 0u32..32,
        cks in prop_oneof![Just(4u16), Just(5), Just(6)],
        free_run in any::<bool>(),
        chunks in prop::collection::vec(1u32..2000, 1..20),
    ) {
        let cmcsr = cks | if free_run { 0x0100 } else { 0 };
        let mut chunked = Cmt::new();
        chunked.write16(0xA44A_0010, cmcsr);
        chunked.write32(0xA44A_0014, init_cnt);
        chunked.write32(0xA44A_0018, cmcor);
        chunked.write16(0xA44A_0000, 0x0001);

        let mut single = chunked.clone();
        let total: u32 = chunks.iter().copied().sum();

        for c in chunks {
            chunked.tick(c);
        }
        single.tick(total);

        prop_assert_eq!(
            chunked.read32(0xA44A_0014),
            single.read32(0xA44A_0014),
            "CMT CMCNT depends on tick chunk size! (cmcor={}, init={}, free_run={}, total={})",
            cmcor, init_cnt, free_run, total
        );
        prop_assert_eq!(
            chunked.read16(0xA44A_0010),
            single.read16(0xA44A_0010),
            "CMT CMCSR flags depend on tick chunk size!"
        );
    }

    #[test]
    fn mbt_tmu_tick_chunking_invariance(
        tcor in prop_oneof![0u32..64, Just(u32::MAX)],
        init_cnt in 0u32..64,
        tpsc in 0u16..5,
        chunks in prop::collection::vec(1u32..2000, 1..20),
    ) {
        let mut chunked = Tmu::new();
        chunked.write32(0x08, tcor);
        chunked.write32(0x0C, init_cnt);
        chunked.write16(0x10, tpsc | (1 << 5));
        chunked.write8(0x04, 1);

        let mut single = chunked.clone();
        let total: u32 = chunks.iter().copied().sum();

        for c in chunks {
            chunked.tick(c, 14_745_600);
        }
        single.tick(total, 14_745_600);

        prop_assert_eq!(chunked.read32(0x0C), single.read32(0x0C), "TMU TCNT depends on chunk size");
        prop_assert_eq!(chunked.read16(0x10), single.read16(0x10), "TMU TCR depends on chunk size");
    }

    #[test]
    fn mbt_etmu_tick_chunking_invariance(
        tcor in prop_oneof![0u32..32, Just(u32::MAX)],
        init_cnt in 0u32..32,
        chunks in prop::collection::vec(1u32..200_000, 1..20),
    ) {
        let mut chunked = Etmu::new();
        chunked.write32(0xA44D_0034, tcor);
        chunked.write32(0xA44D_0038, init_cnt);
        chunked.write8(0xA44D_003C, 0x01);
        chunked.write8(0xA44D_0030, 0x01);

        let mut single = chunked.clone();
        let total: u32 = chunks.iter().copied().sum();
        let cpu_hz = 29_491_200;

        for c in chunks {
            chunked.tick(c, cpu_hz);
        }
        single.tick(total, cpu_hz);

        prop_assert_eq!(
            chunked.read32(0xA44D_0038),
            single.read32(0xA44D_0038),
            "ETMU TCNT depends on chunk size (tcor=0x{:08X}, init={}, total={})",
            tcor, init_cnt, total
        );
        prop_assert_eq!(chunked.read8(0xA44D_003C), single.read8(0xA44D_003C), "ETMU TCR depends on chunk size");
    }

    #[test]
    fn mbt_rtc_tick_chunking_invariance(
        pes in 0u8..8,
        chunks in prop::collection::vec(1u32..500_000, 1..20),
    ) {
        let mut chunked = Rtc::new();
        chunked.set_datetime(2024, 2, 28, 3, 23, 59, 58);
        chunked.write8(0x1E, (pes << 4) | 0x01);

        let mut single = chunked.clone();
        let total: u32 = chunks.iter().copied().sum();
        let cpu_hz = 29_491_200;

        for c in chunks {
            chunked.tick(c, cpu_hz);
        }
        single.tick(total, cpu_hz);

        for off in [0x00u32, 0x02, 0x04, 0x06, 0x08, 0x0A, 0x0C, 0x1C, 0x1E] {
            prop_assert_eq!(
                chunked.read8(off),
                single.read8(off),
                "RTC reg 0x{:02X} depends on tick chunk size",
                off
            );
        }
        prop_assert_eq!(chunked.read16(0x0E), single.read16(0x0E), "RTC year depends on tick chunk size");
    }
}

// ============================================================================
// 9. ITLB 4-Way LRU Replacement Model
// ============================================================================

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn mbt_itlb_4way_lru_replacement(
        // Sequence of fetches across 6 distinct mapped pages (forcing evictions in the 4-entry ITLB)
        page_seq in prop::collection::vec(0usize..6, 1..40),
    ) {
        let mut bus = Bus::new();
        // Map 6 4-KiB pages in UTLB slots 0..6: 0x0030_0000 + i*0x1000 -> 0x0801_0000 + i*0x1000
        for i in 0..6u32 {
            let mmucr = (i << 10) | 1; // AT=1, URC=i
            bus.write32(0xFF00_0010, mmucr).unwrap();
            bus.write32(0xFF00_0000, 0x0030_0000 + i * 0x1000).unwrap();
            // V=1, SZ=1 (4K), PR=3, D=1
            let ptel = (0x0801_0000 + i * 0x1000) | (1 << 8) | (3 << 5) | (1 << 4) | (1 << 2);
            bus.write32(0xFF00_0004, ptel).unwrap();
            bus.ldtlb();
        }
        // Keep AT=1 with fresh ITLB (itlb starts empty on Bus::new())
        bus.write32(0xFF00_0010, 1).unwrap();

        // Reference true-LRU 4-way cache (front = LRU, back = MRU)
        let mut lru_pages: Vec<usize> = Vec::new();
        // Start with 4 empty slots; note Bus::itlb_lru_victim picks way 3 first when LRUI=0,
        // so we verify set membership (which 4 pages are resident in ITLB!) rather than slot index.
        for &p in &page_seq {
            let vaddr = 0x0030_0000 + (p as u32) * 0x1000;
            bus.fetch16(vaddr).unwrap();

            if let Some(pos) = lru_pages.iter().position(|&x| x == p) {
                lru_pages.remove(pos);
                lru_pages.push(p);
            } else {
                if lru_pages.len() == 4 {
                    lru_pages.remove(0);
                }
                lru_pages.push(p);
            }

            // Collect actual valid VPNs in bus.itlb
            let mut actual: Vec<usize> = bus
                .itlb
                .iter()
                .filter(|e| e.valid)
                .map(|e| ((e.vpn - 0x0030_0000) / 0x1000) as usize)
                .collect();
            actual.sort_unstable();
            let mut expected = lru_pages.clone();
            expected.sort_unstable();
            prop_assert_eq!(
                actual,
                expected,
                "ITLB resident set diverged from true 4-way LRU after fetching page {} (seq={:?})",
                p, page_seq
            );
        }
    }
}

// ============================================================================
// 10. MMU Mixed Page Sizes (1K/4K/64K/1M) + ITLB Assoc Inval + Cache C/WT
// ============================================================================

#[derive(Clone, Debug)]
enum MmuCacheTransition {
    MapSlot {
        slot: usize, // 0..4 (distinct disjoint virtual regions so no multi-hit)
        size: u8,    // 0=1K, 1=4K, 2=64K, 3=1M
        pr: u8,
        dirty: bool,
        c: bool,
        wt: bool,
        shared: bool,
        asid: u8,
        valid: bool,
    },
    SetCcr {
        oce: bool,
        wt: bool,
    },
    SetAsid(u8),
    SetPriv(bool),
    AssocInvalItlb {
        slot: usize,
        asid: u8,
    },
    AssocInvalUtlb {
        slot: usize,
        asid: u8,
    },
    Write32 {
        slot: usize,
        off: u32,
        val: u32,
    },
    Read32 {
        slot: usize,
        off: u32,
    },
    Fetch16 {
        slot: usize,
        off: u32,
    },
    Ocbp {
        slot: usize,
        off: u32,
    },
}

/// Four disjoint 1 MiB-aligned virtual regions in P0 so 1K/4K/64K/1M pages never overlap.
const MMU_MIXED_VPNS: [u32; 4] = [0x0040_0000, 0x0050_0000, 0x0060_0000, 0x0070_0000];
/// Four distinct 64 KiB-aligned physical RAM slices (note: for 1M size, PPN masks to 0x0800_0000).
const MMU_MIXED_PPNS: [u32; 4] = [0x0800_0000, 0x0801_0000, 0x0802_0000, 0x0803_0000];

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn mbt_mmu_mixed_sizes_cache_attrs_and_itlb_inval(
        ops in prop::collection::vec(
            prop_oneof![
                3 => (0usize..4, 0u8..4, 0u8..4, any::<bool>(), any::<bool>(), any::<bool>(), any::<bool>(), 0u8..2, any::<bool>())
                    .prop_map(|(slot, size, pr, dirty, c, wt, shared, asid, valid)| MmuCacheTransition::MapSlot { slot, size, pr, dirty, c, wt, shared, asid, valid }),
                1 => (any::<bool>(), any::<bool>()).prop_map(|(oce, wt)| MmuCacheTransition::SetCcr { oce, wt }),
                1 => (0u8..2).prop_map(MmuCacheTransition::SetAsid),
                1 => any::<bool>().prop_map(MmuCacheTransition::SetPriv),
                1 => (0usize..4, 0u8..2).prop_map(|(slot, asid)| MmuCacheTransition::AssocInvalItlb { slot, asid }),
                1 => (0usize..4, 0u8..2).prop_map(|(slot, asid)| MmuCacheTransition::AssocInvalUtlb { slot, asid }),
                3 => (0usize..4, prop_oneof![Just(0u32), Just(0x100), Just(0x400), Just(0x1000), Just(0x1_0000)], any::<u32>())
                    .prop_map(|(slot, off, val)| MmuCacheTransition::Write32 { slot, off, val }),
                3 => (0usize..4, prop_oneof![Just(0u32), Just(0x100), Just(0x400), Just(0x1000), Just(0x1_0000)])
                    .prop_map(|(slot, off)| MmuCacheTransition::Read32 { slot, off }),
                2 => (0usize..4, prop_oneof![Just(0u32), Just(0x100), Just(0x400), Just(0x1000)])
                    .prop_map(|(slot, off)| MmuCacheTransition::Fetch16 { slot, off }),
                2 => (0usize..4, prop_oneof![Just(0u32), Just(0x100), Just(0x400), Just(0x1000), Just(0x1_0000)])
                    .prop_map(|(slot, off)| MmuCacheTransition::Ocbp { slot, off }),
            ],
            1..35
        )
    ) {
        let mut bus = Bus::new();
        // Enable MMU (AT=1) and O-Cache (OCE=1)
        bus.write32(0xFF00_0010, 1).unwrap();
        bus.write32(0xFF00_001C, 1).unwrap();

        #[derive(Clone, Copy, Default)]
        struct Entry {
            vpn: u32,
            ppn: u32,
            size: u8,
            pr: u8,
            dirty: bool,
            c: bool,
            wt: bool,
            shared: bool,
            asid: u8,
            valid: bool,
        }
        impl Entry {
            fn mask(self) -> u32 {
                match self.size & 3 {
                    0 => 0xFFFF_FC00,
                    1 => 0xFFFF_F000,
                    2 => 0xFFFF_0000,
                    _ => 0xFFF0_0000,
                }
            }
            fn matches(self, vaddr: u32, asid: u8) -> bool {
                self.valid && (self.shared || self.asid == asid) && (self.vpn & self.mask()) == (vaddr & self.mask())
            }
            fn allows(self, is_write: bool, priv_mode: bool) -> bool {
                match self.pr & 3 {
                    0 => priv_mode && !is_write,
                    1 => priv_mode,
                    2 => !is_write,
                    _ => true,
                }
            }
            fn translate(self, vaddr: u32) -> u32 {
                let m = self.mask();
                (self.ppn & m) | (vaddr & !m)
            }
        }

        let mut utlb = [Entry::default(); 4];
        let mut asid = 0u8;
        let mut priv_mode = true;
        let mut oce = true;
        let mut ccr_wt = false;

        for op in ops {
            match op {
                MmuCacheTransition::MapSlot { slot, size, pr, dirty, c, wt, shared, asid: a, valid } => {
                    let saved_p = bus.privileged;
                    bus.privileged = true;
                    let mmucr = (bus.mmucr & !(0x3F << 10)) | ((slot as u32) << 10);
                    bus.write32(0xFF00_0010, mmucr).unwrap();
                    bus.write32(0xFF00_0000, MMU_MIXED_VPNS[slot] | (a as u32)).unwrap();
                    let ptel = MMU_MIXED_PPNS[slot]
                        | if valid { 1 << 8 } else { 0 }
                        | ((((size >> 1) & 1) as u32) << 7)
                        | (((pr & 3) as u32) << 5)
                        | (((size & 1) as u32) << 4)
                        | if c { 1 << 3 } else { 0 }
                        | if dirty { 1 << 2 } else { 0 }
                        | if shared { 1 << 1 } else { 0 }
                        | if wt { 1 } else { 0 };
                    bus.write32(0xFF00_0004, ptel).unwrap();
                    bus.ldtlb();
                    // Verify UTLB address/data array readback matches what LDTLB loaded!
                    let addr_word = bus.read32(0xF600_0000 | ((slot as u32) << 8)).unwrap();
                    let data_word = bus.read32(0xF700_0000 | ((slot as u32) << 8)).unwrap();
                    prop_assert_eq!(addr_word & 0xFFFF_FC00, MMU_MIXED_VPNS[slot]);
                    prop_assert_eq!((addr_word & (1 << 8)) != 0, valid);
                    prop_assert_eq!((addr_word & (1 << 9)) != 0, dirty);
                    prop_assert_eq!((addr_word & 0xFF) as u8, a);
                    prop_assert_eq!(data_word, ptel, "UTLB data array readback mismatch");

                    // Restore current ASID
                    bus.write32(0xFF00_0000, (bus.pteh & !0xFF) | (asid as u32)).unwrap();
                    bus.privileged = saved_p;
                    utlb[slot] = Entry {
                        vpn: MMU_MIXED_VPNS[slot],
                        ppn: MMU_MIXED_PPNS[slot],
                        size, pr, dirty, c, wt, shared, asid: a, valid,
                    };
                }
                MmuCacheTransition::SetCcr { oce: o, wt: w } => {
                    let saved_p = bus.privileged;
                    bus.privileged = true;
                    let val = if o { 1 } else { 0 } | if w { 2 } else { 0 };
                    bus.write32(0xFF00_001C, val).unwrap();
                    bus.privileged = saved_p;
                    oce = o;
                    ccr_wt = w;
                }
                MmuCacheTransition::SetAsid(a) => {
                    let saved_p = bus.privileged;
                    bus.privileged = true;
                    bus.write32(0xFF00_0000, (bus.pteh & !0xFF) | (a as u32)).unwrap();
                    bus.privileged = saved_p;
                    asid = a;
                }
                MmuCacheTransition::SetPriv(p) => {
                    bus.privileged = p;
                    priv_mode = p;
                }
                MmuCacheTransition::AssocInvalItlb { slot, asid: a } => {
                    let saved_p = bus.privileged;
                    bus.privileged = true;
                    bus.write32(0xF200_0080, MMU_MIXED_VPNS[slot] | (a as u32)).unwrap();
                    bus.privileged = saved_p;
                }
                MmuCacheTransition::AssocInvalUtlb { slot, asid: a } => {
                    let saved_p = bus.privileged;
                    bus.privileged = true;
                    bus.write32(0xF600_0080, MMU_MIXED_VPNS[slot] | (a as u32)).unwrap();
                    bus.privileged = saved_p;
                    if utlb[slot].matches(MMU_MIXED_VPNS[slot], a) {
                        utlb[slot].valid = false;
                    }
                }
                MmuCacheTransition::Write32 { slot, off, val } => {
                    let vaddr = MMU_MIXED_VPNS[slot] + off;
                    let e = utlb[slot];
                    let res = bus.write32(vaddr, val);
                    if !e.matches(vaddr, asid) {
                        prop_assert_eq!(res, Err(BusError::TlbMiss { addr: vaddr, is_write: true }));
                        prop_assert_eq!(bus.tea, vaddr, "TEA not latched on TLB miss");
                        prop_assert_eq!(bus.pteh, (vaddr & 0xFFFF_FC00) | (asid as u32), "PTEH not latched on TLB miss");
                    } else if !e.allows(true, priv_mode) {
                        prop_assert_eq!(res, Err(BusError::TlbProtection { addr: vaddr, is_write: true }));
                        prop_assert_eq!(bus.tea, vaddr);
                    } else if !e.dirty {
                        prop_assert_eq!(res, Err(BusError::InitialPageWrite { addr: vaddr }));
                        prop_assert_eq!(bus.tea, vaddr);
                    } else {
                        prop_assert!(res.is_ok());
                        let paddr = e.translate(vaddr);
                        // Verify write-through / uncached immediately reaches backing RAM!
                        let is_copyback = oce && e.c && !e.wt && !ccr_wt;
                        if !is_copyback {
                            let saved_p = bus.privileged;
                            bus.privileged = true;
                            let ram_val = bus.read32(0xA000_0000 | paddr).unwrap();
                            bus.privileged = saved_p;
                            prop_assert_eq!(
                                ram_val, val,
                                "Uncached or write-through write did not immediately update backing RAM (oce={}, c={}, wt={}, ccr_wt={})",
                                oce, e.c, e.wt, ccr_wt
                            );
                        }
                    }
                }
                MmuCacheTransition::Read32 { slot, off } => {
                    let vaddr = MMU_MIXED_VPNS[slot] + off;
                    let e = utlb[slot];
                    let res = bus.read32(vaddr);
                    if !e.matches(vaddr, asid) {
                        prop_assert_eq!(res, Err(BusError::TlbMiss { addr: vaddr, is_write: false }));
                        prop_assert_eq!(bus.tea, vaddr);
                        prop_assert_eq!(bus.pteh, (vaddr & 0xFFFF_FC00) | (asid as u32));
                    } else if !e.allows(false, priv_mode) {
                        prop_assert_eq!(res, Err(BusError::TlbProtection { addr: vaddr, is_write: false }));
                        prop_assert_eq!(bus.tea, vaddr);
                    } else {
                        prop_assert!(res.is_ok());
                    }
                }
                MmuCacheTransition::Fetch16 { slot, off } => {
                    let vaddr = MMU_MIXED_VPNS[slot] + off;
                    // Invalidate stale ITLB first when checking against UTLB, or just ensure no panic
                    let _ = bus.fetch16(vaddr);
                }
                MmuCacheTransition::Ocbp { slot, off } => {
                    let vaddr = MMU_MIXED_VPNS[slot] + off;
                    let e = utlb[slot];
                    let res = bus.ocbp(vaddr);
                    if e.matches(vaddr, asid) && e.allows(false, priv_mode) {
                        prop_assert!(res.is_ok());
                        // After OCBP on a cacheable page (C=1), P0 read must equal uncached P2 RAM!
                        if e.c {
                            let paddr = e.translate(vaddr);
                            let saved_p = bus.privileged;
                            bus.privileged = true;
                            let p2_val = bus.read32(0xA000_0000 | paddr).unwrap();
                            bus.privileged = saved_p;
                            let p0_val = bus.read32(vaddr).unwrap();
                            prop_assert_eq!(p0_val, p2_val, "After OCBP on C=1 page, P0 read must match P2 RAM");
                        }
                    }
                }
            }
        }
    }
}

// ============================================================================
// 11. DMAC State Machine Model (DMAOR.DME, CHCR.TE sticky, MSTPCR0, XRAM/RAM)
// ============================================================================

#[derive(Clone, Copy, Debug)]
enum DmacSrcKind {
    Ram,
    Xram,
}

#[derive(Clone, Debug)]
enum DmacTransition {
    SetGated(bool),
    WriteDmaor {
        dme: bool,
        ae: bool,
        nmif: bool,
    },
    ConfigureAndArm {
        ch: usize, // 0, 1, or 4 (CH4 uses IMR5.4 / IPRF / INTEVT 0xB80)
        src_kind: DmacSrcKind,
        src_off: u16,
        dst_off: u16,
        count: u8,
        ts: u8, // 0=1B, 1=2B, 2=4B, 3=16B, 4=32B
        sm: u8, // 0=fixed, 1=inc, 2=dec
        dm: u8, // 0=fixed, 1=inc, 2=dec
        de: bool,
        ie: bool,
    },
    ReadChcr(usize),
    ClearChcr(usize),
    SeedMem {
        src_kind: DmacSrcKind,
        off: u8,
        val: u32,
    },
}

#[derive(Clone, Debug, Default)]
struct RefDmacCh {
    sar: u32,
    dar: u32,
    tcr: u32,
    chcr: u32,
    te_read: bool,
}

#[derive(Clone, Debug)]
struct DmacRef {
    ram: Vec<u8>,  // 512 bytes at 0x0802_0000
    xram: Vec<u8>, // 512 bytes at 0xE500_7000
    gated: bool,
    dmaor: u16,
    ae_read: bool,
    channels: [RefDmacCh; 6],
    irq_pending: [bool; 6],
}

const DMAC_RAM_BASE: u32 = 0x0802_0000;
const DMAC_XRAM_BASE: u32 = 0xE500_7000;
const DMAC_CH_OFFS: [u32; 6] = [0x20, 0x30, 0x40, 0x50, 0x70, 0x80];
const DMAC_CH_INTEVTS: [u32; 6] = [0x800, 0x820, 0x840, 0x860, 0xB80, 0xBA0];

impl DmacRef {
    fn new() -> Self {
        let mut ram = vec![0u8; 512];
        let mut xram = vec![0u8; 512];
        for i in 0..512 {
            ram[i] = (i as u8).wrapping_mul(3).wrapping_add(1);
            xram[i] = (i as u8).wrapping_mul(7).wrapping_add(0x50);
        }
        Self {
            ram,
            xram,
            gated: false,
            dmaor: 0,
            ae_read: false,
            channels: Default::default(),
            irq_pending: [false; 6],
        }
    }

    fn read_byte(&self, addr: u32) -> u8 {
        if (DMAC_RAM_BASE..DMAC_RAM_BASE + 512).contains(&addr) {
            self.ram[(addr - DMAC_RAM_BASE) as usize]
        } else if (DMAC_XRAM_BASE..DMAC_XRAM_BASE + 512).contains(&addr) {
            self.xram[(addr - DMAC_XRAM_BASE) as usize]
        } else {
            0
        }
    }

    fn write_byte(&mut self, addr: u32, v: u8) {
        if (DMAC_RAM_BASE..DMAC_RAM_BASE + 512).contains(&addr) {
            self.ram[(addr - DMAC_RAM_BASE) as usize] = v;
        } else if (DMAC_XRAM_BASE..DMAC_XRAM_BASE + 512).contains(&addr) {
            self.xram[(addr - DMAC_XRAM_BASE) as usize] = v;
        }
    }

    fn write_chcr(&mut self, ch: usize, mut val: u32) {
        if self.gated {
            return;
        }
        let prev = self.channels[ch].chcr;
        if (prev & 2) != 0 && (val & 2) == 0 {
            if self.channels[ch].te_read {
                self.channels[ch].te_read = false;
            } else {
                val |= 2;
            }
        }
        self.channels[ch].chcr = val;
        let de = (val & 1) != 0;
        let te = (val & 2) != 0;
        let ie = (val & 4) != 0;
        if !te {
            self.irq_pending[ch] = false;
        }
        if !de || te || (self.dmaor & 0x0007) != 0x0001 {
            return;
        }
        let mut sar = self.channels[ch].sar;
        let mut dar = self.channels[ch].dar;
        let count = self.channels[ch].tcr & 0x00FF_FFFF;
        let ts = (((val >> 20) & 1) << 2) | ((val >> 3) & 3);
        let unit: u32 = match ts {
            0 => 1,
            1 => 2,
            2 => 4,
            3 => 16,
            4 => 32,
            _ => 1,
        };
        let sm = (val >> 12) & 3;
        let dm = (val >> 14) & 3;
        let eff_sm = if ts == 4 && sm == 2 { 0 } else { sm };
        let eff_dm = if ts == 4 && dm == 2 { 0 } else { dm };
        let dec_step = if ts == 3 { 4 } else { unit };
        for _ in 0..count {
            if ts == 3 && ((sar & 0xF) != 0 || (dar & 0xF) != 0) {
                self.dmaor |= 4;
            } else {
                for k in 0..unit {
                    let b = self.read_byte(sar.wrapping_add(k));
                    self.write_byte(dar.wrapping_add(k), b);
                }
            }
            match eff_sm {
                1 => sar = sar.wrapping_add(unit),
                2 => sar = sar.wrapping_sub(dec_step),
                _ => {}
            }
            match eff_dm {
                1 => dar = dar.wrapping_add(unit),
                2 => dar = dar.wrapping_sub(dec_step),
                _ => {}
            }
        }
        self.channels[ch].sar = sar;
        self.channels[ch].dar = dar;
        self.channels[ch].tcr = 0;
        self.channels[ch].chcr = val | 2;
        if ie {
            self.irq_pending[ch] = true;
        }
    }
}

struct DmacSm;

impl ReferenceStateMachine for DmacSm {
    type State = DmacRef;
    type Transition = DmacTransition;

    fn init_state() -> BoxedStrategy<Self::State> {
        Just(DmacRef::new()).boxed()
    }

    fn transitions(_state: &Self::State) -> BoxedStrategy<Self::Transition> {
        let ch_strat = prop_oneof![Just(0usize), Just(1), Just(4)];
        let kind_strat = prop_oneof![Just(DmacSrcKind::Ram), Just(DmacSrcKind::Xram)];
        prop_oneof![
            1 => any::<bool>().prop_map(DmacTransition::SetGated),
            2 => (any::<bool>(), any::<bool>(), any::<bool>()).prop_map(|(dme, ae, nmif)| DmacTransition::WriteDmaor { dme, ae, nmif }),
            4 => (
                ch_strat.clone(),
                kind_strat.clone(),
                (0u16..4).prop_map(|x| x * 32 + 64), // stays inside 0..512 even when decrementing!
                (0u16..4).prop_map(|x| x * 32 + 256),
                1u8..=3,
                0u8..=4,
                0u8..=2,
                0u8..=2,
                any::<bool>(),
                any::<bool>(),
            ).prop_map(|(ch, src_kind, src_off, dst_off, count, ts, sm, dm, de, ie)| {
                DmacTransition::ConfigureAndArm { ch, src_kind, src_off, dst_off, count, ts, sm, dm, de, ie }
            }),
            2 => ch_strat.clone().prop_map(DmacTransition::ReadChcr),
            2 => ch_strat.prop_map(DmacTransition::ClearChcr),
            1 => (kind_strat, (0u8..64).prop_map(|x| x * 4), any::<u32>()).prop_map(|(src_kind, off, val)| DmacTransition::SeedMem { src_kind, off, val }),
        ]
        .boxed()
    }

    fn apply(mut state: Self::State, transition: &Self::Transition) -> Self::State {
        match *transition {
            DmacTransition::SetGated(g) => state.gated = g,
            DmacTransition::WriteDmaor { dme, ae, nmif } => {
                if !state.gated {
                    let mut v =
                        if dme { 1 } else { 0 } | if nmif { 2 } else { 0 } | if ae { 4 } else { 0 };
                    if (state.dmaor & 4) != 0 && (v & 4) == 0 {
                        if state.ae_read {
                            state.ae_read = false;
                        } else {
                            v |= 4;
                        }
                    }
                    state.dmaor = v;
                    if (v & 7) == 1 {
                        for ch in 0..6 {
                            let chcr = state.channels[ch].chcr;
                            if (chcr & 3) == 1 {
                                state.write_chcr(ch, chcr);
                            }
                        }
                    }
                }
            }
            DmacTransition::ConfigureAndArm {
                ch,
                src_kind,
                src_off,
                dst_off,
                count,
                ts,
                sm,
                dm,
                de,
                ie,
            } => {
                if !state.gated {
                    let src_base = match src_kind {
                        DmacSrcKind::Ram => DMAC_RAM_BASE,
                        DmacSrcKind::Xram => DMAC_XRAM_BASE,
                    };
                    state.channels[ch].sar = src_base + src_off as u32;
                    state.channels[ch].dar = DMAC_RAM_BASE + dst_off as u32;
                    state.channels[ch].tcr = count as u32;
                    let chcr = ((dm as u32) << 14)
                        | ((sm as u32) << 12)
                        | (4 << 8)
                        | ((((ts >> 2) & 1) as u32) << 20)
                        | (((ts & 3) as u32) << 3)
                        | if ie { 4 } else { 0 }
                        | if de { 1 } else { 0 };
                    state.write_chcr(ch, chcr);
                }
            }
            DmacTransition::ReadChcr(ch) => {
                if !state.gated && (state.channels[ch].chcr & 2) != 0 {
                    state.channels[ch].te_read = true;
                }
            }
            DmacTransition::ClearChcr(ch) => {
                state.write_chcr(ch, 0);
            }
            DmacTransition::SeedMem { src_kind, off, val } => {
                let bytes = val.to_be_bytes();
                let dst = match src_kind {
                    DmacSrcKind::Ram => &mut state.ram,
                    DmacSrcKind::Xram => &mut state.xram,
                };
                dst[off as usize..off as usize + 4].copy_from_slice(&bytes);
            }
        }
        state
    }
}

struct DmacSut(Bus);

impl StateMachineTest for DmacSut {
    type SystemUnderTest = Self;
    type Reference = DmacSm;

    fn init_test(
        ref_state: &<Self::Reference as ReferenceStateMachine>::State,
    ) -> Self::SystemUnderTest {
        let mut bus = Bus::new();
        // Seed initial RAM & XRAM bytes identically to ref_state
        for i in 0..512u32 {
            bus.write8(0xA000_0000 | (DMAC_RAM_BASE + i), ref_state.ram[i as usize])
                .unwrap();
            bus.write8(DMAC_XRAM_BASE + i, ref_state.xram[i as usize])
                .unwrap();
        }
        // Unmask DMAC0..5 in INTC and assign priorities so we can observe IRQ lines via highest_pending()
        bus.write16(0xA408_0010, 0x5000).unwrap(); // IPRE[15:12] = 5 (DMAC0..3)
        bus.write16(0xA408_0014, 0x0500).unwrap(); // IPRF[11:8]  = 5 (DMAC4..5)
        bus.write8(0xA408_00C4, 0x0F).unwrap(); // IMCR1 unmask DMAC0..3
        bus.write8(0xA408_00D4, 0x30).unwrap(); // IMCR5 unmask DMAC4..5
        Self(bus)
    }

    fn apply(
        mut state: Self::SystemUnderTest,
        _ref_state: &<Self::Reference as ReferenceStateMachine>::State,
        transition: <Self::Reference as ReferenceStateMachine>::Transition,
    ) -> Self::SystemUnderTest {
        match transition {
            DmacTransition::SetGated(g) => {
                let cur = state.0.read32(0xA415_0030).unwrap();
                let next = if g { cur | (1 << 21) } else { cur & !(1 << 21) };
                state.0.write32(0xA415_0030, next).unwrap();
            }
            DmacTransition::WriteDmaor { dme, ae, nmif } => {
                let v = if dme { 1 } else { 0 } | if nmif { 2 } else { 0 } | if ae { 4 } else { 0 };
                state.0.write16(0xFE00_8060, v).unwrap();
            }
            DmacTransition::ConfigureAndArm {
                ch,
                src_kind,
                src_off,
                dst_off,
                count,
                ts,
                sm,
                dm,
                de,
                ie,
            } => {
                let base = 0xFE00_8000 + DMAC_CH_OFFS[ch];
                let src_base = match src_kind {
                    DmacSrcKind::Ram => DMAC_RAM_BASE,
                    DmacSrcKind::Xram => DMAC_XRAM_BASE,
                };
                state.0.write32(base, src_base + src_off as u32).unwrap();
                state
                    .0
                    .write32(base + 4, DMAC_RAM_BASE + dst_off as u32)
                    .unwrap();
                state.0.write32(base + 8, count as u32).unwrap();
                let chcr = ((dm as u32) << 14)
                    | ((sm as u32) << 12)
                    | (4 << 8)
                    | ((((ts >> 2) & 1) as u32) << 20)
                    | (((ts & 3) as u32) << 3)
                    | if ie { 4 } else { 0 }
                    | if de { 1 } else { 0 };
                state.0.write32(base + 12, chcr).unwrap();
            }
            DmacTransition::ReadChcr(ch) => {
                let base = 0xFE00_8000 + DMAC_CH_OFFS[ch];
                let _ = state.0.read32(base + 12).unwrap();
            }
            DmacTransition::ClearChcr(ch) => {
                let base = 0xFE00_8000 + DMAC_CH_OFFS[ch];
                state.0.write32(base + 12, 0).unwrap();
            }
            DmacTransition::SeedMem { src_kind, off, val } => {
                let addr = match src_kind {
                    DmacSrcKind::Ram => 0xA000_0000 | (DMAC_RAM_BASE + off as u32),
                    DmacSrcKind::Xram => DMAC_XRAM_BASE + off as u32,
                };
                state.0.write32(addr, val).unwrap();
            }
        }
        state
    }

    fn check_invariants(
        state: &Self::SystemUnderTest,
        ref_state: &<Self::Reference as ReferenceStateMachine>::State,
    ) {
        // Check RAM & XRAM byte-for-byte
        let ram_start = (DMAC_RAM_BASE - 0x0800_0000) as usize;
        assert_eq!(
            &state.0.ram[ram_start..ram_start + 512],
            &ref_state.ram[..],
            "DMAC RAM diverged"
        );
        assert_eq!(
            &state.0.xram[..512],
            &ref_state.xram[..],
            "DMAC XRAM diverged"
        );

        // Check INTC pending DMAC IRQs match
        let expected_irq = (0..6)
            .filter(|&c| ref_state.irq_pending[c])
            .map(|c| DMAC_CH_INTEVTS[c])
            .min();
        let actual_irq = state.0.intc.highest_pending(0).map(|p| p.intevt);
        assert_eq!(actual_irq, expected_irq, "DMAC INTC IRQ mismatch");
    }
}

prop_state_machine! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn mbt_dmac_state_machine(sequential 1..30 => DmacSut);
}

// ============================================================================
// 12. CPU Control-Flow, Exceptions, Delay Slots, Repeat Loops, MOVLI/MOVCO
// ============================================================================

#[derive(Clone, Debug)]
enum CtrlScenario {
    /// Delayed branch (`BRA`, `BSR`, `JMP`, `JSR`, `RTS`, `BT/S`, `BF/S`) with a slot-illegal op in its delay slot.
    SlotIllegal {
        branch_kind: u8,
        illegal_slot_op: u16,
    },
    /// Delayed branch whose delay slot causes an Address Error (`MOV.L` at odd address).
    FaultInDelaySlot { branch_kind: u8 },
    /// `RTE` returning from kernel mode (RB=1, MD=1, BL=1) to user mode (MD=0, RB=0, BL=0)
    /// while executing a kernel-only read/STC in the `RTE` delay slot.
    RteKernelSlotThenUser { target_user_op: u16, flip_rb: bool },
    /// `RTE` whose delay slot faults (unaligned `MOV.L`) -> exception handler must NOT drop `SR` to `SSR`!
    RteSlotFault,
    /// `TRAPA #imm` with prior `MOVLI.L` -> verifies `TRA`, `EXPEVT=0x160`, `SPC=pc+2`, `ll_active` cleared.
    TrapaClearsLl { imm: u8 },
    /// SH4AL-DSP `LDRS`/`LDRE`/`SETRC` repeat loop with varying body length (1..=3) and count (0..=5).
    RepeatLoop { count: u8, body_len: usize },
    /// `SLEEP` woken by pending IRQ with `SR.BL` = 0 or 1 and varying `SR.IMASK` vs IRQ priority.
    SleepWakeup { bl: bool, imask: u8, irq_prio: u8 },
    /// `LDC Rm, SR` bank-switching invariant (`R0..R7` <-> `R0_BANK..R7_BANK`).
    BankSwitch {
        r0_b0: u32,
        r0_b1: u32,
        flips: Vec<bool>,
    },
}

fn arb_ctrl_scenario() -> impl Strategy<Value = CtrlScenario> {
    let slot_illegal_op = prop_oneof![
        Just(0xA000u16), // BRA
        Just(0xB000u16), // BSR
        Just(0x000Bu16), // RTS
        Just(0x002Bu16), // RTE
        Just(0x412Bu16), // JMP @R1
        Just(0x410Bu16), // JSR @R1
        Just(0xC301u16), // TRAPA #1
        Just(0xC701u16), // MOVA @(4,PC), R0
        Just(0x9001u16), // MOV.W @(2,PC), R0
        Just(0xD001u16), // MOV.L @(4,PC), R0
        Just(0x8901u16), // BT
        Just(0x8B01u16), // BF
        Just(0x8D01u16), // BT/S
        Just(0x8F01u16), // BF/S
    ];
    prop_oneof![
        3 => (0u8..7, slot_illegal_op).prop_map(|(branch_kind, illegal_slot_op)| CtrlScenario::SlotIllegal { branch_kind, illegal_slot_op }),
        2 => (0u8..4).prop_map(|branch_kind| CtrlScenario::FaultInDelaySlot { branch_kind }),
        2 => (prop_oneof![Just(0x0009u16), Just(0x001Bu16), Just(0x0002u16)], any::<bool>())
            .prop_map(|(target_user_op, flip_rb)| CtrlScenario::RteKernelSlotThenUser { target_user_op, flip_rb }),
        2 => Just(CtrlScenario::RteSlotFault),
        2 => any::<u8>().prop_map(|imm| CtrlScenario::TrapaClearsLl { imm }),
        3 => (0u8..=5, 1usize..=3).prop_map(|(count, body_len)| CtrlScenario::RepeatLoop { count, body_len }),
        3 => (any::<bool>(), 0u8..16, 1u8..16).prop_map(|(bl, imask, irq_prio)| CtrlScenario::SleepWakeup { bl, imask, irq_prio }),
        2 => (any::<u32>(), any::<u32>(), prop::collection::vec(any::<bool>(), 1..10))
            .prop_map(|(r0_b0, r0_b1, flips)| CtrlScenario::BankSwitch { r0_b0, r0_b1, flips }),
    ]
}

fn write_ops_ram(m: &mut Machine, base: u32, ops: &[u16]) {
    for (i, &op) in ops.iter().enumerate() {
        m.bus.write16(base + (i as u32) * 2, op).unwrap();
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn mbt_cpu_control_flow_and_exceptions(scenario in arb_ctrl_scenario()) {
        let mut m = Machine::new();
        let code_base: u32 = 0xA801_0000; // P2 uncached RAM
        let vbr_base: u32 = 0xA801_1000;
        m.cpu.vbr = vbr_base;
        // Put NOP at VBR+0x100 and VBR+0x600 so we can stop immediately on entry
        write_ops_ram(&mut m, vbr_base + 0x100, &[0x0009, 0x0009]);
        write_ops_ram(&mut m, vbr_base + 0x600, &[0x0009, 0x0009]);
        // Start in kernel mode, RB=0, BL=0, IMASK=0
        m.cpu.set_sr(0x4000_0000);
        m.cpu.pc = code_base;

        match scenario {
            CtrlScenario::SlotIllegal { branch_kind, illegal_slot_op } => {
                // Prepare branch instruction (always taken!) at code_base, followed by illegal_slot_op
                m.cpu.set_t(true);
                m.cpu.r[1] = code_base + 0x20;
                m.cpu.pr = code_base + 0x20;
                let branch_op = match branch_kind {
                    0 => 0xA00E, // BRA +0x20
                    1 => 0xB00E, // BSR +0x20
                    2 => 0x412B, // JMP @R1
                    3 => 0x410B, // JSR @R1
                    4 => 0x000B, // RTS
                    5 => 0x8D0E, // BT/S +0x20 (T=1)
                    _ => {
                        m.cpu.set_t(false);
                        0x8F0E // BF/S +0x20 (T=0)
                    }
                };
                write_ops_ram(&mut m, code_base, &[branch_op, illegal_slot_op, 0x0009]);
                m.step_instruction(); // executes branch -> enters delay slot
                m.step_instruction(); // executes illegal_slot_op -> must trap!
                prop_assert_eq!(m.cpu.pc, vbr_base + 0x100, "Slot illegal must vector to VBR+0x100");
                prop_assert_eq!(m.bus.expevt, 0x1A0, "Slot illegal EXPEVT must be 0x1A0");
                prop_assert_eq!(m.cpu.spc, code_base, "Slot illegal SPC must be branch_pc");
                prop_assert_ne!(m.cpu.sr & 0x7000_0000, 0);
            }
            CtrlScenario::FaultInDelaySlot { branch_kind } => {
                m.cpu.r[1] = code_base + 0x20;
                m.cpu.r[2] = 0xA801_0001; // odd address -> MOV.L @R2, R0 raises AddressError
                m.cpu.pr = code_base + 0x20;
                let branch_op = match branch_kind {
                    0 => 0xA00E, // BRA
                    1 => 0xB00E, // BSR
                    2 => 0x412B, // JMP @R1
                    _ => 0x000B, // RTS
                };
                write_ops_ram(&mut m, code_base, &[branch_op, 0x6022, 0x0009]); // 0x6022 = MOV.L @R2, R0
                m.step_instruction();
                m.step_instruction();
                prop_assert_eq!(m.cpu.pc, vbr_base + 0x100);
                prop_assert_eq!(m.bus.expevt, 0x0E0, "Read address error EXPEVT must be 0x0E0");
                prop_assert_eq!(m.bus.tea, 0xA801_0001);
                prop_assert_eq!(m.cpu.spc, code_base, "Fault in delay slot must report SPC = branch_pc");
            }
            CtrlScenario::RteKernelSlotThenUser { target_user_op, flip_rb } => {
                // Place user code in P0 RAM (0x0801_0040, MMU disabled) so user mode can fetch it
                let user_pc: u32 = 0x0801_0040;
                write_ops_ram(&mut m, 0xA801_0040, &[target_user_op, 0x0009]);
                // Verified live on SH7305 silicon: RTE loads SR = SSR immediately (so delay slot
                // executes in SSR's mode/bank), while the delay-slot instruction FETCH stays privileged.
                // Kernel code: RTE; ADD #1, R3 (unprivileged op fetched from P2 kernel space!)
                write_ops_ram(&mut m, code_base, &[0x002B, 0x7301, 0x0009]);
                let init_sr = 0x5000_0000 | if flip_rb { 0x2000_0000 } else { 0 };
                m.cpu.set_sr(init_sr);
                m.cpu.spc = user_pc;
                m.cpu.ssr = 0x0000_0000; // user mode (MD=0, RB=0, BL=0)
                m.cpu.r[3] = 0x100;
                m.cpu.r_bank[3] = 0x200;
                m.step_instruction(); // RTE -> loads SR=0 immediately (flips to Bank 0 if flip_rb!)
                prop_assert_eq!(m.cpu.sr, 0x0000_0000);
                m.step_instruction(); // ADD #1, R3 fetched in kernel mode, executed in Bank 0 user mode!
                prop_assert_eq!(m.cpu.pc, user_pc, "RTE must jump to SPC after delay slot");
                // Because SR=SSR took effect on RTE, ADD #1, R3 modified Bank 0 R3!
                let expected_b0_r3 = if flip_rb { 0x201 } else { 0x101 };
                prop_assert_eq!(m.cpu.r[3], expected_b0_r3, "RTE delay slot must execute in SSR's register bank");

                // Now execute target_user_op in user mode!
                m.step_instruction();
                if target_user_op == 0x0009 {
                    prop_assert_eq!(m.cpu.pc, user_pc + 2);
                } else {
                    // Privileged SLEEP (0x001B) or STC SR, R0 (0x0002) must trap with EXPEVT=0x180!
                    prop_assert_eq!(m.cpu.pc, vbr_base + 0x100);
                    prop_assert_eq!(m.bus.expevt, 0x180);
                    prop_assert_eq!(m.cpu.spc, user_pc);
                    prop_assert_eq!(m.cpu.ssr, 0x0000_0000);
                }
            }
            CtrlScenario::RteSlotFault => {
                // Verified live on SH7305 silicon: RTE loads SR=SSR (MD=0) immediately, so a
                // privileged op (STC SR, R0) in the RTE delay slot traps as Slot Illegal (0x1A0)!
                m.cpu.spc = 0x0801_0040;
                m.cpu.ssr = 0x0000_0000;
                write_ops_ram(&mut m, code_base, &[0x002B, 0x0002]); // RTE; STC SR, R0
                m.step_instruction(); // RTE
                m.step_instruction(); // STC SR, R0 in user mode -> Slot Illegal (0x1A0)!
                prop_assert_eq!(m.cpu.pc, vbr_base + 0x100);
                prop_assert_eq!(m.bus.expevt, 0x1A0);
                prop_assert_eq!(m.cpu.spc, code_base);
                prop_assert_eq!(m.cpu.ssr, 0x0000_0000);
                // Step one instruction inside exception handler: SR MUST be kernel mode
                m.step_instruction();
                prop_assert_ne!(m.cpu.sr & 0x4000_0000, 0);
            }
            CtrlScenario::TrapaClearsLl { imm } => {
                // MOVLI.L @R2, R0; TRAPA #imm; MOVCO.L R0, @R2 (in handler: check T after MOVCO!)
                m.cpu.r[2] = 0xA801_0200;
                m.bus.write32(0xA801_0200, 0x1234_5678).unwrap();
                write_ops_ram(&mut m, code_base, &[0x0263, 0xC300 | (imm as u16), 0x0009]);
                write_ops_ram(&mut m, vbr_base + 0x100, &[0x0273, 0x0009]); // MOVCO.L R0, @R2 in handler
                m.step_instruction(); // MOVLI.L -> ll_active = true
                prop_assert!(m.cpu.ll_active);
                m.step_instruction(); // TRAPA #imm -> clears ll_active!
                prop_assert!(!m.cpu.ll_active, "TRAPA must clear ll_active");
                prop_assert_eq!(m.bus.expevt, 0x160);
                prop_assert_eq!(m.bus.tra, (imm as u32) << 2);
                prop_assert_eq!(m.cpu.spc, code_base + 4);
                prop_assert_eq!(m.cpu.pc, vbr_base + 0x100);
                m.step_instruction(); // MOVCO.L in handler must fail (T=0)!
                prop_assert!(!m.cpu.t_bit(), "MOVCO.L after TRAPA must fail with T=0");
            }
            CtrlScenario::RepeatLoop { count, body_len } => {
                // Build: LDRS loop_start; LDRE loop_end; SETRC R1; NOP; NOP; <body_len × ADD #1, R2>; NOP
                // Note: SH4AL-DSP SETRC has 2-insn arming delay, so 2 NOPs before loop ensures arming completes.
                let mut ops = Vec::new();
                // 0x8C02 = LDRS @(pc+4 + 2*2) = pc+8 -> wait: let's load RS/RE directly via cpu fields + SETRC!
                // 0x4114 = SETRC R1
                ops.push(0x4114);
                ops.push(0x0009); // arming delay 1
                ops.push(0x0009); // arming delay 2
                let loop_start = code_base + (ops.len() as u32) * 2;
                ops.extend(std::iter::repeat_n(0x7201, body_len)); // ADD #1, R2
                let loop_end = loop_start + ((body_len - 1) as u32) * 2;
                let after_loop = loop_end + 2;
                ops.push(0x0009); // sentinel after loop
                write_ops_ram(&mut m, code_base, &ops);

                // SH4AL-DSP SETRC requires SR.DSP = 1 (verified on SH7305 silicon)
                m.cpu.set_sr(0x4000_1000);
                m.cpu.rs = loop_start;
                m.cpu.re = loop_end;
                m.cpu.r[1] = count as u32;
                m.cpu.r[2] = 0;

                for _ in 0..100 {
                    if m.cpu.pc == after_loop {
                        break;
                    }
                    m.step_instruction();
                }
                prop_assert_eq!(m.cpu.pc, after_loop, "Repeat loop did not terminate at after_loop");
                // count == 0 executes body once (no repeat); count >= 1 executes body `count` times!
                let expected_adds = (count.max(1) as u32) * (body_len as u32);
                prop_assert_eq!(
                    m.cpu.r[2], expected_adds,
                    "Repeat loop count mismatch (count={}, body_len={})",
                    count, body_len
                );
                prop_assert_eq!(m.cpu.sr & 0x0FFF_000C, 0, "SR.RC and SR.RF must be 0 after repeat loop finishes");
            }
            CtrlScenario::SleepWakeup { bl, imask, irq_prio } => {
                // Put SLEEP at code_base, NOP at code_base+2
                write_ops_ram(&mut m, code_base, &[0x001B, 0x0009]);
                let sr = 0x4000_0000 | if bl { 0x1000_0000 } else { 0 } | ((imask as u32) << 4);
                m.cpu.set_sr(sr);
                m.step_instruction(); // executes SLEEP
                prop_assert!(m.cpu.sleeping);

                // Configure TMU0 IRQ (0x400) with priority `irq_prio` and raise it
                m.bus.intc.write16(0xA408_0000, (irq_prio as u16) << 12);
                m.bus.intc.write8(0xA408_00D0, 1 << 4); // unmask TMU0
                m.bus.intc.raise(0x400);
                m.cpu.check_interrupt(&mut m.bus);

                if irq_prio > imask {
                    prop_assert!(!m.cpu.sleeping, "Unmasked IRQ above IMASK must wake CPU from SLEEP (even when BL=1)");
                    prop_assert_eq!(m.cpu.pc, vbr_base + 0x600);
                    prop_assert_eq!(m.bus.intevt, 0x400);
                    prop_assert_eq!(m.cpu.spc, code_base + 2);
                } else {
                    prop_assert!(m.cpu.sleeping, "IRQ <= IMASK must NOT wake CPU from SLEEP");
                    prop_assert_eq!(m.cpu.pc, code_base + 2);
                }
            }
            CtrlScenario::BankSwitch { r0_b0, r0_b1, flips } => {
                m.cpu.set_sr(0x4000_0000); // MD=1, RB=0
                m.cpu.r[0] = r0_b0;
                m.cpu.r_bank[0] = r0_b1;
                for want_rb in flips {
                    let sr = 0x4000_0000 | if want_rb { 0x2000_0000 } else { 0 };
                    m.cpu.set_sr(sr);
                    prop_assert_eq!(m.cpu.r[0], if want_rb { r0_b1 } else { r0_b0 });
                    prop_assert_eq!(m.cpu.r_bank[0], if want_rb { r0_b0 } else { r0_b1 });
                }
            }
        }
    }

    #[test]
    fn mbt_savestate_mid_delay_slot_and_repeat_loop(split_step in 1usize..18) {
        // Program exercising: BRA delay slot, MOVLI/MOVCO, SETRC repeat loop, RTE delay slot
        let mut orig = Machine::new();
        let base: u32 = 0xA801_0000;
        let ops: &[u16] = &[
            0x0263, // 0: MOVLI.L @R2, R0  (sets ll_active=true)
            0xA001, // 1: BRA +6 (skips op 3, jumps to op 4)
            0x7301, // 2: ADD #1, R3 (delay slot!)
            0x737F, // 3: ADD #127, R3 (skipped!)
            0x0273, // 4: MOVCO.L R0, @R2 (checks ll_active survived savestate!)
            0x4114, // 5: SETRC R1 (count=3, arms repeat_arm_delay=3)
            0x0009, // 6: NOP (arming 1)
            0x0009, // 7: NOP (arming 2)
            0x7401, // 8: ADD #1, R4 (RS = RE, runs 3 times!)
            0x002B, // 9: RTE (sets pending_rte_sr = SSR!)
            0x7501, // 10: ADD #1, R5 (RTE delay slot!)
            0xAFFE, // 11: BRA -2 (spin cleanly at target of RTE)
            0x0009, // 12: NOP (delay slot of spin)
        ];
        write_ops_ram(&mut orig, base, ops);
        orig.bus.write32(0xA801_0200, 0xCAFE_BABE).unwrap();
        orig.cpu.set_sr(0x7000_10F0); // MD=1, RB=1, BL=1, DSP=1, IMASK=15
        orig.cpu.pc = base;
        orig.cpu.r[1] = 3;
        orig.cpu.r[2] = 0xA801_0200;
        orig.cpu.rs = base + 8 * 2;
        orig.cpu.re = base + 8 * 2;
        orig.cpu.spc = base + 11 * 2;
        orig.cpu.ssr = 0x4000_0000; // flips RB=1->0 and BL=1->0 after RTE delay slot!

        for _ in 0..split_step {
            orig.step_instruction();
        }
        let blob = orig.export_state();
        let mut restored = Machine::new();
        restored.bus.write32(0xA801_0200, 0xCAFE_BABE).unwrap();
        restored.import_state(&blob).unwrap();

        for _ in 0..25 {
            orig.step_instruction();
            restored.step_instruction();
            prop_assert_eq!(orig.cpu.pc, restored.cpu.pc);
            prop_assert_eq!(orig.cpu.sr, restored.cpu.sr);
            prop_assert_eq!(orig.cpu.r, restored.cpu.r);
            prop_assert_eq!(orig.cpu.r_bank, restored.cpu.r_bank);
            prop_assert_eq!(orig.cpu.ll_active, restored.cpu.ll_active);
        }
        // Final sanity assertions that the whole control-flow program produced the exact expected results
        prop_assert_eq!(orig.cpu.r_bank[3], 1, "BRA delay slot should have run exactly once");
        prop_assert_eq!(orig.cpu.r_bank[4], 3, "Repeat loop should have run 3 times");
        // RTE immediately flipped RB 1->0, so ADD #1, R5 in the RTE delay slot updated Bank 0 R5!
        prop_assert_eq!(orig.cpu.r[5], 1, "RTE delay slot should have run in Bank 0 after RB flipped");
    }
}
