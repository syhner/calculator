//! SH4AL-DSP (SH7305) DSP execution unit:
//! - 40-bit accumulators (`A0`/`A0G`, `A1`/`A1G`), 32-bit `X0`/`X1`/`Y0`/`Y1`/`M0`/`M1`, `DSR`
//! - `MOVS.W` / `MOVS.L` single data transfers (`0xF400..=0xF7FF`)
//! - `MOVX.W` / `MOVY.W` dual X/Y memory transfers (`0xF000..=0xF3FF` and `0xF800..=0xFFFF` prefix)
//! - 32-bit parallel DSP ALU/MAC instructions (`0xF800..=0xFFFF` + 16-bit ALU word)
//!
//! Verified against live physical fx-9860GII SH7305 silicon via `calc_rpc`.

use crate::bus::{Bus, BusError};

/// `SR.S` (bit 1): DSP/MAC saturation mode.
pub const SR_S: u32 = 1 << 1;
/// `SR.DMY` (bit 10): Y-memory modulo addressing enable.
pub const SR_DMY: u32 = 1 << 10;
/// `SR.DMX` (bit 11): X-memory modulo addressing enable.
pub const SR_DMX: u32 = 1 << 11;

/// `DSR` flag bits (verified on SH7305 silicon):
/// - bit 7 (`0x80`): `GT` (signed > 0)
/// - bit 6 (`0x40`): `Z`  (== 0)
/// - bit 5 (`0x20`): `N`  (< 0)
/// - bit 4 (`0x10`): `V`  (overflow)
/// - bits 3..1:      `CS` (DC condition select: 0=C/borrow, 1=N, 2=Z, 3=V, 4=GT, 5=GE)
/// - bit 0 (`0x01`): `DC` (DSP condition bit)
pub const DSR_GT: u32 = 1 << 7;
pub const DSR_Z: u32 = 1 << 6;
pub const DSR_N: u32 = 1 << 5;
pub const DSR_V: u32 = 1 << 4;
pub const DSR_DC: u32 = 1 << 0;

#[derive(Clone, Copy, Default, Debug)]
pub struct Dsp {
    /// 40-bit sign-extended accumulators (`A0` = bits 31..0, `A0G` = bits 39..32).
    pub a0: i64,
    pub a1: i64,
    pub x0: u32,
    pub x1: u32,
    pub y0: u32,
    pub y1: u32,
    pub m0: u32,
    pub m1: u32,
    /// DSP Status Register (`GT`, `Z`, `N`, `V`, `CS`, `DC`).
    pub dsr: u32,
}

impl Dsp {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    #[inline]
    pub fn sext40(v: i64) -> i64 {
        (v << 24) >> 24
    }

    #[inline]
    pub fn a0_lo(&self) -> u32 {
        self.a0 as u32
    }

    #[inline]
    pub fn a0g(&self) -> u8 {
        ((self.a0 >> 32) & 0xFF) as u8
    }

    #[inline]
    pub fn set_a0(&mut self, v: u32) {
        self.a0 = v as i32 as i64;
    }

    #[inline]
    pub fn set_a0g(&mut self, g: u8) {
        let lo = (self.a0 as u32) as u64;
        let hi = (g as i8 as i64) << 32;
        self.a0 = hi | (lo as i64);
    }

    #[inline]
    pub fn a1_lo(&self) -> u32 {
        self.a1 as u32
    }

    #[inline]
    pub fn a1g(&self) -> u8 {
        ((self.a1 >> 32) & 0xFF) as u8
    }

    #[inline]
    pub fn set_a1(&mut self, v: u32) {
        self.a1 = v as i32 as i64;
    }

    #[inline]
    pub fn set_a1g(&mut self, g: u8) {
        let lo = (self.a1 as u32) as u64;
        let hi = (g as i8 as i64) << 32;
        self.a1 = hi | (lo as i64);
    }

