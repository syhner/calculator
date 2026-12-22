use proptest::prelude::*;
use proptest_state_machine::{ReferenceStateMachine, StateMachineTest, prop_state_machine};
use sh7305::bus::{Bus, RAM_SIZE};

// ============================================================================
// 4. I-Cache + O-Cache + Bus Coherence State Machine (Self-Modifying Code)
// ============================================================================

/// Same 4-way aliasing set-0 addresses + 512 KiB mirror + set-1 line used to stress O-Cache.
const ICACHE_TEST_BASES: [u32; 7] = [
    0x0800_0000, // set 0, tag A
    0x0800_2000, // set 0, tag B
    0x0800_4000, // set 0, tag C
    0x0800_6000, // set 0, tag D
    0x0800_8000, // set 0, tag E (forces 4-way eviction)
    0x0808_0000, // 512 KiB mirror of 0x0800_0000 (distinct physical tag!)
    0x0800_0020, // set 1
];

#[derive(Clone, Copy, Debug)]
enum CacheSpace {
    P0,
    P1,
    P2,
}

impl CacheSpace {
    fn vaddr(self, paddr: u32) -> u32 {
        match self {
            CacheSpace::P0 => paddr,
            CacheSpace::P1 => paddr | 0x8000_0000,
            CacheSpace::P2 => paddr | 0xA000_0000,
        }
    }
}

#[derive(Clone, Debug)]
enum IcacheTransition {
    Fetch16 {
        space: CacheSpace,
        base_idx: usize,
        off: u8,
    },
    WriteCode16 {
        space: CacheSpace,
        base_idx: usize,
        off: u8,
        val: u16,
    },
    Ocbwb {
        space: CacheSpace,
        base_idx: usize,
    },
    Ocbp {
        space: CacheSpace,
        base_idx: usize,
    },
    Icbi {
        space: CacheSpace,
        base_idx: usize,
    },
    IcacheAssocInval {
        base_idx: usize,
        keep_valid: bool,
    },
    SetCcr {
        ice: bool,
        ici: bool,
        oce: bool,
        wt: bool,
        oci: bool,
    },
}

#[derive(Clone, Debug, Default)]
struct RefLine {
    valid: bool,
    dirty: bool,
    tag: u32,
    data: [u8; 32],
}

#[derive(Clone, Debug)]
struct IcacheBusRef {
    ram: Vec<u8>,
    icache: [[RefLine; 4]; 2],
    icache_lru: [[usize; 4]; 2],
    ocache: [[RefLine; 4]; 2],
    ocache_lru: [[usize; 4]; 2],
    ice: bool,
    oce: bool,
    wt: bool,
}

impl IcacheBusRef {
    fn new() -> Self {
        Self {
            ram: vec![0; RAM_SIZE],
            icache: Default::default(),
            icache_lru: [[0, 1, 2, 3]; 2],
            ocache: Default::default(),
            ocache_lru: [[0, 1, 2, 3]; 2],
            ice: true,
            oce: true,
            wt: false,
        }
    }

    fn touch_order(ord: &mut [usize; 4], way: usize) {
        if let Some(pos) = ord.iter().position(|&w| w == way) {
            for i in pos..3 {
                ord[i] = ord[i + 1];
            }
            ord[3] = way;
        }
    }

