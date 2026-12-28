//! Property-based and model-based tests covering SH7305 emulator surfaces.

use sh7305::cpu::SR_RF_MASK;

pub(crate) const SR_ALLOWED_MASK: u32 = 0x7FFF_1FF3 | SR_RF_MASK;

mod cpg;
mod cpu_dsp;
mod determinism;
mod icache;
mod rtc;
mod savestate;
