use proptest::prelude::*;
use sh7305::Machine;
use sh7305::dsp::Dsp;

use crate::SR_ALLOWED_MASK;

// ============================================================================
// 2. Savestate Corruption, Atomicity, and Post-Import Safety
// ============================================================================

#[derive(Clone, Debug)]
enum BlobMutation {
    Truncate(usize),
    Append(Vec<u8>),
    /// Offsets relative to start (`from_end = false`) or end (`from_end = true`) so mutations
    /// concentrate on structured header/CPU/MMU/peripheral fields rather than bulk RAM.
    FlipBytes(Vec<(bool, usize, u8)>),
    OverwriteSlice {
        from_end: bool,
        offset: usize,
        bytes: Vec<u8>,
    },
    ArbitraryRaw(Vec<u8>),
    ValidHeaderPlusJunk(Vec<u8>),
}

fn arb_blob_mutation() -> impl Strategy<Value = BlobMutation> {
    prop_oneof![
        3 => (0usize..620_000).prop_map(BlobMutation::Truncate),
        2 => prop::collection::vec(any::<u8>(), 1..32).prop_map(BlobMutation::Append),
        // Focus flips on header+CPU/DSP (first 512 bytes) and MMU+peripherals (last 6 KiB)
        5 => prop::collection::vec(
            (
                any::<bool>(),
                prop_oneof![
                    4 => 0usize..512,
                    4 => 0usize..6144,
                    1 => 0usize..620_000,
                ],
                any::<u8>(),
            ),
            1..16
        ).prop_map(BlobMutation::FlipBytes),
        3 => (
            any::<bool>(),
            prop_oneof![0usize..512, 0usize..6144],
            prop::collection::vec(any::<u8>(), 1..16)
        ).prop_map(|(from_end, offset, bytes)| BlobMutation::OverwriteSlice { from_end, offset, bytes }),
        2 => prop::collection::vec(any::<u8>(), 0..256).prop_map(BlobMutation::ArbitraryRaw),
        2 => prop::collection::vec(any::<u8>(), 0..256).prop_map(BlobMutation::ValidHeaderPlusJunk),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn prop_savestate_corruption_atomic_and_safe_to_step(mutation in arb_blob_mutation()) {
        // Build a realistic baseline savestate from a running machine
        let mut src = Machine::new();
        src.load_test_rom();
        src.step_cycles(1024);
        let valid_blob = src.export_state();

        let mutated = match mutation {
            BlobMutation::Truncate(n) => valid_blob[..n.min(valid_blob.len())].to_vec(),
            BlobMutation::Append(extra) => {
                let mut b = valid_blob.clone();
                b.extend_from_slice(&extra);
                b
            }
            BlobMutation::FlipBytes(flips) => {
                let mut b = valid_blob.clone();
                let len = b.len();
                for (from_end, off, xor) in flips {
                    let idx = if from_end {
                        len - 1 - (off % len)
                    } else {
                        off % len
                    };
                    b[idx] ^= xor;
                }
                b
            }
            BlobMutation::OverwriteSlice {
                from_end,
                offset,
                bytes,
            } => {
                let mut b = valid_blob.clone();
                let len = b.len();
                let start = if from_end {
                    len.saturating_sub(1 + (offset % len))
                } else {
                    offset % len
                };
                for (i, byte) in bytes.into_iter().enumerate() {
                    if start + i < len {
                        b[start + i] = byte;
                    }
                }
                b
            }
            BlobMutation::ArbitraryRaw(raw) => raw,
            BlobMutation::ValidHeaderPlusJunk(junk) => {
                let mut b = Vec::with_capacity(12 + junk.len());
                b.extend_from_slice(&valid_blob[..12]); // valid MAGIC + VERSION
                b.extend_from_slice(&junk);
                b
            }
        };

        let mut dst = Machine::new();
        dst.load_test_rom();
        dst.step_cycles(256);
        let before_blob = dst.export_state();

        match dst.import_state(&mutated) {
            Err(_) => {
                // Atomicity invariant: failed import MUST leave dst completely untouched
                let after_blob = dst.export_state();
                prop_assert_eq!(after_blob, before_blob, "Failed import_state mutated target machine");
            }
            Ok(()) => {
                // Canonical round-trip invariant: any accepted savestate must re-export identically
                prop_assert_eq!(
                    dst.export_state(),
                    mutated,
                    "Accepted savestate must round-trip canonically"
                );
                // Post-import safety invariant: any accepted savestate must step, render, and re-export without panicking
                let _ = dst.cpu_hz();
                let mut fb = [0u8; 1024];
                dst.copy_framebuffer(&mut fb);
                dst.step_cycles(64);
                dst.copy_framebuffer(&mut fb);
                let re_exported = dst.export_state();
                prop_assert!(re_exported.len() >= 12);
                prop_assert_eq!(dst.cpu.sr & !SR_ALLOWED_MASK, 0);
                prop_assert_eq!(dst.cpu.dsp.a0, Dsp::sext40(dst.cpu.dsp.a0));
                prop_assert_eq!(dst.cpu.dsp.a1, Dsp::sext40(dst.cpu.dsp.a1));
            }
        }
    }

    #[test]
    fn prop_hle_savestate_corruption_atomic_and_safe_to_step(mutation in arb_blob_mutation()) {
        use sh7305::asm::Asm;
        use sh7305::debug::CASIO_SYSCALL_DISPATCH;
        use sh7305::hle::{G1A_ENTRY_VADDR, pack_minimal_g1a};

        let mut a = Asm::new_auto_flush();
        a.sts_l_pr_push(15);
        a.mov_imm(4, 32);
        a.mov_l_lit(2, CASIO_SYSCALL_DISPATCH);
        a.mov_l_lit(0, 0x0ACD); // malloc(32)
        a.jsr(2);
        a.nop();
        a.mov_l_lit(4, 0x0810_0100);
        a.mov_l_lit(2, CASIO_SYSCALL_DISPATCH);
        a.mov_l_lit(0, 0x090F); // GetKey
        a.jsr(2);
        a.nop();
        a.lds_l_pr_pop(15);
        a.rts();
        a.nop();
        let g1a = pack_minimal_g1a(b"@HLEPROP", &a.finish(G1A_ENTRY_VADDR));

        let mut src = Machine::new();
        src.load_g1a(&g1a).unwrap();
        src.step_cycles(4096);
        let valid_blob = src.export_state();

        let mutated = match mutation {
            BlobMutation::Truncate(n) => valid_blob[..n.min(valid_blob.len())].to_vec(),
            BlobMutation::Append(extra) => {
                let mut b = valid_blob.clone();
                b.extend_from_slice(&extra);
                b
            }
            BlobMutation::FlipBytes(flips) => {
                let mut b = valid_blob.clone();
                let len = b.len();
                for (from_end, off, xor) in flips {
                    let idx = if from_end {
                        len - 1 - (off % len)
                    } else {
                        off % len
                    };
                    b[idx] ^= xor;
                }
                b
            }
            BlobMutation::OverwriteSlice {
                from_end,
                offset,
                bytes,
            } => {
                let mut b = valid_blob.clone();
                let len = b.len();
                let start = if from_end {
                    len.saturating_sub(1 + (offset % len))
                } else {
                    offset % len
                };
                for (i, byte) in bytes.into_iter().enumerate() {
                    if start + i < len {
                        b[start + i] = byte;
                    }
                }
                b
            }
            BlobMutation::ArbitraryRaw(raw) => raw,
            BlobMutation::ValidHeaderPlusJunk(junk) => {
                let mut b = Vec::with_capacity(12 + junk.len());
                b.extend_from_slice(&valid_blob[..12]);
                b.extend_from_slice(&junk);
                b
            }
        };

        let mut dst = Machine::new();
        dst.load_g1a(&g1a).unwrap();
        dst.step_cycles(128);
        let before_blob = dst.export_state();

        match dst.import_state(&mutated) {
            Err(_) => {
                prop_assert_eq!(
                    dst.export_state(),
                    before_blob,
                    "Failed HLE import_state mutated target machine"
                );
            }
            Ok(()) => {
                prop_assert_eq!(
                    dst.export_state(),
                    mutated,
                    "Accepted HLE savestate must round-trip canonically"
                );
                let _ = dst.cpu_hz();
                let mut fb = [0u8; 1024];
                dst.copy_framebuffer(&mut fb);
                dst.set_key(1, 2, true);
                dst.step_cycles(64);
                dst.copy_framebuffer(&mut fb);
                let re_exported = dst.export_state();
                prop_assert!(re_exported.len() >= 12);
                prop_assert_eq!(dst.cpu.sr & !SR_ALLOWED_MASK, 0);
                prop_assert_eq!(dst.cpu.dsp.a0, Dsp::sext40(dst.cpu.dsp.a0));
                prop_assert_eq!(dst.cpu.dsp.a1, Dsp::sext40(dst.cpu.dsp.a1));
            }
        }
    }
}
