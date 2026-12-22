use proptest::prelude::*;
use proptest_state_machine::{ReferenceStateMachine, StateMachineTest, prop_state_machine};
use sh7305::bus::{Bus, RAM_SIZE};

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
    lru: [[usize; 4]; 2],
    oce: bool,
    wt: bool,
}

impl CacheBusRef {
    fn new() -> Self {
        Self {
            ram: vec![0; RAM_SIZE],
            sets: Default::default(),
            lru: [[0, 1, 2, 3]; 2],
            oce: true,
            wt: false,
        }
    }

    fn touch_lru(&mut self, set: usize, way: usize) {
        let ord = &mut self.lru[set];
        if let Some(pos) = ord.iter().position(|&w| w == way) {
            for i in pos..3 {
                ord[i] = ord[i + 1];
            }
            ord[3] = way;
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
            self.touch_lru(set, w);
            return w;
        }
        let way = if let Some(empty) = self.sets[set].iter().position(|l| !l.valid) {
            empty
        } else {
            self.lru[set][0]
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
        self.touch_lru(set, way);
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
                self.touch_lru(set, way);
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
        self.lru = [[0, 1, 2, 3]; 2];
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
