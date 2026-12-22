use proptest::prelude::*;
use proptest_state_machine::{ReferenceStateMachine, StateMachineTest, prop_state_machine};
use sh7305::intc::Intc;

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
