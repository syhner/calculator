use proptest::prelude::*;
use sh7305::cpg::{CRYSTAL_HZ, Cpg};

const MAX_CPU_HZ: u32 = 400_000_000;
const MAX_PPHI_HZ: u32 = 200_000_000;

// ============================================================================
// 5. CPG Clock Frequency Bounds & Divider Monotonicity
// ============================================================================

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn prop_cpg_frequency_bounds_kick_autoclear_and_monotone_dividers(
        frqcr in any::<u32>(),
        pllcr in any::<u32>(),
        fllfrq in any::<u32>(),
        ifc_a in 0u32..8,
        ifc_b in 0u32..8,
    ) {
        let mut cpg = Cpg::new();
        cpg.write32(0xA415_0024, pllcr);
        cpg.write32(0xA415_0050, fllfrq);
        cpg.write32(0xA415_0000, frqcr);

        // KICK bit 31 auto-clears, LSTATS always reads 0
        prop_assert_eq!(cpg.read32(0xA415_0000), frqcr & !0x8000_0000);
        prop_assert_eq!(cpg.read32(0xA415_0060), 0);

        let cpu_hz = cpg.cpu_hz();
        let pphi_hz = cpg.pphi_hz();
        prop_assert!((CRYSTAL_HZ as u32..=MAX_CPU_HZ).contains(&cpu_hz));
        prop_assert!((CRYSTAL_HZ as u32..=MAX_PPHI_HZ).contains(&pphi_hz));

        // Larger IFC divider code (0..=7 => /2../256) must yield <= CPU frequency
        let (lo_div, hi_div) = if ifc_a <= ifc_b { (ifc_a, ifc_b) } else { (ifc_b, ifc_a) };
        let base_frqcr = frqcr & !(0xF << 20);
        cpg.write32(0xA415_0000, base_frqcr | (lo_div << 20));
        let fast_hz = cpg.cpu_hz();
        cpg.write32(0xA415_0000, base_frqcr | (hi_div << 20));
        let slow_hz = cpg.cpu_hz();
        prop_assert!(
            fast_hz >= slow_hz,
            "Larger divider {} gave faster clock ({}) than {} ({})",
            hi_div,
            slow_hz,
            lo_div,
            fast_hz
        );
    }
}