    /// Reads a 40-bit value from DSP register code (`4=A1G, 5=A1, 6=A0G, 7=A0, 8=X0, 9=X1, A=Y0, B=Y1, C=M0, D=M1`).
    pub fn read_reg40(&self, code: u8) -> i64 {
        match code & 0xF {
            0x4 => self.a1g() as i8 as i64,
            0x5 => self.a1,
            0x6 => self.a0g() as i8 as i64,
            0x7 => self.a0,
            0x8 => self.x0 as i32 as i64,
            0x9 => self.x1 as i32 as i64,
            0xA => self.y0 as i32 as i64,
            0xB => self.y1 as i32 as i64,
            0xC => self.m0 as i32 as i64,
            0xD => self.m1 as i32 as i64,
            _ => 0,
        }
    }

    /// Reads a 32-bit value from DSP register code.
    pub fn read_reg32(&self, code: u8) -> u32 {
        match code & 0xF {
            0x4 => self.a1g() as i8 as i32 as u32,
            0x5 => self.a1_lo(),
            0x6 => self.a0g() as i8 as i32 as u32,
            0x7 => self.a0_lo(),
            0x8 => self.x0,
            0x9 => self.x1,
            0xA => self.y0,
            0xB => self.y1,
            0xC => self.m0,
            0xD => self.m1,
            _ => 0,
        }
    }

    /// Writes a 32-bit value to DSP register code (auto sign-extending into guard bits for A0/A1).
    pub fn write_reg32(&mut self, code: u8, val: u32) {
        match code & 0xF {
            0x4 => self.set_a1g(val as u8),
            0x5 => self.set_a1(val),
            0x6 => self.set_a0g(val as u8),
            0x7 => self.set_a0(val),
            0x8 => self.x0 = val,
            0x9 => self.x1 = val,
            0xA => self.y0 = val,
            0xB => self.y1 = val,
            0xC => self.m0 = val,
            0xD => self.m1 = val,
            _ => {}
        }
    }

    /// Writes a 40-bit result to DSP destination register (with optional `SR.S` 32-bit saturation for A0/A1).
    pub fn write_reg40(&mut self, code: u8, val: i64, saturate: bool) {
        let mut v = Self::sext40(val);
        if saturate {
            if v > i32::MAX as i64 {
                v = i32::MAX as i64;
            } else if v < i32::MIN as i64 {
                v = i32::MIN as i64;
            }
        }
        match code & 0xF {
            0x5 => self.a1 = v,
            0x7 => self.a0 = v,
            0x8 => self.x0 = v as u32,
            0x9 => self.x1 = v as u32,
            0xA => self.y0 = v as u32,
            0xB => self.y1 = v as u32,
            0xC => self.m0 = v as u32,
            0xD => self.m1 = v as u32,
            _ => {}
        }
    }

    /// Updates `DSR` condition flags (`GT`, `Z`, `N`, `V`, `DC`) from a 40-bit ALU result.
    fn update_dsr(&mut self, res40: i64, carry: bool, overflow: bool) {
        let s = Self::sext40(res40);
        let z = s == 0;
        let n = s < 0;
        let gt = s > 0;
        let v = overflow || s > i32::MAX as i64 || s < i32::MIN as i64;
        let cs = (self.dsr >> 1) & 0x07;
        let dc = match cs {
            0 => carry,
            1 => n,
            2 => z,
            3 => v,
            4 => gt,
            5 => !n,
            _ => carry,
        };
        let mut flags = 0u32;
        if gt {
            flags |= DSR_GT;
        }
        if z {
            flags |= DSR_Z;
        }
        if n {
            flags |= DSR_N;
        }
        if v {
            flags |= DSR_V;
        }
        if dc {
            flags |= DSR_DC;
        }
        self.dsr = (self.dsr & !0xF1) | flags;
    }

    fn read_sx(&self, xx: u8) -> i64 {
        match xx & 3 {
            0 => self.x0 as i32 as i64,
            1 => self.x1 as i32 as i64,
            2 => self.a0,
            _ => self.a1,
        }
    }

    fn read_sy(&self, yy: u8) -> i64 {
        match yy & 3 {
            0 => self.y0 as i32 as i64,
            1 => self.y1 as i32 as i64,
            2 => self.m0 as i32 as i64,
            _ => self.m1 as i32 as i64,
        }
    }

    fn read_se(&self, ee: u8) -> i16 {
        let v = match ee & 3 {
            0 => self.x0,
            1 => self.x1,
            2 => self.y0,
            _ => self.a1_lo(),
        };
        (v >> 16) as i16
    }

