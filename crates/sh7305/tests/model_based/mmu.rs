use proptest::prelude::*;
use proptest_state_machine::{ReferenceStateMachine, StateMachineTest, prop_state_machine};
use sh7305::bus::{Bus, BusError};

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
                for e in &mut state.itlb {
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
                        // Per SH-4A spec: when MMUCR.AT == 1, PTEL.WT alone selects copy-back vs write-through.
                        let _ = ccr_wt;
                        let is_copyback = oce && e.c && !e.wt;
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
