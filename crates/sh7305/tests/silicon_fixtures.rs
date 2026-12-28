//! Hardware-verified SH7305 silicon regression fixtures.
//!
//! Each suite in `fixtures/silicon_probes.sh73fix` contains clean-room assembled
//! SH-4A / SH4AL-DSP probe code paired with the exact `u32` result words
//! (or fault `EXPEVT`) captured twice in a row from a real Casio fx-9860GII
//! (SH7305, `PVR=0x10300B00`) via `calc_rpc capture-fixtures`.
//!
//! Contains zero proprietary ROM bytes and runs on every `cargo test`.

use sh7305::Machine;

const FIXTURE_BLOB: &[u8] = include_bytes!("fixtures/silicon_probes.sh73fix");
const FIXTURE_MAGIC: &[u8; 8] = b"SH73FIX1";
const EXEC_FLAG_UNCACHED: u32 = 1 << 0;

struct SiliconSuite<'a> {
    name: &'a str,
    flags: u32,
    expected_fault: u32,
    code: &'a [u8],
    fields: Vec<(&'a str, u32)>,
}

struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn read_bytes(&mut self, n: usize) -> &'a [u8] {
        let end = self.pos + n;
        assert!(end <= self.buf.len(), "truncated silicon fixture blob");
        let slice = &self.buf[self.pos..end];
        self.pos = end;
        slice
    }

    fn read_u32(&mut self) -> u32 {
        u32::from_be_bytes(self.read_bytes(4).try_into().unwrap())
    }

    fn read_str(&mut self) -> &'a str {
        let len = self.read_u32() as usize;
        std::str::from_utf8(self.read_bytes(len)).expect("UTF-8 fixture string")
    }
}

fn parse_fixtures(blob: &[u8]) -> (u32, Vec<SiliconSuite<'_>>) {
    let mut cur = Cursor::new(blob);
    assert_eq!(cur.read_bytes(8), FIXTURE_MAGIC, "bad fixture magic");
    let pvr = cur.read_u32();
    let suite_count = cur.read_u32() as usize;
    let mut suites = Vec::with_capacity(suite_count);

    for _ in 0..suite_count {
        let name = cur.read_str();
        let flags = cur.read_u32();
        let expected_fault = cur.read_u32();
        let code_len = cur.read_u32() as usize;
        let code = cur.read_bytes(code_len);
        let field_count = cur.read_u32() as usize;
        let mut fields = Vec::with_capacity(field_count);
        for _ in 0..field_count {
            let fname = cur.read_str();
            let expected = cur.read_u32();
            fields.push((fname, expected));
        }
        suites.push(SiliconSuite {
            name,
            flags,
            expected_fault,
            code,
            fields,
        });
    }

    assert_eq!(
        cur.pos,
        blob.len(),
        "trailing bytes in silicon fixture blob"
    );
    (pvr, suites)
}

fn run_suite(suite: &SiliconSuite<'_>) -> (u32, Vec<u32>) {
    let mut m = Machine::new();
    let code_base: u32 = 0x8802_07C8;
    let out_base: u32 = 0x8801_EFC0;
    let scratch_base: u32 = 0x8801_FFC0;
    let sp_init: u32 = 0x8801_E7B8;
    let ret_sentinel: u32 = 0x8800_0000;
    let out_len = (suite.fields.len() * 4) as u32;

    for (i, &b) in suite.code.iter().enumerate() {
        m.bus
            .write8(code_base + i as u32, b)
            .expect("write probe code");
    }

    // Match the non-destructive post-boot register latches present when @RPC runs.
    let _ = m.bus.write16(0xA44C_0004, 0xC000);
    let _ = m.bus.write8(0xA44C_0006, 0x20);
    let _ = m.bus.write8(0xA44C_0020, 0x04);
    m.bus.ccr = 0x0000_0105;
    let _ = m.bus.write32(0xA415_0030, 0x002A_3086);
    let _ = m.bus.write32(0xA415_0038, 0xF7EF_FF8F);

    let entry = if (suite.flags & EXEC_FLAG_UNCACHED) != 0 {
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

    let mut fault: u32 = 0;
    let mut returned = false;
    for _ in 0..5_000_000u64 {
        if m.cpu.pc == ret_sentinel {
            returned = true;
            break;
        }
        if m.cpu.last_illegal.is_some() {
            if m.cpu.vbr == 0 {
                fault = 0x180;
                break;
            }
            m.cpu.last_illegal = None;
        }
        m.step_instruction();
    }
    assert!(
        returned || fault != 0,
        "Silicon probe '{}' did not return (PC=0x{:08X}, SR=0x{:08X}, VBR=0x{:08X})",
        suite.name,
        m.cpu.pc,
        m.cpu.sr,
        m.cpu.vbr
    );

    let mut out = vec![0u32; suite.fields.len()];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = m.bus.read32(out_base + (i as u32) * 4).unwrap_or(0);
    }
    (fault, out)
}

#[test]
fn real_sh7305_silicon_probe_fixtures_match_bit_for_bit() {
    let (pvr, suites) = parse_fixtures(FIXTURE_BLOB);
    assert_eq!(pvr, 0x1030_0B00, "expected SH7305 silicon PVR");
    assert!(suites.len() >= 25, "expected full silicon probe suite set");

    let mut total_checks = 0usize;
    let mut failures = Vec::new();

    for suite in &suites {
        let (fault, actual) = run_suite(suite);
        if fault != suite.expected_fault {
            failures.push(format!(
                "{}: fault mismatch: actual=0x{fault:X}, silicon=0x{:X}",
                suite.name, suite.expected_fault
            ));
            continue;
        }
        if suite.expected_fault != 0 {
            total_checks += 1;
            continue;
        }
        for (i, &(fname, expected)) in suite.fields.iter().enumerate() {
            total_checks += 1;
            if actual[i] != expected {
                failures.push(format!(
                    "{}[{i}] {fname}: actual=0x{:08X} != silicon=0x{expected:08X}",
                    suite.name, actual[i]
                ));
            }
        }
    }

    assert!(
        total_checks >= 1900,
        "expected >=1900 real-silicon checks, ran {total_checks}"
    );
    assert!(
        failures.is_empty(),
        "Real-silicon parity regressions ({} of {total_checks} failed):\n{}",
        failures.len(),
        failures.join("\n")
    );
}