    fn set_idx(paddr: u32) -> usize {
        ((paddr >> 5) & 0xFF) as usize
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

    fn find_way(sets: &[[RefLine; 4]; 2], set: usize, tag: u32) -> Option<usize> {
        sets[set].iter().position(|l| l.valid && l.tag == tag)
    }

    fn alloc_icache(&mut self, paddr: u32) -> usize {
        let set = Self::set_idx(paddr);
        let tag = Self::tag(paddr);
        if let Some(w) = Self::find_way(&self.icache, set, tag) {
            Self::touch_order(&mut self.icache_lru[set], w);
            return w;
        }
        let way = if let Some(empty) = self.icache[set].iter().position(|l| !l.valid) {
            empty
        } else {
            self.icache_lru[set][0]
        };
        let filled = self.fill_line(paddr & !0x1F);
        self.icache[set][way] = RefLine {
            valid: true,
            dirty: false,
            tag,
            data: filled,
        };
        Self::touch_order(&mut self.icache_lru[set], way);
        way
    }

    fn alloc_ocache(&mut self, paddr: u32) -> usize {
        let set = Self::set_idx(paddr);
        let tag = Self::tag(paddr);
        if let Some(w) = Self::find_way(&self.ocache, set, tag) {
            Self::touch_order(&mut self.ocache_lru[set], w);
            return w;
        }
        let way = if let Some(empty) = self.ocache[set].iter().position(|l| !l.valid) {
            empty
        } else {
            self.ocache_lru[set][0]
        };
        if self.ocache[set][way].valid && self.ocache[set][way].dirty {
            let victim_paddr = self.ocache[set][way].tag | ((set as u32) << 5);
            let data = self.ocache[set][way].data;
            self.flush_line(victim_paddr, &data);
        }
        let filled = self.fill_line(paddr & !0x1F);
        self.ocache[set][way] = RefLine {
            valid: true,
            dirty: false,
            tag,
            data: filled,
        };
        Self::touch_order(&mut self.ocache_lru[set], way);
        way
    }

    fn fetch16(&mut self, space: CacheSpace, paddr: u32) -> u16 {
        let cacheable = !matches!(space, CacheSpace::P2);
        if cacheable && self.ice {
            let set = Self::set_idx(paddr);
            let off = (paddr & 0x1F) as usize;
            let way = self.alloc_icache(paddr);
            let d = &self.icache[set][way].data;
            u16::from_be_bytes([d[off], d[off + 1]])
        } else {
            let off = Self::ram_off(paddr);
            u16::from_be_bytes([self.ram[off], self.ram[(off + 1) % RAM_SIZE]])
        }
    }

    fn write16(&mut self, space: CacheSpace, paddr: u32, val: u16) {
        let bytes = val.to_be_bytes();
        let (cacheable, cb) = match space {
            CacheSpace::P0 => (true, !self.wt),
            CacheSpace::P1 => (true, false),
            CacheSpace::P2 => (false, false),
        };
        if cacheable && self.oce {
            if cb {
                let set = Self::set_idx(paddr);
                let off = (paddr & 0x1F) as usize;
                let way = self.alloc_ocache(paddr);
                self.ocache[set][way].data[off..off + 2].copy_from_slice(&bytes);
                self.ocache[set][way].dirty = true;
                return;
            }
            let set = Self::set_idx(paddr);
            let tag = Self::tag(paddr);
            if let Some(way) = Self::find_way(&self.ocache, set, tag) {
                Self::touch_order(&mut self.ocache_lru[set], way);
                let off = (paddr & 0x1F) as usize;
                self.ocache[set][way].data[off..off + 2].copy_from_slice(&bytes);
            }
        }
        let off = Self::ram_off(paddr);
        self.ram[off] = bytes[0];
        self.ram[(off + 1) % RAM_SIZE] = bytes[1];
    }

    fn ocbwb(&mut self, paddr: u32) {
        let set = Self::set_idx(paddr);
        let tag = Self::tag(paddr);
        if let Some(way) = Self::find_way(&self.ocache, set, tag)
            && self.ocache[set][way].dirty
        {
            let line_paddr = tag | ((set as u32) << 5);
            let data = self.ocache[set][way].data;
            self.flush_line(line_paddr, &data);
            self.ocache[set][way].dirty = false;
        }
    }

    fn ocbp(&mut self, paddr: u32) {
        let set = Self::set_idx(paddr);
        let tag = Self::tag(paddr);
        if let Some(way) = Self::find_way(&self.ocache, set, tag) {
            if self.ocache[set][way].dirty {
                let line_paddr = tag | ((set as u32) << 5);
                let data = self.ocache[set][way].data;
                self.flush_line(line_paddr, &data);
            }
            self.ocache[set][way].valid = false;
            self.ocache[set][way].dirty = false;
        }
    }

    fn icbi(&mut self, paddr: u32) {
        let set = Self::set_idx(paddr);
        let tag = Self::tag(paddr);
        if let Some(way) = Self::find_way(&self.icache, set, tag) {
            self.icache[set][way].valid = false;
            self.icache[set][way].dirty = false;
        }
    }

    fn icache_assoc_inval(&mut self, paddr: u32, keep_valid: bool) {
        let set = Self::set_idx(paddr);
        let tag = Self::tag(paddr);
        if let Some(way) = Self::find_way(&self.icache, set, tag)
            && !keep_valid
        {
            self.icache[set][way].valid = false;
            self.icache[set][way].dirty = false;
        }
    }

    fn inval_icache_all(&mut self) {
        for s in &mut self.icache {
            for l in s.iter_mut() {
                l.valid = false;
                l.dirty = false;
            }
        }
        self.icache_lru = [[0, 1, 2, 3]; 2];
    }

    fn inval_ocache_all(&mut self) {
        for s in &mut self.ocache {
            for l in s.iter_mut() {
                l.valid = false;
                l.dirty = false;
            }
        }
        self.ocache_lru = [[0, 1, 2, 3]; 2];
    }
}

fn arb_cache_space() -> impl Strategy<Value = CacheSpace> {
    prop_oneof![
        Just(CacheSpace::P0),
        Just(CacheSpace::P1),
        Just(CacheSpace::P2)
    ]
}

struct IcacheSm;

impl ReferenceStateMachine for IcacheSm {
    type State = IcacheBusRef;
    type Transition = IcacheTransition;

