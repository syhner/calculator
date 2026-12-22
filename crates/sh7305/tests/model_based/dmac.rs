use proptest::prelude::*;
use proptest_state_machine::{ReferenceStateMachine, StateMachineTest, prop_state_machine};
use sh7305::bus::Bus;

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
        if (prev & 2) == 0 {
            val &= !2;
        } else if (val & 2) == 0 {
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
        self.irq_pending[ch] = te && ie;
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
                    if (state.dmaor & 4) == 0 {
                        v &= !4;
                    } else if (v & 4) == 0 {
                        if state.ae_read {
                            state.ae_read = false;
                        } else {
                            v |= 4;
                        }
                    }
                    if (state.dmaor & 2) == 0 {
                        v &= !2;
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
