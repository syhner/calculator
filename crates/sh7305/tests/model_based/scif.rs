use proptest::prelude::*;
use proptest_state_machine::{ReferenceStateMachine, StateMachineTest, prop_state_machine};
use sh7305::scif::Scif;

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
