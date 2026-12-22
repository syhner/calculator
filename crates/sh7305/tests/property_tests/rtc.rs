use proptest::prelude::*;
use sh7305::rtc::Rtc;

// ============================================================================
// 3. RTC Civil Calendar Oracle, BCD Round-Trips, ADJ, and Alarm Semantics
// ============================================================================

/// Howard Hinnant's proleptic Gregorian days-from-civil algorithm (independent oracle).
fn days_from_civil(y: i64, m: u8, d: u8) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = m as u64;
    let d = d as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// Howard Hinnant's civil-from-days inverse algorithm.
fn civil_from_days(z: i64) -> (u16, u8, u8) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y as u16, m as u8, d as u8)
}

type RtcDateTime = (u16, u8, u8, u8, u8, u8, u8);

fn oracle_add_seconds(
    (year, month, day, weekday, hour, min, sec): RtcDateTime,
    delta_secs: u64,
) -> RtcDateTime {
    let total_sec = (hour as u64) * 3600 + (min as u64) * 60 + (sec as u64) + delta_secs;
    let add_days = (total_sec / 86_400) as i64;
    let rem = total_sec % 86_400;
    let new_hour = (rem / 3600) as u8;
    let new_min = ((rem % 3600) / 60) as u8;
    let new_sec = (rem % 60) as u8;
    let new_wd = ((weekday as u64 + add_days as u64) % 7) as u8;
    let (ny, nm, nd) = civil_from_days(days_from_civil(year as i64, month, day) + add_days);
    (ny, nm, nd, new_wd, new_hour, new_min, new_sec)
}

fn oracle_days_in_month(year: u16, month: u8) -> u8 {
    let start = days_from_civil(year as i64, month, 1);
    let (ny, nm) = if month == 12 {
        (year as i64 + 1, 1)
    } else {
        (year as i64, month + 1)
    };
    (days_from_civil(ny, nm, 1) - start) as u8
}

fn arb_rtc_start() -> impl Strategy<Value = RtcDateTime> {
    let year = prop_oneof![
        // Bias toward leap-year & century edge cases alongside arbitrary years
        3 => prop_oneof![Just(1900u16), Just(1999), Just(2000), Just(2024), Just(2025), Just(2100), Just(2400), Just(9998)],
        3 => 1900u16..=9998,
    ];
    let month = prop_oneof![
        2 => prop_oneof![Just(2u8), Just(4), Just(12)],
        3 => 1u8..=12,
    ];
    (year, month).prop_flat_map(|(y, m)| {
        let dim = oracle_days_in_month(y, m);
        let day = prop_oneof![
            2 => Just(dim),
            1 => Just(dim.saturating_sub(1).max(1)),
            2 => 1u8..=dim,
        ];
        let hour = prop_oneof![2 => Just(23u8), 2 => 0u8..24];
        let min = prop_oneof![2 => Just(59u8), 2 => 0u8..60];
        let sec = prop_oneof![2 => Just(59u8), 2 => 0u8..60];
        (Just(y), Just(m), day, 0u8..7, hour, min, sec)
    })
}

