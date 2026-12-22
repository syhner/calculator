//! Differential live-silicon vs emulator fuzzers (ISA and stateful MBT).

pub(crate) mod isa;
pub(crate) mod mbt;

use sh7305::Machine;

use crate::protocol::EXEC_FLAG_UNCACHED;

pub(super) struct Rng(pub(super) u64);

impl Rng {
    pub(super) fn new(seed: u64) -> Self {
        Self(if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        })
    }
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn next_u32(&mut self) -> u32 {
        self.next_u64() as u32
    }
    fn next_usize(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }
    /// Biased 32-bit value generator mixing tricky boundary constants with random values.
    fn next_edge_u32(&mut self) -> u32 {
        const EDGES: &[u32] = &[
            0x0000_0000,
            0x0000_0001,
            0xFFFF_FFFF,
            0x7FFF_FFFF,
            0x8000_0000,
            0x0000_7FFF,
            0x0000_8000,
            0xFFFF_8000,
            0xFFFF_7FFF,
            0x0001_0000,
            0xFFFF_0000,
            0x0000_001F,
            0xFFFF_FFE0,
            0x0000_0020,
            0xFFFF_FFE1,
            0x5555_5555,
            0xAAAA_AAAA,
            0x1234_5678,
            0x8765_4321,
        ];
        if self.next_usize(3) == 0 {
            EDGES[self.next_usize(EDGES.len())]
        } else {
            self.next_u32()
        }
    }
}

pub(super) fn exec_in_emu(flags: u32, out_len: u32, code: &[u8]) -> (Vec<u32>, Option<u32>) {
    let mut m = Machine::new();
    let code_base: u32 = 0x8802_07C8;
    let out_base: u32 = 0x8801_EFC0;
    let scratch_base: u32 = 0x8801_FFC0;
    let sp_init: u32 = 0x8801_E7B8;
    let ret_sentinel: u32 = 0x8800_0000;

    for (i, &b) in code.iter().enumerate() {
        m.bus
            .write8(code_base + i as u32, b)
            .expect("write emu code");
    }
    m.bus.ccr = 0x0000_0105;
    let entry = if (flags & EXEC_FLAG_UNCACHED) != 0 {
        code_base | 0x2000_0000
    } else {
        code_base
    };
    m.cpu.pc = entry;
    m.cpu.pr = ret_sentinel;
    m.cpu.r[4] = out_base;
    m.cpu.r[5] = out_len;
    m.cpu.r[6] = scratch_base;
    m.cpu.r[7] = entry;
    m.cpu.r[15] = sp_init;
    m.cpu.sr = 0x4000_00F0;

    let mut fault = None;
    for _ in 0..5_000_000u64 {
        if m.cpu.pc == ret_sentinel {
            break;
        }
        if m.cpu.last_illegal.is_some() {
            if m.cpu.vbr == 0 {
                fault = Some(0x180);
                break;
            }
            m.cpu.last_illegal = None;
        }
        m.step_instruction();
    }
    let words = (out_len / 4) as usize;
    let mut out = vec![0u32; words];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = m
            .bus
            .read32((out_base | 0x2000_0000) + (i as u32) * 4)
            .unwrap_or(0);
    }
    (out, fault)
}