    fn init_state() -> BoxedStrategy<Self::State> {
        Just(IcacheBusRef::new()).boxed()
    }

    fn transitions(_state: &Self::State) -> BoxedStrategy<Self::Transition> {
        let base = 0..ICACHE_TEST_BASES.len();
        let off16 = (0u8..16).prop_map(|x| x * 2);
        prop_oneof![
            5 => (arb_cache_space(), base.clone(), off16.clone())
                .prop_map(|(space, base_idx, off)| IcacheTransition::Fetch16 { space, base_idx, off }),
            5 => (arb_cache_space(), base.clone(), off16, any::<u16>())
                .prop_map(|(space, base_idx, off, val)| IcacheTransition::WriteCode16 { space, base_idx, off, val }),
            2 => (arb_cache_space(), base.clone())
                .prop_map(|(space, base_idx)| IcacheTransition::Ocbwb { space, base_idx }),
            2 => (arb_cache_space(), base.clone())
                .prop_map(|(space, base_idx)| IcacheTransition::Ocbp { space, base_idx }),
            3 => (arb_cache_space(), base.clone())
                .prop_map(|(space, base_idx)| IcacheTransition::Icbi { space, base_idx }),
            2 => (base, any::<bool>())
                .prop_map(|(base_idx, keep_valid)| IcacheTransition::IcacheAssocInval { base_idx, keep_valid }),
            1 => (any::<bool>(), any::<bool>(), any::<bool>(), any::<bool>(), any::<bool>())
                .prop_map(|(ice, ici, oce, wt, oci)| IcacheTransition::SetCcr { ice, ici, oce, wt, oci }),
        ]
        .boxed()
    }

    fn apply(mut state: Self::State, t: &Self::Transition) -> Self::State {
        match *t {
            IcacheTransition::Fetch16 {
                space,
                base_idx,
                off,
            } => {
                let _ = state.fetch16(space, ICACHE_TEST_BASES[base_idx] + off as u32);
            }
            IcacheTransition::WriteCode16 {
                space,
                base_idx,
                off,
                val,
            } => {
                state.write16(space, ICACHE_TEST_BASES[base_idx] + off as u32, val);
            }
            IcacheTransition::Ocbwb { space, base_idx } => {
                if !matches!(space, CacheSpace::P2) {
                    state.ocbwb(ICACHE_TEST_BASES[base_idx]);
                }
            }
            IcacheTransition::Ocbp { space, base_idx } => {
                if !matches!(space, CacheSpace::P2) {
                    state.ocbp(ICACHE_TEST_BASES[base_idx]);
                }
            }
            IcacheTransition::Icbi { space, base_idx } => {
                if !matches!(space, CacheSpace::P2) {
                    state.icbi(ICACHE_TEST_BASES[base_idx]);
                }
            }
            IcacheTransition::IcacheAssocInval {
                base_idx,
                keep_valid,
            } => {
                state.icache_assoc_inval(ICACHE_TEST_BASES[base_idx], keep_valid);
            }
            IcacheTransition::SetCcr {
                ice,
                ici,
                oce,
                wt,
                oci,
            } => {
                if oci {
                    state.inval_ocache_all();
                }
                if ici {
                    state.inval_icache_all();
                }
                state.ice = ice;
                state.oce = oce;
                state.wt = wt;
            }
        }
        state
    }
}

struct IcacheSut {
    bus: Bus,
}

impl StateMachineTest for IcacheSut {
    type SystemUnderTest = Self;
    type Reference = IcacheSm;