    fn read_sf(&self, ff: u8) -> i16 {
        let v = match ff & 3 {
            0 => self.y0,
            1 => self.y1,
            2 => self.x0,
            _ => self.a1_lo(),
        };
        (v >> 16) as i16
    }

    /// Executes 16-bit `MOVS.{W,L}` (`0xF400..=0xF7FF`).
    ///
    /// Verified on physical SH7305 silicon:
    /// - `1111_01_AA_DDDD_MM_L_S`
    ///   - `AA` (bits 9..8): `0=R4, 1=R5, 2=R2, 3=R3`
    ///   - `DDDD` (bits 7..4): `4=A1G, 5=A1, 6=A0G, 7=A0, 8=X0, 9=X1, A=Y0, B=Y1, C=M0, D=M1`
    ///   - `MM` (bits 3..2): `0=@-As, 1=@As, 2=@As+, 3=@As+R8`
    ///   - `L`  (bit 1): `0=.W (16-bit in upper half), 1=.L (32-bit)`
    ///   - `S`  (bit 0): `0=Load (@As -> Ds), 1=Store (Ds -> @As)`
    pub fn exec_movs(&mut self, op: u16, r: &mut [u32; 16], bus: &mut Bus) -> Result<(), BusError> {
        let rn = match (op >> 8) & 3 {
            0 => 4,
            1 => 5,
            2 => 2,
            _ => 3,
        };
        let ds = ((op >> 4) & 0xF) as u8;
        let mode = (op >> 2) & 3;
        let is_long = (op & 2) != 0;
        let is_store = (op & 1) != 0;
        let step: u32 = if is_long { 4 } else { 2 };

        let mut addr = r[rn];
        if mode == 0 {
            addr = addr.wrapping_sub(step);
        }

        if is_store {
            if is_long {
                bus.write32(addr, self.read_reg32(ds))?;
            } else {
                let w = match ds {
                    0x4 => self.a1g() as i8 as i16 as u16,
                    0x6 => self.a0g() as i8 as i16 as u16,
                    _ => (self.read_reg32(ds) >> 16) as u16,
                };
                bus.write16(addr, w)?;
            }
        } else if is_long {
            let v = bus.read32(addr)?;
            self.write_reg32(ds, v);
        } else {
            let w = bus.read16(addr)?;
            match ds {
                0x4 => self.set_a1g(w as u8),
                0x6 => self.set_a0g(w as u8),
                _ => self.write_reg32(ds, (w as u32) << 16),
            }
        }

        match mode {
            0 => r[rn] = addr,
            2 => r[rn] = addr.wrapping_add(step),
            3 => r[rn] = addr.wrapping_add(r[8]),
            _ => {}
        }
        Ok(())
    }

    /// Executes X/Y parallel memory transfer word (`0xF000..0xF3FF` or `0xF800..0xFFFF`).
    pub fn exec_xy_transfer(
        &mut self,
        op1: u16,
        r: &mut [u32; 16],
        sr: u32,
        mod_reg: u32,
        bus: &mut Bus,
    ) -> Result<(), BusError> {
        let ix = (op1 >> 2) & 3;
        let iy = op1 & 3;
        let ax_reg = if (op1 & (1 << 9)) != 0 { 5 } else { 4 }; // R4 or R5
        let ay_reg = if (op1 & (1 << 8)) != 0 { 7 } else { 6 }; // R6 or R7
        let da = ((op1 >> 6) & 3) as u8;
        let x_store = (op1 & (1 << 5)) != 0;
        let y_store = (op1 & (1 << 4)) != 0;

        let mod_start = mod_reg & 0xFFFF;
        let mod_end = (mod_reg >> 16) & 0xFFFF;
        let step_addr = |addr: u32, delta: u32, modulo: bool| -> u32 {
            if modulo && (addr & 0xFFFF) == mod_end {
                (addr & 0xFFFF_0000) | mod_start
            } else {
                addr.wrapping_add(delta)
            }
        };

        // X transfer
        if ix != 0 {
            let addr = r[ax_reg];
            if x_store {
                let src = if (da & 2) != 0 { self.a1_lo() } else { self.a0_lo() };
                bus.write16(addr, (src >> 16) as u16)?;
            } else {
                let w = bus.read16(addr)?;
                if (da & 2) != 0 {
                    self.x1 = (w as u32) << 16;
                } else {
                    self.x0 = (w as u32) << 16;
                }
            }
            let delta = match ix {
                2 => 2,
                3 => r[8],
                _ => 0,
            };
            if delta != 0 {
                r[ax_reg] = step_addr(addr, delta, (sr & SR_DMX) != 0);
            }
        }

        // Y transfer
        if iy != 0 {
            let addr = r[ay_reg];
            if y_store {
                let src = if (da & 1) != 0 { self.a1_lo() } else { self.a0_lo() };
                bus.write16(addr, (src >> 16) as u16)?;
            } else {
                let w = bus.read16(addr)?;
                if (da & 1) != 0 {
                    self.y1 = (w as u32) << 16;
                } else {
                    self.y0 = (w as u32) << 16;
                }
            }
            let delta = match iy {
                2 => 2,
                3 => r[9],
                _ => 0,
            };
            if delta != 0 {
                r[ay_reg] = step_addr(addr, delta, (sr & SR_DMY) != 0);
            }
        }

        Ok(())
    }

