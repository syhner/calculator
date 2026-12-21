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
                let diff = da - db - c;
                if diff < 0 {
                    c = 1;
                    diff + 10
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
}
