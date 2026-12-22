//! SH7305 Hardware BCD Calculation Unit (`0xA4CB_0010..0xA4CB_001F`).
//!
//! Used by Casio OS math routines for 8-digit packed BCD addition/subtraction
//! with carry/borrow chaining:
//! - `0xA4CB_0010` (`FASCR`, 16-bit): control/trigger register
//!   - bit 0: `1` = BCD add (`A + B + cin`), `0` = BCD subtract (`A - B - cin`)
//!   - bit 1: `1` = chain carry/borrow from previous operation
//!   - bit 2: `1` = force initial carry/borrow-in = 1
//! - `0xA4CB_0014` (`FASSRA`, 32-bit): 8-digit packed BCD operand A
//! - `0xA4CB_0018` (`FASSRB`, 32-bit): 8-digit packed BCD operand B
//! - `0xA4CB_001C` (`FASDR`, 32-bit): 8-digit packed BCD result

#[derive(Clone, Default)]
pub struct Bcd {
    pub(crate) fascr: u16,
    pub(crate) fassra: u32,
    pub(crate) fassrb: u32,
    pub(crate) fasdr: u32,
    pub(crate) carry: i32,
}

impl Bcd {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn read16(&self, addr: u32) -> u16 {
        match addr {
            0xA4CB_0010 => self.fascr,
            _ => 0,
        }
    }

    pub fn read32(&self, addr: u32) -> u32 {
        match addr {
            0xA4CB_0014 => self.fassra,
            0xA4CB_0018 => self.fassrb,
            0xA4CB_001C => self.fasdr,
            _ => 0,
        }
    }

    pub fn write16(&mut self, addr: u32, value: u16) {
        if addr == 0xA4CB_0010 {
            self.execute(value);
        }
    }

    pub fn write32(&mut self, addr: u32, value: u32) {
        match addr {
            0xA4CB_0014 => self.fassra = value,
            0xA4CB_0018 => self.fassrb = value,
            0xA4CB_001C => self.fasdr = value,
            _ => {}
        }
    }