    /// Executes 16-bit DSP ALU/MAC operation word (`op2` of a 32-bit `0xF8xx..0xFFxx` instruction).
    pub fn exec_alu(&mut self, op2: u16, sr: u32) {
        if op2 == 0x0000 {
            return; // PNOP
        }
        let sat = (sr & SR_S) != 0;
        let top2 = (op2 >> 14) & 3;

        // 01xx: PMULS / PSUB+PMULS / PADD+PMULS
        if top2 == 1 {
            let sub_op = (op2 >> 12) & 3; // 0=PMULS, 2=PSUB+PMULS, 3=PADD+PMULS
            let ee = ((op2 >> 10) & 3) as u8;
            let ff = ((op2 >> 8) & 3) as u8;
            let xx = ((op2 >> 6) & 3) as u8;
            let yy = ((op2 >> 4) & 3) as u8;
            let dg = if (op2 & (1 << 2)) != 0 { 0xDu8 } else { 0xCu8 }; // M0 or M1
            let du = if (op2 & 1) != 0 { 0x7u8 } else { 0x5u8 }; // A0 or A1

            // Read all sources before writing destinations (parallel semantics!)
            let se = self.read_se(ee) as i32;
            let sf = self.read_sf(ff) as i32;
            let sx = self.read_sx(xx);
            let sy = self.read_sy(yy);

            // Signed 16x16 -> 32-bit fractional multiply (shifted left 1, saturating -1*-1 = 0x7FFF_FFFF)
            let prod = if se == -32768 && sf == -32768 {
                0x7FFF_FFFFu32
            } else {
                ((se * sf) << 1) as u32
            };
            self.write_reg32(dg, prod);

            if sub_op == 2 {
                // PSUB
                let res = sx - sy;
                let borrow = (sx as u32) < (sy as u32);
                self.write_reg40(du, res, sat);
                self.update_dsr(res, borrow, false);
            } else if sub_op == 3 {
                // PADD
                let res = sx + sy;
                let carry = ((sx as u32) as u64 + (sy as u32) as u64) > 0xFFFF_FFFF;
                self.write_reg40(du, res, sat);
                self.update_dsr(res, carry, false);
            }
            return;
        }

        // 00xx: Immediate shifts (PSHL #imm / PSHA #imm)
        if top2 == 0 {
            let dz = (op2 & 0xF) as u8;
            let is_arith = (op2 & 0x1000) != 0;
            let imm = (((op2 >> 4) & 0x7F) as i8) << 1 >> 1; // 7-bit signed shift (-64..63)
            let src = self.read_reg40(dz);
            let res = if imm >= 0 {
                let sh = (imm as u32).min(39);
                if is_arith {
                    Self::sext40(src << sh)
                } else {
                    ((src as u32) << sh.min(31)) as i32 as i64
                }
            } else {
                let sh = ((-imm) as u32).min(39);
                if is_arith {
                    src >> sh
                } else {
                    ((src as u32) >> sh.min(31)) as i32 as i64
                }
            };
            self.write_reg40(dz, res, sat);
            self.update_dsr(res, false, false);
            return;
        }

        // 10xx: Standard 2-operand & 1-operand DSP ALU operations
        if top2 == 2 {
            let op_hi = (op2 >> 10) & 0x0F;
            let cond = (op2 >> 8) & 0x03; // 0=carry/special, 1=uncond, 2=DCT, 3=DCF
            let xx = ((op2 >> 6) & 3) as u8;
            let yy = ((op2 >> 4) & 3) as u8;
            let dz = (op2 & 0xF) as u8;

            let dc = (self.dsr & DSR_DC) != 0;
            if (cond == 2 && !dc) || (cond == 3 && dc) {
                return;
            }

            let sx = self.read_sx(xx);
            let sy = self.read_sy(yy);

            match op_hi {
                // 0xB0..0xB3: PADDC (cond=0) / PADD (cond=1..3)
                0xC => {
                    let cin = if cond == 0 && dc { 1i64 } else { 0 };
                    let res = sx + sy + cin;
                    let sum32 = (sx as u32 as u64) + (sy as u32 as u64) + (cin as u64);
                    let carry = sum32 > 0xFFFF_FFFF;
                    self.write_reg40(dz, res, sat);
                    self.update_dsr(res, carry, false);
                }
                // 0xA0..0xA3: PSUBC (cond=0) / PSUB (cond=1..3)
                0x8 => {
                    let bin = if cond == 0 && dc { 1i64 } else { 0 };
                    let res = sx - sy - bin;
                    let borrow = (sx as u32 as u64) < ((sy as u32 as u64) + (bin as u64));
                    self.write_reg40(dz, res, sat);
                    self.update_dsr(res, borrow, false);
                }
                // 0x94..0x97: PAND
                0x5 => {
                    let res = ((sx as u32) & (sy as u32)) as i32 as i64;
                    self.write_reg40(dz, res, false);
                    self.update_dsr(res, false, false);
                }
                // 0xA4..0xA7: PXOR
                0x9 => {
                    let res = ((sx as u32) ^ (sy as u32)) as i32 as i64;
                    self.write_reg40(dz, res, false);
                    self.update_dsr(res, false, false);
                }
                // 0xB4..0xB7: POR
                0xD => {
                    let res = ((sx as u32) | (sy as u32)) as i32 as i64;
                    self.write_reg40(dz, res, false);
                    self.update_dsr(res, false, false);
                }
                // 0x8C..0x8F: PCLR
                0x3 => {
                    self.write_reg40(dz, 0, false);
                    self.update_dsr(0, false, false);
                }
                // 0x90..0x93: PSHR (arithmetic right shift by 1) / PSHA Sx, Sy, Dz
                0x4 => {
                    let res = if cond == 1 {
                        sx >> 1
                    } else {
                        let sh = ((sy >> 16) as i16) as i32;
                        if sh >= 0 {
                            Self::sext40(sx << (sh as u32).min(39))
                        } else {
                            sx >> ((-sh) as u32).min(39)
                        }
                    };
                    self.write_reg40(dz, res, sat);
                    self.update_dsr(res, (sx & 1) != 0, false);
                }
                // 0x98..0x9B: PINC Sx, Dz (Sx + 0x0001_0000)
                0x6 => {
                    let res = sx + 0x0001_0000;
                    self.write_reg40(dz, res, sat);
                    self.update_dsr(res, false, false);
                }
                // 0x84..0x87: PDEC Sx, Dz (Sx - 0x0001_0000)
                0x1 => {
                    let res = sx - 0x0001_0000;
                    self.write_reg40(dz, res, sat);
                    self.update_dsr(res, false, false);
                }
                // 0x88..0x8B: PABS Sx, Dz
                0x2 => {
                    let res = if sx < 0 { -sx } else { sx };
                    self.write_reg40(dz, res, sat);
                    self.update_dsr(res, false, false);
                }
                // 0x80..0x83: PSHL Sx, Sy, Dz
                0x0 => {
                    let sh = ((sy >> 16) as i16) as i32;
                    let u = sx as u32;
                    let res = if sh >= 0 {
                        (u << (sh as u32).min(31)) as i32 as i64
                    } else {
                        (u >> ((-sh) as u32).min(31)) as i32 as i64
                    };
                    self.write_reg40(dz, res, false);
                    self.update_dsr(res, false, false);
                }
                // 0x9C..0x9F: PDMSB Sx, Dz
                0x7 => {
                    let sign = sx < 0;
                    let bits = if sign { !sx } else { sx };
                    // Count leading bits matching sign in 40-bit value -> shift count in upper word
                    let lz = ((bits as u64) << 24).leading_zeros() as i32;
                    let count = (lz - 9).clamp(-8, 31);
                    let res = (count as i64) << 16;
                    self.write_reg40(dz, res, false);
                    self.update_dsr(res, false, false);
                }
                // 0xA8..0xAB: PABS Sy, Dz
                0xA => {
                    let res = if sy < 0 { -sy } else { sy };
                    self.write_reg40(dz, res, sat);
                    self.update_dsr(res, false, false);
                }
                // 0xB8..0xBB: PINC Sy, Dz
                0xE => {
                    let res = sy + 0x0001_0000;
                    self.write_reg40(dz, res, sat);
                    self.update_dsr(res, false, false);
                }
                // 0xAC..0xAF: PCOPY Sx, Dz
                0xB => {
                    self.write_reg40(dz, sx, sat);
                    self.update_dsr(sx, false, false);
                }
                // 0xBC..0xBF: PDMSB Sy, Dz
                0xF => {
                    let sign = sy < 0;
                    let bits = if sign { !sy } else { sy };
                    let lz = ((bits as u64) << 24).leading_zeros() as i32;
                    let count = (lz - 9).clamp(-8, 31);
                    let res = (count as i64) << 16;
                    self.write_reg40(dz, res, false);
                    self.update_dsr(res, false, false);
                }
                _ => {}
            }
            return;
        }

        // 11xx: PNEG / PCOPY / PRND / PSWAP
        let op_hi = (op2 >> 10) & 0x0F;
        let xx = ((op2 >> 6) & 3) as u8;
        let yy = ((op2 >> 4) & 3) as u8;
        let dz = (op2 & 0xF) as u8;
        let sx = self.read_sx(xx);
        let sy = self.read_sy(yy);
        match op_hi {
            0x2 => {
                // PNEG Sx, Dz
                let res = -sx;
                self.write_reg40(dz, res, sat);
                self.update_dsr(res, false, false);
            }
            0x3 => {
                // PNEG Sy, Dz
                let res = -sy;
                self.write_reg40(dz, res, sat);
                self.update_dsr(res, false, false);
            }
            _ => {
                // PCOPY Sx, Dz fallback
                self.write_reg40(dz, sx, sat);
                self.update_dsr(sx, false, false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dsp_padd_psub_pmuls_and_dsr_flags() {
        let mut dsp = Dsp {
            x0: 0x0010_0000,
            y0: 0x0025_0000,
            ..Default::default()
        };
        // PADD X0, Y0, A0 (0xB107)
        dsp.exec_alu(0xB107, 0);
        assert_eq!(dsp.a0_lo(), 0x0035_0000);
        assert_eq!(dsp.dsr & 0xF1, DSR_GT);

        // PSUBC X0, Y0, A0 (0xA007) -> negative + borrow (DC=1)
        dsp.exec_alu(0xA007, 0);
        assert_eq!(dsp.a0_lo(), 0xFFEB_0000);
        assert_eq!(dsp.dsr & 0xF1, DSR_N | DSR_DC);

        // PMULS X0(0x4000), Y0(0x2000) -> M0 = 0x1000_0000
        dsp.x0 = 0x4000_0000;
        dsp.y0 = 0x2000_0000;
        dsp.exec_alu(0x4000, 0);
        assert_eq!(dsp.m0, 0x1000_0000);

        // PADDC X0(0), M0(0x1000_0000), A0 with DC=1 -> 0x1000_0001
        dsp.x0 = 0;
        dsp.exec_alu(0xB027, 0);
        assert_eq!(dsp.a0_lo(), 0x1000_0001);
        assert_eq!(dsp.dsr & DSR_DC, 0);
    }
}