    fn init_test(_ref_state: &IcacheBusRef) -> Self {
        let mut bus = Bus::new();
        // Enable both ICE (bit 8) and OCE (bit 0)
        bus.write32(0xFF00_001C, 0x0000_0101).unwrap();
        Self { bus }
    }

    fn apply(mut state: Self, ref_state: &IcacheBusRef, t: IcacheTransition) -> Self {
        match t {
            IcacheTransition::Fetch16 {
                space,
                base_idx,
                off,
            } => {
                let paddr = ICACHE_TEST_BASES[base_idx] + off as u32;
                let got = state.bus.fetch16(space.vaddr(paddr)).unwrap();
                let mut ref_copy = ref_state.clone();
                let exp = ref_copy.fetch16(space, paddr);
                assert_eq!(
                    got, exp,
                    "fetch16 mismatch at {space:?} 0x{paddr:08X}: got 0x{got:04X}, exp 0x{exp:04X}"
                );
            }
            IcacheTransition::WriteCode16 {
                space,
                base_idx,
                off,
                val,
            } => {
                let vaddr = space.vaddr(ICACHE_TEST_BASES[base_idx] + off as u32);
                state.bus.write16(vaddr, val).unwrap();
            }
            IcacheTransition::Ocbwb { space, base_idx } => {
                state
                    .bus
                    .ocbwb(space.vaddr(ICACHE_TEST_BASES[base_idx]))
                    .unwrap();
            }
            IcacheTransition::Ocbp { space, base_idx } => {
                state
                    .bus
                    .ocbp(space.vaddr(ICACHE_TEST_BASES[base_idx]))
                    .unwrap();
            }
            IcacheTransition::Icbi { space, base_idx } => {
                state
                    .bus
                    .icbi(space.vaddr(ICACHE_TEST_BASES[base_idx]))
                    .unwrap();
            }
            IcacheTransition::IcacheAssocInval {
                base_idx,
                keep_valid,
            } => {
                let paddr = ICACHE_TEST_BASES[base_idx];
                let set = (paddr >> 5) & 0xFF;
                let addr = 0xF000_0000 | (set << 5) | 0x08;
                let val = (paddr & 0x1FFF_E000) | if keep_valid { 1 } else { 0 };
                state.bus.write32(addr, val).unwrap();
            }
            IcacheTransition::SetCcr {
                ice,
                ici,
                oce,
                wt,
                oci,
            } => {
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
                if ice {
                    ccr |= 1 << 8;
                }
                if ici {
                    ccr |= 1 << 11;
                }
                state.bus.write32(0xFF00_001C, ccr).unwrap();
            }
        }
        state
    }

    fn check_invariants(state: &Self, ref_state: &IcacheBusRef) {
        // Backing RAM matches on all tracked lines
        for &base in &ICACHE_TEST_BASES {
            let off = IcacheBusRef::ram_off(base);
            assert_eq!(
                &state.bus.ram[off..off + 32],
                &ref_state.ram[off..off + 32],
                "Backing RAM diverged at 0x{base:08X}"
            );
        }
        // Self-modifying-code coherence check on a clone: after O-Cache purge + I-Cache invalidate,
        // fetching via P0 MUST match uncached P2 RAM on every tracked word.
        let mut bus_c = state.bus.clone();
        let mut ref_c = ref_state.clone();
        for &base in &ICACHE_TEST_BASES {
            bus_c.ocbp(base).unwrap();
            bus_c.icbi(base).unwrap();
            ref_c.ocbp(base);
            ref_c.icbi(base);
            for off in (0u32..32).step_by(2) {
                let paddr = base + off;
                let p0 = bus_c.fetch16(paddr).unwrap();
                let p2 = bus_c.fetch16(paddr | 0xA000_0000).unwrap();
                let exp = ref_c.fetch16(CacheSpace::P0, paddr);
                assert_eq!(p0, p2, "Post-sync P0 != P2 at 0x{paddr:08X}");
                assert_eq!(p0, exp, "Post-sync P0 != ref at 0x{paddr:08X}");
            }
        }
    }
}

prop_state_machine! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn mbt_icache_bus_coherence(sequential 1..40 => IcacheSut);
}