    fn execute(&mut self, cmd: u16) {
        let is_add = (cmd & 0x01) != 0;
        let chain = (cmd & 0x02) != 0;
        let force_c = (cmd & 0x04) != 0;
        // Verified on real SH7305 silicon: force_c (bit 2) ORs with chained carry/borrow (bit 1).
        let mut c = if (chain && self.carry != 0) || force_c {
            1
        } else {
            0
        };

        let mut res = 0u32;
        for i in 0..8 {
            let shift = i * 4;
            let da = ((self.fassra >> shift) & 0xF) as i32;
            let db = ((self.fassrb >> shift) & 0xF) as i32;
            let digit = if is_add {
                let sum = da + db + c;
                if sum >= 10 {
                    c = 1;
                    sum - 10
                } else {
                    c = 0;
                    sum
                }
            } else {
                // Verified exhaustively (all 512 nibble pairs × borrow-in) on physical SH7305 silicon:
                // 4-bit binary subtraction corrects with -6 (mod 16) and borrow=1 whenever diff < 0 OR diff >= 10
                // (e.g., invalid BCD nibble 0xF - 0x1 = 0xE -> 0x8 with borrow=1).
                let diff = da - db - c;
                if !(0..10).contains(&diff) {
                    c = 1;
                    (diff - 6) & 0xF
                } else {
                    c = 0;
                    diff
                }
            };
            res |= ((digit as u32) & 0xF) << shift;
        }
        self.fasdr = res;
        self.carry = c;
        // Verified on real SH7305 silicon: FASCR bit 12 (0x1000) reflects carry/borrow-out.
        self.fascr = (cmd & 0x0FFF) | if c != 0 { 0x1000 } else { 0 };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bcd_add_and_sub_with_carry_chain() {
        let mut bcd = Bcd::new();
        // 0x9999_9999 + 0x0000_0001 = 0x0000_0000 with carry=1 (FASCR bit 12 = 0x1000)
        bcd.write32(0xA4CB_0014, 0x9999_9999);
        bcd.write32(0xA4CB_0018, 0x0000_0001);
        bcd.write16(0xA4CB_0010, 1); // add, no carry-in
        assert_eq!(bcd.read32(0xA4CB_001C), 0x0000_0000);
        assert_eq!(bcd.read16(0xA4CB_0010), 0x1001);

        // Chained high word: 0x0000_0001 + 0x0000_0002 + carry(1) = 0x0000_0004 (carry-out=0)
        bcd.write32(0xA4CB_0014, 0x0000_0001);
        bcd.write32(0xA4CB_0018, 0x0000_0002);
        bcd.write16(0xA4CB_0010, 3); // add with carry
        assert_eq!(bcd.read32(0xA4CB_001C), 0x0000_0004);
        assert_eq!(bcd.read16(0xA4CB_0010), 0x0003);

        // Forced borrow-in: 0x1000 - 0x0999 - 1 = 0x0000
        bcd.write32(0xA4CB_0014, 0x0000_1000);
        bcd.write32(0xA4CB_0018, 0x0000_0999);
        bcd.write16(0xA4CB_0010, 4); // sub with borrow-in=1
        assert_eq!(bcd.read32(0xA4CB_001C), 0x0000_0000);

        // Both chain (bit 1) + force_c (bit 2) OR together (verified on SH7305 silicon)
        bcd.write32(0xA4CB_0014, 0x0000_0005);
        bcd.write32(0xA4CB_0018, 0x0000_0001);
        bcd.write16(0xA4CB_0010, 6); // sub with chain(0) | force(1) -> 5 - 1 - 1 = 3
        assert_eq!(bcd.read32(0xA4CB_001C), 0x0000_0003);
        bcd.write16(0xA4CB_0010, 7); // add with chain(0) | force(1) -> 5 + 1 + 1 = 7
        assert_eq!(bcd.read32(0xA4CB_001C), 0x0000_0007);
    }

    #[test]
    fn bcd_exhaustive_1024_nibble_cases_match_live_sh7305_silicon() {
        // Exact rolling hashes measured on physical fx-9860GII SH7305 silicon (`probe deep-parity2`)
        // across all 16 x 16 valid+invalid nibbles x carry-in {0, 1} for both sub and add.
        let mut bcd = Bcd::new();
        for &(is_add, expected_hash) in &[(0u16, 0x0FBE_FCAE_u32), (1u16, 0x1AF8_F8D4_u32)] {
            let mut h = 0x811C_9DC5_u32;
            for da in 0u32..16 {
                bcd.write32(0xA4CB_0014, da);
                for db in 0u32..16 {
                    bcd.write32(0xA4CB_0018, db);
                    for &cin in &[0u16, 4u16] {
                        bcd.write16(0xA4CB_0010, is_add | cin);
                        h = (h ^ bcd.read32(0xA4CB_001C))
                            .wrapping_add(17)
                            .rotate_left(1);
                        h = (h ^ (bcd.read16(0xA4CB_0010) as u32))
                            .wrapping_add(31)
                            .rotate_left(1);
                    }
                }
            }
            assert_eq!(
                h, expected_hash,
                "BCD 512-case hash mismatch (is_add={is_add})"
            );
        }
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    fn is_valid_bcd(v: u32) -> bool {
        let mut i = 0;
        while i < 8 {
            if ((v >> (i * 4)) & 0xF) > 9 {
                return false;
            }
            i += 1;
        }
        true
    }

    #[kani::proof]
    fn verify_bcd_add_matches_decimal() {
        let a: u32 = kani::any();
        let b: u32 = kani::any();
        kani::assume(is_valid_bcd(a) && is_valid_bcd(b));

        let prev_carry: bool = kani::any();
        let chain: bool = kani::any();
        let force_c: bool = kani::any();
        let extra_bits: u16 = kani::any();

        let cmd = (extra_bits & 0xFFF8)
            | 0x01
            | if chain { 0x02 } else { 0 }
            | if force_c { 0x04 } else { 0 };

        let mut bcd = Bcd::new();
        bcd.carry = if prev_carry { 1 } else { 0 };
        bcd.write32(0xA4CB_0014, a);
        bcd.write32(0xA4CB_0018, b);
        bcd.write16(0xA4CB_0010, cmd);

        let res = bcd.read32(0xA4CB_001C);
        assert!(is_valid_bcd(res));
        assert!(bcd.carry == 0 || bcd.carry == 1);

        // Positional base-10 carry recurrence across all 8 digits (telescopes to
        // dec(res) + 10^8 * carry_out == dec(a) + dec(b) + cin).
        let cin = if (chain && prev_carry) || force_c {
            1u32
        } else {
            0u32
        };
        let mut c = cin;
        let mut i = 0;
        while i < 8 {
            let da = (a >> (i * 4)) & 0xF;
            let db = (b >> (i * 4)) & 0xF;
            let dr = (res >> (i * 4)) & 0xF;
            let sum = da + db + c;
            let next_c = if sum >= 10 { 1 } else { 0 };
            assert!(dr <= 9);
            assert_eq!(dr + next_c * 10, sum);
            c = next_c;
            i += 1;
        }
        assert_eq!(bcd.carry as u32, c);

        let fascr = bcd.read16(0xA4CB_0010);
        assert_eq!(fascr & 0x0FFF, cmd & 0x0FFF);
        assert_eq!((fascr & 0x1000) != 0, bcd.carry != 0);
        assert_eq!(fascr & 0xE000, 0);
    }

    #[kani::proof]
    fn verify_bcd_sub_matches_decimal() {
        let a: u32 = kani::any();
        let b: u32 = kani::any();
        kani::assume(is_valid_bcd(a) && is_valid_bcd(b));

        let prev_carry: bool = kani::any();
        let chain: bool = kani::any();
        let force_c: bool = kani::any();
        let extra_bits: u16 = kani::any();

        let cmd =
            (extra_bits & 0xFFF8) | if chain { 0x02 } else { 0 } | if force_c { 0x04 } else { 0 };

        let mut bcd = Bcd::new();
        bcd.carry = if prev_carry { 1 } else { 0 };
        bcd.write32(0xA4CB_0014, a);
        bcd.write32(0xA4CB_0018, b);
        bcd.write16(0xA4CB_0010, cmd);

        let res = bcd.read32(0xA4CB_001C);
        assert!(is_valid_bcd(res));
        assert!(bcd.carry == 0 || bcd.carry == 1);

        // Positional base-10 borrow recurrence across all 8 digits (telescopes to
        // dec(res) + dec(b) + bin == dec(a) + 10^8 * borrow_out).
        let bin = if (chain && prev_carry) || force_c {
            1u32
        } else {
            0u32
        };
        let mut c = bin;
        let mut i = 0;
        while i < 8 {
            let da = (a >> (i * 4)) & 0xF;
            let db = (b >> (i * 4)) & 0xF;
            let dr = (res >> (i * 4)) & 0xF;
            let next_c = if da < db + c { 1 } else { 0 };
            assert!(dr <= 9);
            assert_eq!(dr + db + c, da + next_c * 10);
            c = next_c;
            i += 1;
        }
        assert_eq!(bcd.carry as u32, c);

        let fascr = bcd.read16(0xA4CB_0010);
        assert_eq!(fascr & 0x0FFF, cmd & 0x0FFF);
        assert_eq!((fascr & 0x1000) != 0, bcd.carry != 0);
        assert_eq!(fascr & 0xE000, 0);
    }

    #[kani::proof]
    fn verify_bcd_arbitrary_inputs_no_panic() {
        let mut bcd = Bcd::new();
        bcd.carry = kani::any();
        bcd.write32(0xA4CB_0014, kani::any());
        bcd.write32(0xA4CB_0018, kani::any());
        let cmd: u16 = kani::any();
        bcd.write16(0xA4CB_0010, cmd);
        assert!(bcd.carry == 0 || bcd.carry == 1);
        assert_eq!((bcd.read16(0xA4CB_0010) & 0x1000) != 0, bcd.carry != 0);
    }
}