fn to_bcd_u8(v: u8) -> u8 {
    ((v / 10) << 4) | (v % 10)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn prop_rtc_calendar_matches_civil_oracle(
        (year, month, day, weekday, hour, min, sec) in arb_rtc_start(),
        delta_secs in prop_oneof![
            4 => 1u64..=120,
            2 => 121u64..=900,
            1 => 3595u64..=3665, // crosses an hour boundary
        ],
    ) {
        let mut rtc = Rtc::new();
        rtc.set_datetime(year, month, day, weekday, hour, min, sec);

        // Use cpu_hz = 256 so 1 cycle = 1/256 s (256 cycles = 1 exact second) and ticking
        // large deltas stays fast while exercising the exact 256 Hz divider & advance_second().
        let mut rem = delta_secs;
        while rem > 0 {
            let chunk_secs = rem.min(100_000);
            rtc.tick((chunk_secs * 256) as u32, 256);
            rem -= chunk_secs;
        }

        let (ey, em, ed, ewd, eh, emin, esec) =
            oracle_add_seconds((year, month, day, weekday, hour, min, sec), delta_secs);
        prop_assert_eq!(
            (rtc.year, rtc.month, rtc.day, rtc.weekday, rtc.hour, rtc.min, rtc.sec),
            (ey, em, ed, ewd, eh, emin, esec),
            "RTC diverged from civil calendar oracle after +{}s",
            delta_secs
        );
        // Verify BCD MMIO readback matches
        prop_assert_eq!(rtc.read8(0x02), to_bcd_u8(esec));
        prop_assert_eq!(rtc.read8(0x04), to_bcd_u8(emin));
        prop_assert_eq!(rtc.read8(0x06), to_bcd_u8(eh));
        prop_assert_eq!(rtc.read8(0x08), ewd);
        prop_assert_eq!(rtc.read8(0x0A), to_bcd_u8(ed));
        prop_assert_eq!(rtc.read8(0x0C), to_bcd_u8(em));
        let exp_yr_bcd = ((to_bcd_u8((ey / 100) as u8) as u16) << 8) | (to_bcd_u8((ey % 100) as u8) as u16);
        prop_assert_eq!(rtc.read16(0x0E), exp_yr_bcd);
    }

    #[test]
    fn prop_rtc_bcd_write_read_roundtrip(
        (year, month, day, weekday, hour, min, sec) in arb_rtc_start(),
    ) {
        let mut rtc = Rtc::new();
        let yr_bcd = ((to_bcd_u8((year / 100) as u8) as u16) << 8) | (to_bcd_u8((year % 100) as u8) as u16);
        rtc.write16(0x0E, yr_bcd);
        rtc.write8(0x0C, to_bcd_u8(month));
        rtc.write8(0x0A, to_bcd_u8(day));
        rtc.write8(0x08, weekday);
        rtc.write8(0x06, to_bcd_u8(hour));
        rtc.write8(0x04, to_bcd_u8(min));
        rtc.write8(0x02, to_bcd_u8(sec));

        prop_assert_eq!(
            (rtc.year, rtc.month, rtc.day, rtc.weekday, rtc.hour, rtc.min, rtc.sec),
            (year, month, day, weekday, hour, min, sec)
        );
    }

    #[test]
    fn prop_rtc_adj_rounds_to_nearest_minute(
        (year, month, day, weekday, hour, min, sec) in arb_rtc_start(),
        sub_ticks in 0u32..255,
    ) {
        let mut rtc = Rtc::new();
        rtc.set_datetime(year, month, day, weekday, hour, min, sec);
        rtc.tick(sub_ticks, 256); // advance sub-second divider without rolling second

        // Trigger ADJ (bit 2) while keeping START=1
        rtc.write8(0x1E, 0x05);
        prop_assert_eq!(rtc.rcr2 & 0x04, 0, "ADJ bit must auto-clear");
        prop_assert_eq!((rtc.sub256, rtc.r64cnt, rtc.cycle_acc), (0, 0, 0));

        let expected = if sec >= 30 {
            oracle_add_seconds((year, month, day, weekday, hour, min, sec), (60 - sec) as u64)
        } else {
            (year, month, day, weekday, hour, min, 0)
        };
        prop_assert_eq!(
            (rtc.year, rtc.month, rtc.day, rtc.weekday, rtc.hour, rtc.min, rtc.sec),
            expected
        );
    }

    #[test]
    fn prop_rtc_alarm_matches_iff_all_enabled_fields_match(
        (year, month, day, weekday, hour, min, sec) in arb_rtc_start(),
        enables in prop::array::uniform6(any::<bool>()),
        mismatches in prop::array::uniform6(any::<bool>()),
        aie in any::<bool>(),
    ) {
        let mut rtc = Rtc::new();
        rtc.set_datetime(year, month, day, weekday, hour, min, sec);

        // Compute the exact post-1-second state so we can program matching or intentionally mismatched alarm fields
        let (_ny, nm, nd, nwd, nh, nmin, nsec) =
            oracle_add_seconds((year, month, day, weekday, hour, min, sec), 1);

        let target_vals = [
            to_bcd_u8(nsec),
            to_bcd_u8(nmin),
            to_bcd_u8(nh),
            nwd,
            to_bcd_u8(nd),
            to_bcd_u8(nm),
        ];
        let offsets = [0x10u32, 0x12, 0x14, 0x16, 0x18, 0x1A];

        let mut any_enabled = false;
        let mut all_matched = true;
        for i in 0..6 {
            let val = if mismatches[i] {
                (target_vals[i] ^ 0x01) & 0x7F
            } else {
                target_vals[i] & 0x7F
            };
            let reg = if enables[i] {
                any_enabled = true;
                if val != target_vals[i] {
                    all_matched = false;
                }
                0x80 | val
            } else {
                val
            };
            rtc.write8(offsets[i], reg);
        }

        // Clear CF/AF and configure AIE
        rtc.write8(0x1C, if aie { 0x08 } else { 0x00 });
        rtc.tick(256, 256); // +1 second

        let expect_af = any_enabled && all_matched;
        prop_assert_eq!((rtc.read8(0x1C) & 0x01) != 0, expect_af);
        prop_assert_eq!(rtc.is_alarm_irq_pending(), expect_af && aie);
        prop_assert_ne!(rtc.read8(0x1C) & 0x80, 0, "CF must set on 1-second rollover");

        // Writing 1 to AF/CF must NOT clear them; writing 0 MUST clear them
        rtc.write8(0x1C, 0x81 | if aie { 0x08 } else { 0 });
        prop_assert_eq!((rtc.read8(0x1C) & 0x01) != 0, expect_af);
        prop_assert_ne!(rtc.read8(0x1C) & 0x80, 0);

        rtc.write8(0x1C, if aie { 0x08 } else { 0 });
        prop_assert_eq!(rtc.read8(0x1C) & 0x81, 0);
        prop_assert!(!rtc.is_alarm_irq_pending());
    }
}
