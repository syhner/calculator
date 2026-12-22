use proptest::prelude::*;
use proptest_state_machine::{ReferenceStateMachine, StateMachineTest, prop_state_machine};
use sh7305::bus::Bus;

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
            FlashTransition::BypassExit => {
                state.mode = RefFlashMode::ReadArray;
            }
            FlashTransition::ResetF0 => {
                // Per S29GL032N datasheet: standalone 0xF0 stays in UnlockBypass read mode
                if state.mode != RefFlashMode::UnlockBypass {
                    state.mode = RefFlashMode::ReadArray;
                }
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
