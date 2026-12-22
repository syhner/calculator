use proptest::prelude::*;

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
