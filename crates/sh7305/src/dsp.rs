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
/// `SR.DMX` (bit 10): X-memory modulo addressing enable (verified on physical SH7305 silicon).
pub const SR_DMX: u32 = 1 << 10;
/// `SR.DMY` (bit 11): Y-memory modulo addressing enable (verified on physical SH7305 silicon).
pub const SR_DMY: u32 = 1 << 11;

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

    /// Reads a 40-bit value from DSP register code (verified on physical SH7305 silicon:
    /// `5=A1, 7=A0, 8=X0, 9=X1, A=Y0, B=Y1, C=M0, D=A1G, E=M1, F=A0G`).
    pub fn read_reg40(&self, code: u8) -> i64 {
        match code & 0xF {
            0x5 => self.a1,
            0x7 => self.a0,
            0x8 => self.x0 as i32 as i64,
            0x9 => self.x1 as i32 as i64,
            0xA => self.y0 as i32 as i64,
            0xB => self.y1 as i32 as i64,
            0xC => self.m0 as i32 as i64,
            0xD => self.a1g() as i8 as i64,
            0xE => self.m1 as i32 as i64,
            0xF => self.a0g() as i8 as i64,
            _ => 0,
        }
    }

    /// Reads a 32-bit value from DSP register code.
    pub fn read_reg32(&self, code: u8) -> Option<u32> {
        match code & 0xF {
            0x5 => Some(self.a1_lo()),
            0x7 => Some(self.a0_lo()),
            0x8 => Some(self.x0),
            0x9 => Some(self.x1),
            0xA => Some(self.y0),
            0xB => Some(self.y1),
            0xC => Some(self.m0),
            0xD => Some(self.a1g() as i8 as i32 as u32),
            0xE => Some(self.m1),
            0xF => Some(self.a0g() as i8 as i32 as u32),
            _ => None,
        }
    }

    /// Writes a 32-bit value to DSP register code (auto sign-extending into guard bits for A0/A1).
    pub fn write_reg32(&mut self, code: u8, val: u32) {
        match code & 0xF {
            0x5 => self.set_a1(val),
            0x7 => self.set_a0(val),
            0x8 => self.x0 = val,
            0x9 => self.x1 = val,
            0xA => self.y0 = val,
            0xB => self.y1 = val,
            0xC => self.m0 = val,
            0xD => self.set_a1g(val as u8),
            0xE => self.m1 = val,
            0xF => self.set_a0g(val as u8),
            _ => {}
        }
    }

    /// Writes a 40-bit result to DSP destination register.
    /// Verified on physical SH7305 silicon: when `SR.S=1` (`saturate`), ALL DSP destinations
    /// (including `A0`/`A1`) saturate to signed 32-bit `[i32::MIN, i32::MAX]` (sign-extended into guard bits).
    pub fn write_reg40(&mut self, code: u8, val: i64, saturate: bool) {
        let v = if saturate {
            val.clamp(i32::MIN as i64, i32::MAX as i64)
        } else {
            Self::sext40(val)
        };
        match code & 0xF {
            0x5 => self.a1 = v,
            0x7 => self.a0 = v,
            0x8 => self.x0 = v as u32,
            0x9 => self.x1 = v as u32,
            0xA => self.y0 = v as u32,
            0xB => self.y1 = v as u32,
            0xC => self.m0 = v as u32,
            0xE => self.m1 = v as u32,
            _ => {}
        }
    }

    /// Writes an unsigned 32-bit result (zero-extended into guard bits for `A0`/`A1`, used by `PSHL`/`PAND`/`POR`/`PXOR`).
    pub fn write_reg_u32_zext(&mut self, code: u8, val: u32) {
        let v = val as u64 as i64;
        match code & 0xF {
            0x5 => self.a1 = v,
            0x7 => self.a0 = v,
            0x8 => self.x0 = val,
            0x9 => self.x1 = val,
            0xA => self.y0 = val,
            0xB => self.y1 = val,
            0xC => self.m0 = val,
            0xE => self.m1 = val,
            _ => {}
        }
    }

    /// Updates `DSR` condition flags (`GT`, `Z`, `N`, `V`, `DC`) from a 40-bit ALU result.
    /// Verified on physical SH7305 silicon:
    /// - When `saturated` (`SR.S=1`), `DSR.V` is cleared (`0`) and flags reflect the saturated result
    /// - Otherwise `V` is signed 32-bit overflow (`!(i32::MIN..=i32::MAX)` or explicit shift overflow),
    ///   and when `suppress_v` is set (undocumented `PSHA` `Sy[22:21]==0b10`), `V` is forced `0`
    /// - `set_gt = true` for arithmetic ops; `false` for logic & shift ops (`PAND`/`POR`/`PXOR`/`PSHL`/`PSHA`),
    ///   which clear BOTH `GT` (`CS=4`) and `GE` (`CS=5`)
    /// - `force_carry_dc = true` for `PADDC`/`PSUBC` (always writes carry/borrow to `DC`, ignoring `CS`)
    /// - `CS`: `0=C, 1=N, 2=Z, 3=V, 4=GT, 5=GE (arith GT|Z), 6=0, 7=0`
    fn update_dsr(
        &mut self,
        res40: i64,
        carry: bool,
        overflow: bool,
        set_gt: bool,
        force_carry_dc: bool,
        saturated: bool,
    ) {
        let (s, v) = if saturated {
            (res40.clamp(i32::MIN as i64, i32::MAX as i64), false)
        } else {
            let v = overflow || !(i32::MIN as i64..=i32::MAX as i64).contains(&res40);
            (Self::sext40(res40), v)
        };
        let z = s == 0;
        let n = s < 0;
        let gt = set_gt && s > 0;
        let cs = (self.dsr >> 1) & 0x07;
        let dc = if force_carry_dc {
            carry
        } else {
            match cs {
                0 => carry,
                1 => n,
                2 => z,
                3 => v,
                4 => gt,
                5 => set_gt && (gt || z),
                _ => false,
            }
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
    ///   - `DDDD` (bits 7..4): `5=A1, 7=A0, 8=X0, 9=X1, A=Y0, B=Y1, C=M0, D=A1G, E=M1, F=A0G`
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
            if let Some(val32) = self.read_reg32(ds) {
                if is_long {
                    bus.write32(addr, val32)?;
                } else {
                    let w = match ds {
                        0xD => self.a1g() as i8 as i16 as u16,
                        0xF => self.a0g() as i8 as i16 as u16,
                        _ => (val32 >> 16) as u16,
                    };
                    bus.write16(addr, w)?;
                }
            } else {
                // Unused ds code (0..4, 6): verified NOP on physical SH7305 silicon
                return Ok(());
            }
        } else if self.read_reg32(ds).is_none() {
            return Ok(());
        } else if is_long {
            let v = bus.read32(addr)?;
            self.write_reg32(ds, v);
        } else {
            let w = bus.read16(addr)?;
            match ds {
                0xD => self.set_a1g(w as u8),
                0xF => self.set_a0g(w as u8),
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

    /// Computes next X/Y address with SH4AL-DSP modulo addressing (`MOD[31:16]=ME`, `MOD[15:0]=MS`).
    #[inline]
    pub fn step_modulo_addr(addr: u32, delta: u32, mod_reg: u32, modulo: bool) -> u32 {
        let mod_start = mod_reg & 0xFFFF;
        let mod_end = (mod_reg >> 16) & 0xFFFF;
        if modulo && (addr & 0xFFFF) == mod_end {
            (addr & 0xFFFF_0000) | mod_start
        } else {
            addr.wrapping_add(delta)
        }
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

        // Pre-validate alignment for both X and Y buses so a Y-bus address fault never leaves X half-committed.
        let x_addr = r[ax_reg];
        let y_addr = r[ay_reg];
        let in_xram = ix != 0 && (0xE500_7000..0xE500_9000).contains(&x_addr);
        let in_yram = iy != 0 && (0xE501_7000..0xE501_9000).contains(&y_addr);
        if in_xram && (x_addr & 1) != 0 {
            return Err(BusError::AddressError {
                addr: x_addr,
                is_write: x_store,
            });
        }
        if in_yram && (y_addr & 1) != 0 {
            return Err(BusError::AddressError {
                addr: y_addr,
                is_write: y_store,
            });
        }

        // X transfer (SH4AL-DSP X-bus only connects to on-chip XRAM 0xE500_7000..0xE500_8FFF)
        if ix != 0 {
            if x_store {
                if in_xram {
                    let src = if (da & 2) != 0 {
                        self.a1_lo()
                    } else {
                        self.a0_lo()
                    };
                    bus.write16(x_addr, (src >> 16) as u16)?;
                }
            } else {
                let w = if in_xram { bus.read16(x_addr)? } else { 0 };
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
                r[ax_reg] = Self::step_modulo_addr(x_addr, delta, mod_reg, (sr & SR_DMX) != 0);
            }
        }

        // Y transfer (SH4AL-DSP Y-bus only connects to on-chip YRAM 0xE501_7000..0xE501_8FFF)
        if iy != 0 {
            if y_store {
                if in_yram {
                    let src = if (da & 1) != 0 {
                        self.a1_lo()
                    } else {
                        self.a0_lo()
                    };
                    bus.write16(y_addr, (src >> 16) as u16)?;
                }
            } else {
                let w = if in_yram { bus.read16(y_addr)? } else { 0 };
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
                r[ay_reg] = Self::step_modulo_addr(y_addr, delta, mod_reg, (sr & SR_DMY) != 0);
            }
        }

        Ok(())
    }

    /// Executes 16-bit DSP ALU/MAC operation word (`op2` of a 32-bit `0xF8xx..0xFFxx` instruction).
    pub fn exec_alu(&mut self, op2: u16, sr: u32) {
        let src = *self;
        let mut mach = 0u32;
        let mut macl = 0u32;
        self.exec_alu_with_inputs(&src, op2, sr, &mut mach, &mut macl);
    }

    /// Executes 16-bit DSP ALU/MAC operation word reading all source operands and `DSR.DC`
    /// from `src` (the pre-XY-transfer snapshot) and writing outputs directly into `self`.
    ///
    /// Verified on physical SH7305 silicon: in a parallel `MOVX`/`MOVY` + ALU instruction,
    /// ALU reads pre-XY-load values, XY store writes pre-ALU `A0`/`A1`, and if both XY load
    /// and ALU target the same register (`X0`/`X1`/`Y0`/`Y1`), ALU wins when its condition
    /// holds while XY load wins when a conditional `DCT`/`DCF` is skipped.
    pub fn exec_alu_with_inputs(
        &mut self,
        src: &Dsp,
        op2: u16,
        sr: u32,
        mach: &mut u32,
        macl: &mut u32,
    ) {
        if op2 == 0x0000 {
            return; // PNOP
        }
        let sat = (sr & SR_S) != 0;
        let top2 = (op2 >> 14) & 3;

        // 01xx: PMULS (0x4xxx) / PSUB+PMULS (0x6xxx) / PADD+PMULS (0x7xxx)
        if top2 == 1 {
            let sub_op = (op2 >> 12) & 3; // 0=PMULS, 2=PSUB+PMULS, 3=PADD+PMULS
            if sub_op == 1 || (sub_op == 0 && (op2 & 0x00F3) != 0) {
                return;
            }
            let ee = ((op2 >> 10) & 3) as u8;
            let ff = ((op2 >> 8) & 3) as u8;
            let xx = ((op2 >> 6) & 3) as u8;
            let yy = ((op2 >> 4) & 3) as u8;
            // Dg (bits 3..2): 0=M0, 1=M1, 2=A0, 3=A1
            let dg = match (op2 >> 2) & 3 {
                0 => 0xCu8, // M0
                1 => 0xEu8, // M1
                2 => 0x7u8, // A0
                _ => 0x5u8, // A1
            };
            // Verified on physical SH7305 silicon: du (bits 1..0) = 0:X0, 1:Y0, 2:A0, 3:A1
            let du = match op2 & 3 {
                0 => 0x8u8, // X0
                1 => 0xAu8, // Y0
                2 => 0x7u8, // A0
                _ => 0x5u8, // A1
            };

            // Read all sources before writing destinations (parallel semantics!)
            let se = src.read_se(ee) as i32;
            let sf = src.read_sf(ff) as i32;
            let sx = src.read_sx(xx);
            let sy = src.read_sy(yy);

            // Signed 16x16 -> 40-bit fractional multiply (shifted left 1).
            // Verified on SH7305 silicon: -32768 * -32768 << 1 is +0x00_8000_0000 (positive in 40-bit A0/A1,
            // so A0G/A1G = 0x00 when SR.S=0) and saturates to 0x00_7FFF_FFFF when SR.S=1.
            let prod40 = ((se as i64) * (sf as i64)) << 1;
            self.write_reg40(dg, prod40, sat);

            if sub_op == 2 {
                // PSUB
                let res = sx - sy;
                let borrow = (sx as u32) < (sy as u32);
                self.write_reg40(du, res, sat);
                self.update_dsr(res, borrow, false, true, false, sat);
            } else if sub_op == 3 {
                // PADD
                let res = sx + sy;
                let carry = ((sx as u32) as u64 + (sy as u32) as u64) > 0xFFFF_FFFF;
                self.write_reg40(du, res, sat);
                self.update_dsr(res, carry, false, true, false, sat);
            }
            return;
        }

        // 00xx: Immediate shifts (PSHL #imm / PSHA #imm)
        if top2 == 0 {
            let dz = (op2 & 0xF) as u8;
            let is_arith = (op2 & 0x1000) != 0;
            let imm = (((op2 >> 4) & 0x7F) as i8) << 1 >> 1; // 7-bit signed shift (-64..63)
            let src_val = src.read_reg40(dz);
            let src = src_val;
            if is_arith {
                let (math_res, res40, ovf, carry) = if imm >= 0 {
                    let sh = imm as u32;
                    let c = if sh > 0 && sh <= 32 {
                        (((src as u32) >> (32 - sh)) & 1) != 0
                    } else {
                        false
                    };
                    let wide = (src as i128) << sh;
                    let res40 = if sh >= 40 {
                        0
                    } else {
                        Self::sext40(src.wrapping_shl(sh))
                    };
                    let ovf = wide < (i32::MIN as i128) || wide > (i32::MAX as i128);
                    (wide, res40, ovf, c)
                } else {
                    let r = (-imm) as u32;
                    let c = if r <= 40 {
                        ((src >> (r - 1)) & 1) != 0
                    } else {
                        src < 0
                    };
                    let r40 = src >> r.min(39);
                    (r40 as i128, r40, false, c)
                };
                if sat {
                    let clamped = math_res.clamp(i32::MIN as i128, i32::MAX as i128) as i64;
                    self.write_reg40(dz, clamped, false);
                    self.update_dsr(clamped, carry, false, false, false, true);
                } else {
                    self.write_reg40(dz, res40, false);
                    self.update_dsr(res40, carry, ovf, false, false, false);
                }
            } else {
                let hi = ((src as u32) >> 16) as u16;
                let (shifted, carry) = if imm >= 0 {
                    let sh = imm as u32;
                    let c = if sh > 0 && sh <= 16 {
                        ((hi >> (16 - sh)) & 1) != 0
                    } else {
                        false
                    };
                    (if sh >= 16 { 0 } else { hi << sh }, c)
                } else {
                    let sh = (-imm) as u32;
                    let c = if sh > 0 && sh <= 16 {
                        ((hi >> (sh - 1)) & 1) != 0
                    } else {
                        false
                    };
                    (if sh >= 16 { 0 } else { hi >> sh }, c)
                };
                let u = (shifted as u32) << 16;
                self.write_reg_u32_zext(dz, u);
                self.update_dsr(u as i32 as i64, carry, false, false, false, false);
            }
            return;
        }

        // 10xx: Standard 2-operand & 1-operand DSP ALU operations
        if top2 == 2 {
            let op_hi = (op2 >> 10) & 0x0F;
            let cond = (op2 >> 8) & 0x03; // 0=carry/special, 1=uncond, 2=DCT, 3=DCF
            let xx = ((op2 >> 6) & 3) as u8;
            let yy = ((op2 >> 4) & 3) as u8;
            let dz = (op2 & 0xF) as u8;

            let dc = (src.dsr & DSR_DC) != 0;
            if (cond == 2 && !dc) || (cond == 3 && dc) {
                return;
            }
            // Verified on physical SH7305 silicon: conditional DCT/DCF instructions never modify DSR.
            let upd_dsr = cond < 2;

            let sx = src.read_sx(xx);
            let sy = src.read_sy(yy);

            match op_hi {
                // 0x80..0x83: PSHL Sx, Sy, Dz (6-bit shift count Sy[21:16]; verified on SH7305 silicon)
                0x0 => {
                    let k = ((sy >> 16) & 0x3F) as u32;
                    let hi = ((sx as u32) >> 16) as u16;
                    let (shifted, carry) = match k {
                        0 => (hi, false),
                        1..=15 => (hi << k, ((hi >> (16 - k)) & 1) != 0),
                        16 => (0, (hi & 1) != 0),
                        17..=31 => (0, false),
                        32..=47 => {
                            let sign_fill: u16 = if sx < 0 { 0xFFFF } else { 0 };
                            (sign_fill << (k - 32), false)
                        }
                        48 => (0, (hi >> 15) != 0),
                        _ => {
                            let r = 64 - k;
                            (hi >> r, ((hi >> (r - 1)) & 1) != 0)
                        }
                    };
                    let u = (shifted as u32) << 16;
                    self.write_reg_u32_zext(dz, u);
                    if upd_dsr {
                        self.update_dsr(u as i32 as i64, carry, false, false, false, false);
                    }
                }
                // 0x84: PCMP Sx, Sy (cond=0, dz=0: Sx - Sy -> DSR only, no write; dz!=0 is NOP on SH7305)
                // 0x85..0x87: PSUB Sy, Sx, Dz
                0x1 => {
                    if cond == 0 {
                        if dz == 0 {
                            let res = sx - sy;
                            let borrow = (sx as u32) < (sy as u32);
                            self.update_dsr(res, borrow, false, true, false, sat);
                        }
                    } else {
                        let res = sy - sx;
                        let borrow = (sy as u32) < (sx as u32);
                        self.write_reg40(dz, res, sat);
                        if upd_dsr {
                            self.update_dsr(res, borrow, false, true, false, sat);
                        }
                    }
                }
                // 0x88: PABS Sx, Dz (cond=0) / 0x89..0x8B: PDEC Sx, Dz (upper 16-bit decrement, bits 15..0 cleared)
                0x2 => {
                    if cond == 0 {
                        let neg = sx < 0;
                        let res = if neg { -sx } else { sx };
                        self.write_reg40(dz, res, sat);
                        self.update_dsr(res, neg, false, true, false, sat);
                    } else {
                        let borrow = ((sx as u32) & 0xFFFF_0000) == 0;
                        let res = (sx & !0xFFFF) - 0x0001_0000;
                        self.write_reg40(dz, res, sat);
                        if upd_dsr {
                            self.update_dsr(res, borrow, false, true, false, sat);
                        }
                    }
                }
                // 0x8C..0x8F: PCLR Dz
                0x3 => {
                    self.write_reg40(dz, 0, false);
                    if upd_dsr {
                        self.update_dsr(0, false, false, true, false, false);
                    }
                }
                // 0x90..0x93: PSHA Sx, Sy, Dz (verified on SH7305 silicon: Sy[22:16] barrel shifter)
                0x4 => {
                    let sy7 = ((sy >> 16) & 0x7F) as u32;
                    let is_rshift = (sy7 & 0x60) == 0x60; // -32..-1
                    // Undocumented range Sy[22:21]==0b10 (0x40..0x5F), verified on SH7305 silicon:
                    // the barrel shifter left-shifts by s = sy7 & 0x1F, while the overflow/saturation
                    // unit only inspects Sy[22]==1 and checks right-shift overflow on `sx >> (32 - s)`.
                    if (sy7 & 0x60) == 0x40 {
                        let s = sy7 & 0x1F;
                        let r = 32 - s;
                        let res40 = Self::sext40(sx.wrapping_shl(s));
                        let ovf = !(i32::MIN as i64..=i32::MAX as i64).contains(&(sx >> r));
                        let out = if sat && ovf {
                            if sx < 0 {
                                i32::MIN as i64
                            } else {
                                i32::MAX as i64
                            }
                        } else {
                            res40
                        };
                        self.write_reg40(dz, out, false);
                        if upd_dsr {
                            let z = out == 0;
                            let n = if sat { sx < 0 } else { out < 0 };
                            let v = !sat && ovf;
                            let cs = (self.dsr >> 1) & 0x07;
                            let dc = match cs {
                                1 => n,
                                2 => z,
                                3 => v,
                                _ => false,
                            };
                            let mut flags = 0u32;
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
                    } else {
                        let (math_res, res40, ovf, carry) = if !is_rshift {
                            // Verified on SH7305 silicon: PSHA left shift count clamps at 32
                            let s = (sy7 & 0x3F).min(32);
                            let c = if s > 0 {
                                (((sx as u32) >> (32 - s)) & 1) != 0
                            } else {
                                false
                            };
                            let wide = (sx as i128) << s;
                            let r40 = Self::sext40(sx.wrapping_shl(s));
                            let ovf = wide < (i32::MIN as i128) || wide > (i32::MAX as i128);
                            (wide, r40, ovf, c)
                        } else {
                            let r = 64 - (sy7 & 0x3F);
                            let c = ((sx >> (r - 1)) & 1) != 0;
                            let r40 = sx >> r;
                            (r40 as i128, r40, false, c)
                        };
                        if sat {
                            let clamped = math_res.clamp(i32::MIN as i128, i32::MAX as i128) as i64;
                            self.write_reg40(dz, clamped, false);
                            if upd_dsr {
                                self.update_dsr(clamped, carry, false, false, false, true);
                            }
                        } else {
                            self.write_reg40(dz, res40, false);
                            if upd_dsr {
                                self.update_dsr(res40, carry, ovf, false, false, false);
                            }
                        }
                    }
                }
                // 0x94..0x97: PAND Sx, Sy, Dz (upper 16-bit AND, bits 15..0 cleared)
                0x5 => {
                    let u = ((sx as u32) & (sy as u32)) & 0xFFFF_0000;
                    self.write_reg_u32_zext(dz, u);
                    if upd_dsr {
                        self.update_dsr(u as i32 as i64, false, false, false, false, false);
                    }
                }
                // 0x98: PRND Sx, Dz (cond=0: round to upper 16 bits) / 0x99..0x9B: PINC Sx, Dz
                0x6 => {
                    if cond == 0 {
                        let carry = ((sx as u32) as u64 + 0x8000) > 0xFFFF_FFFF;
                        let res = (sx + 0x8000) & !0xFFFF;
                        self.write_reg40(dz, res, sat);
                        self.update_dsr(res, carry, false, true, false, sat);
                    } else {
                        let carry = ((sx as u32) & 0xFFFF_0000) == 0xFFFF_0000;
                        let res = (sx & !0xFFFF) + 0x0001_0000;
                        self.write_reg40(dz, res, sat);
                        if upd_dsr {
                            self.update_dsr(res, carry, false, true, false, sat);
                        }
                    }
                }
                // 0x9C..0x9F: PDMSB Sx, Dz (yy=0) / PSWAP Sx, Dz (yy=1, SH4AL-DSP)
                0x7 => {
                    if yy == 1 {
                        let swapped = (sx as u32).rotate_left(16);
                        self.write_reg32(dz, swapped);
                        if upd_dsr {
                            self.update_dsr(
                                swapped as i32 as i64,
                                false,
                                false,
                                true,
                                false,
                                false,
                            );
                        }
                    } else {
                        let sign = sx < 0;
                        let bits = if sign { !sx } else { sx };
                        let lz = ((bits as u64) << 24).leading_zeros() as i32;
                        let count = (lz - 9).clamp(-8, 31);
                        let res = (count as i64) << 16;
                        self.write_reg40(dz, res, false);
                        if upd_dsr {
                            self.update_dsr(res, false, false, true, false, false);
                        }
                    }
                }
                // 0xA0..0xA3: PSUBC (cond=0) / PSUB (cond=1..3)
                0x8 => {
                    let is_c = cond == 0;
                    let bin = if is_c && dc { 1i64 } else { 0 };
                    let res = sx - sy - bin;
                    let borrow = (sx as u32 as u64) < ((sy as u32 as u64) + (bin as u64));
                    self.write_reg40(dz, res, sat);
                    if upd_dsr {
                        self.update_dsr(res, borrow, false, true, is_c, sat);
                    }
                }
                // 0xA4..0xA7: PXOR Sx, Sy, Dz (upper 16-bit XOR, bits 15..0 cleared)
                0x9 => {
                    let u = ((sx as u32) ^ (sy as u32)) & 0xFFFF_0000;
                    self.write_reg_u32_zext(dz, u);
                    if upd_dsr {
                        self.update_dsr(u as i32 as i64, false, false, false, false, false);
                    }
                }
                // 0xA8: PABS Sy, Dz (cond=0) / 0xA9..0xAB: PDEC Sy, Dz (upper 16-bit decrement, bits 15..0 cleared)
                0xA => {
                    if cond == 0 {
                        let neg = sy < 0;
                        let res = if neg { -sy } else { sy };
                        self.write_reg40(dz, res, sat);
                        self.update_dsr(res, neg, false, true, false, sat);
                    } else {
                        let borrow = ((sy as u32) & 0xFFFF_0000) == 0;
                        let res = (sy & !0xFFFF) - 0x0001_0000;
                        self.write_reg40(dz, res, sat);
                        if upd_dsr {
                            self.update_dsr(res, borrow, false, true, false, sat);
                        }
                    }
                }
                // 0xB0..0xB3: PADDC (cond=0) / PADD (cond=1..3)
                0xC => {
                    let is_c = cond == 0;
                    let cin = if is_c && dc { 1i64 } else { 0 };
                    let res = sx + sy + cin;
                    let sum32 = (sx as u32 as u64) + (sy as u32 as u64) + (cin as u64);
                    let carry = sum32 > 0xFFFF_FFFF;
                    self.write_reg40(dz, res, sat);
                    if upd_dsr {
                        self.update_dsr(res, carry, false, true, is_c, sat);
                    }
                }
                // 0xB4..0xB7: POR Sx, Sy, Dz (upper 16-bit OR, bits 15..0 cleared)
                0xD => {
                    let u = ((sx as u32) | (sy as u32)) & 0xFFFF_0000;
                    self.write_reg_u32_zext(dz, u);
                    if upd_dsr {
                        self.update_dsr(u as i32 as i64, false, false, false, false, false);
                    }
                }
                // 0xB8: PRND Sy, Dz (cond=0: round to upper 16 bits) / 0xB9..0xBB: PINC Sy, Dz
                0xE => {
                    if cond == 0 {
                        let carry = ((sy as u32) as u64 + 0x8000) > 0xFFFF_FFFF;
                        let res = (sy + 0x8000) & !0xFFFF;
                        self.write_reg40(dz, res, sat);
                        self.update_dsr(res, carry, false, true, false, sat);
                    } else {
                        let carry = ((sy as u32) & 0xFFFF_0000) == 0xFFFF_0000;
                        let res = (sy & !0xFFFF) + 0x0001_0000;
                        self.write_reg40(dz, res, sat);
                        if upd_dsr {
                            self.update_dsr(res, carry, false, true, false, sat);
                        }
                    }
                }
                // 0xBC..0xBF: PDMSB Sy, Dz (xx=0) / PSWAP Sy, Dz (xx=1, SH4AL-DSP)
                0xF => {
                    if xx == 1 {
                        let swapped = (sy as u32).rotate_left(16);
                        self.write_reg32(dz, swapped);
                        if upd_dsr {
                            self.update_dsr(
                                swapped as i32 as i64,
                                false,
                                false,
                                true,
                                false,
                                false,
                            );
                        }
                    } else {
                        let sign = sy < 0;
                        let bits = if sign { !sy } else { sy };
                        let lz = ((bits as u64) << 24).leading_zeros() as i32;
                        let count = (lz - 9).clamp(-8, 31);
                        let res = (count as i64) << 16;
                        self.write_reg40(dz, res, false);
                        if upd_dsr {
                            self.update_dsr(res, false, false, true, false, false);
                        }
                    }
                }
                _ => {}
            }
            return;
        }

        // 11xx: PNEG (0xC9..0xCB Sx / 0xE9..0xEB Sy), PCOPY (0xD9..0xDB Sx / 0xF9..0xFB Sy),
        //       PSTS MACH/MACL (0xCD..0xCF / 0xDD..0xDF), PLDS MACH/MACL (0xED..0xEF / 0xFD..0xFF)
        let op_hi = (op2 >> 10) & 0x0F;
        let cond = (op2 >> 8) & 0x03;
        if cond == 0 {
            return;
        }
        let xx = ((op2 >> 6) & 3) as u8;
        let yy = ((op2 >> 4) & 3) as u8;
        let dz = (op2 & 0xF) as u8;
        let dc = (src.dsr & DSR_DC) != 0;
        if (cond == 2 && !dc) || (cond == 3 && dc) {
            return;
        }
        let upd_dsr = cond < 2;
        match op_hi {
            0x2 => {
                // 0xC9..0xCB: PNEG Sx, Dz (borrow is 32-bit `(sx as u32) != 0`, verified on SH7305 silicon)
                let sx = src.read_sx(xx);
                let res = -sx;
                self.write_reg40(dz, res, sat);
                if upd_dsr {
                    self.update_dsr(res, (sx as u32) != 0, false, true, false, sat);
                }
            }
            0x3 => {
                // 0xCD..0xCF: PSTS MACH, Dz
                self.write_reg32(dz, *mach);
            }
            0x6 => {
                // 0xD9..0xDB: PCOPY Sx, Dz
                let sx = src.read_sx(xx);
                self.write_reg40(dz, sx, sat);
                if upd_dsr {
                    self.update_dsr(sx, false, false, true, false, sat);
                }
            }
            0x7 => {
                // 0xDD..0xDF: PSTS MACL, Dz
                self.write_reg32(dz, *macl);
            }
            0xA => {
                // 0xE9..0xEB: PNEG Sy, Dz (borrow is 32-bit `(sy as u32) != 0`)
                let sy = src.read_sy(yy);
                let res = -sy;
                self.write_reg40(dz, res, sat);
                if upd_dsr {
                    self.update_dsr(res, (sy as u32) != 0, false, true, false, sat);
                }
            }
            0xB => {
                // 0xED..0xEF: PLDS Dz, MACH
                if let Some(v) = src.read_reg32(dz) {
                    *mach = v;
                }
            }
            0xE => {
                // 0xF9..0xFB: PCOPY Sy, Dz
                let sy = src.read_sy(yy);
                self.write_reg40(dz, sy, sat);
                if upd_dsr {
                    self.update_dsr(sy, false, false, true, false, sat);
                }
            }
            0xF => {
                // 0xFD..0xFF: PLDS Dz, MACL
                if let Some(v) = src.read_reg32(dz) {
                    *macl = v;
                }
            }
            _ => {}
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

    #[test]
    fn dsp_silicon_verified_saturation_dsr_and_shifts() {
        // 1. SR.S=1 saturates ALL destinations (including A0) to 32-bit and clears DSR.V
        let mut dsp = Dsp {
            x0: 0x7000_0000,
            y0: 0x7000_0000,
            ..Default::default()
        };
        dsp.exec_alu(0xB107, SR_S); // PADD X0, Y0, A0
        assert_eq!(dsp.a0_lo(), 0x7FFF_FFFF);
        assert_eq!(dsp.a0g(), 0x00);
        assert_eq!(dsp.dsr & 0xF1, DSR_GT); // V=0 when saturated

        // 2. PADDC/PSUBC always write carry/borrow to DC regardless of DSR.CS
        dsp.dsr = 5 << 1; // CS=5 (GE)
        dsp.x0 = 0x0002_0000;
        dsp.y0 = 0x0001_0000;
        dsp.exec_alu(0xA007, 0); // PSUBC X0, Y0, A0 -> +0x10000 (GT=1, borrow=0)
        assert_eq!(dsp.dsr & DSR_DC, 0); // DC=borrow=0 despite CS=5 & GT=1

        // 3. Logic/shift ops clear both GT (CS=4) and GE (CS=5)
        dsp.dsr = 5 << 1; // CS=5 (GE)
        dsp.x0 = 0x0003_0000;
        dsp.y0 = 0xFFF0_0000; // -16 -> shifts to 0 (Z=1)
        dsp.exec_alu(0x8107, 0); // PSHL X0, Y0, A0
        assert_eq!(dsp.a0_lo(), 0);
        assert_eq!(dsp.dsr & 0xF1, DSR_Z); // Z=1, DC=0 despite CS=5

        // 4. PSHA register shift count clamps left shift at 32 (A1G gets low byte)
        dsp.x0 = 0x0EA3_7F17;
        dsp.y0 = 0xBBB4_355E; // sy7=0x34 (+52 -> clamped to 32)
        dsp.exec_alu(0x9105, 0); // PSHA X0, Y0, A1
        assert_eq!(dsp.a1_lo(), 0x0000_0000);
        assert_eq!(dsp.a1g(), 0x17);
        assert_ne!(dsp.dsr & DSR_V, 0);

        // 5. PSHL register undocumented range 0x20..0x2F uses sign fill << (k-32)
        dsp.x0 = 0x8234_5678;
        dsp.y0 = 0x0023_0000; // k=0x23 -> 0xFFFF << 3 = 0xFFF8
        dsp.exec_alu(0x8107, 0);
        assert_eq!(dsp.a0_lo(), 0xFFF8_0000);

        // 6. PDEC borrow & PINC carry set DC when CS=0
        dsp.dsr = 0;
        dsp.x0 = 0x0000_0001;
        dsp.exec_alu(0x8908, 0); // PDEC X0, X0 -> 0xFFFF_0000, borrow=1
        assert_eq!(dsp.x0, 0xFFFF_0000);
        assert_eq!(dsp.dsr & 0xF1, DSR_N | DSR_DC);
    }

    #[test]
    fn dsp_movs_and_xy_modulo_transfers() {
        let mut bus = Bus::new();
        let mut dsp = Dsp::default();
        let mut r = [0u32; 16];

        // MOVS.L X0, @R4+ (0xF48B) then MOVS.L @R4+, A0 (0xF47A)
        dsp.x0 = 0x89AB_CDEF;
        r[4] = 0xA800_0100;
        dsp.exec_movs(0xF48B, &mut r, &mut bus).unwrap();
        assert_eq!(r[4], 0xA800_0104);
        assert_eq!(bus.read32(0xA800_0100).unwrap(), 0x89AB_CDEF);

        r[4] = 0xA800_0100;
        dsp.exec_movs(0xF47A, &mut r, &mut bus).unwrap();
        assert_eq!(dsp.a0_lo(), 0x89AB_CDEF);
        assert_eq!(dsp.a0g(), 0xFF); // auto sign-extended into guard bits

        // MOVS.W @-R5, A0G (0xF5F0) and MOVS.W A0G, @R5+R8 (0xF5FD)
        bus.write16(0xA800_0200, 0x00FE).unwrap();
        r[5] = 0xA800_0202;
        r[8] = 6;
        dsp.exec_movs(0xF5F0, &mut r, &mut bus).unwrap();
        assert_eq!(r[5], 0xA800_0200);
        assert_eq!(dsp.a0g(), 0xFE);
        dsp.exec_movs(0xF5FD, &mut r, &mut bus).unwrap();
        assert_eq!(r[5], 0xA800_0206);
        assert_eq!(bus.read16(0xA800_0200).unwrap(), 0xFFFE); // sign-extended 8->16

        // Unused ds code (0) is a NOP that does not modify address register
        let prev_r4 = r[4];
        dsp.exec_movs(0xF408, &mut r, &mut bus).unwrap();
        assert_eq!(r[4], prev_r4);

        // MOVX.W / MOVY.W with modulo addressing (SR.DMX | SR.DMY)
        bus.write16(0xE500_7000, 0x1010).unwrap();
        bus.write16(0xE500_7002, 0x2020).unwrap();
        bus.write16(0xE501_7000, 0x3030).unwrap();
        bus.write16(0xE501_7002, 0x4040).unwrap();
        r[4] = 0xE500_7000;
        r[6] = 0xE501_7000;
        let mod_reg = (0x7002u32 << 16) | 0x7000u32; // end=0x7002, start=0x7000
        let sr_mod = SR_DMX | SR_DMY;
        // Step 1: loads 0x7000 -> advances to 0x7002
        dsp.exec_xy_transfer(0xF00A, &mut r, sr_mod, mod_reg, &mut bus)
            .unwrap();
        assert_eq!((dsp.x0, dsp.y0), (0x1010_0000, 0x3030_0000));
        assert_eq!((r[4], r[6]), (0xE500_7002, 0xE501_7002));
        // Step 2: loads 0x7002 (== mod_end) -> wraps back to 0x7000
        dsp.exec_xy_transfer(0xF00A, &mut r, sr_mod, mod_reg, &mut bus)
            .unwrap();
        assert_eq!((dsp.x0, dsp.y0), (0x2020_0000, 0x4040_0000));
        assert_eq!((r[4], r[6]), (0xE500_7000, 0xE501_7000));

        // Out-of-range X/Y bus reads return 0 without faulting
        r[4] = 0xA800_0000;
        r[6] = 0xA800_0000;
        dsp.exec_xy_transfer(0xF005, &mut r, 0, 0, &mut bus)
            .unwrap();
        assert_eq!((dsp.x0, dsp.y0), (0, 0));
    }

    #[test]
    fn dsp_conditional_dct_dcf_undocumented_psha_and_pmuls_edge_cases() {
        let mut dsp = Dsp {
            x0: 0x0005_0000,
            y0: 0x0002_0000,
            dsr: DSR_GT, // DC = 0
            ..Default::default()
        };

        // DCT PADD X0, Y0, A0 (0xB207): DC=0 -> skipped
        dsp.exec_alu(0xB207, 0);
        assert_eq!(dsp.a0_lo(), 0);
        assert_eq!(dsp.dsr, DSR_GT);

        // DCF PADD X0, Y0, A0 (0xB307): DC=0 -> executes, MUST NOT modify DSR
        dsp.dsr = DSR_Z; // DC=0, Z=1
        dsp.exec_alu(0xB307, 0);
        assert_eq!(dsp.a0_lo(), 0x0007_0000);
        assert_eq!(dsp.dsr, DSR_Z); // DSR preserved on conditional execution

        // PMULS -32768 * -32768 wraps to 0x8000_0000 when SR.S=0, saturates to 0x7FFF_FFFF when SR.S=1
        dsp.x0 = 0x8000_0000;
        dsp.y0 = 0x8000_0000;
        dsp.exec_alu(0x4000, 0);
        assert_eq!(dsp.m0, 0x8000_0000);
        dsp.exec_alu(0x4000, SR_S);
        assert_eq!(dsp.m0, 0x7FFF_FFFF);

        // Parallel PADD+PMULS (0x7002: M0 = X0*Y0, A0 = X0+Y0; reads all sources before writing)
        // Here du=0 (X0) and dg=M0: X0=0x2000_0000, Y0=0x1000_0000 -> M0=0x0400_0000, X0=0x3000_0000
        dsp.x0 = 0x2000_0000;
        dsp.y0 = 0x1000_0000;
        dsp.exec_alu(0x7000, 0);
        assert_eq!(dsp.m0, 0x0400_0000);
        assert_eq!(dsp.x0, 0x3000_0000);

        // Undocumented PSHA Sy[22:21]==0b10 (0x44 -> left shift by 4, suppresses V and SR.S saturation)
        dsp.x0 = 0x4000_0000;
        dsp.y0 = 0x0044_0000; // sy7 = 0x44 (0b100_0100)
        dsp.dsr = 0;
        dsp.exec_alu(0x9107, SR_S); // PSHA X0, Y0, A0 with SR.S=1
        assert_eq!(dsp.a0_lo(), 0x0000_0000);
        assert_eq!(dsp.a0g(), 0x04); // NOT saturated to 0x7FFF_FFFF!
        assert_eq!(dsp.dsr & DSR_V, 0); // V suppressed

        // Undocumented PSHA Sy[22:21]==0b10 DSR.N depends on SR.S:
        // SR.S=0 -> res40 < 0; SR.S=1 -> sx < 0 (even when res40 wraps sign or shifts to 0).
        dsp.x0 = 0x7FFF_FFFF; // sx > 0
        dsp.y0 = 0xF6CF_DA69; // sy7 = 0x4F (s=15) -> res40 = 0xFF_FFFF_8000 (< 0)
        dsp.dsr = 0x0A;
        dsp.exec_alu(0x910B, 0); // SR.S=0 -> N=1 from res40 < 0
        assert_eq!(dsp.dsr, 0x2A);
        dsp.dsr = 0x0A;
        dsp.exec_alu(0x910B, SR_S); // SR.S=1 -> N=0 from sx < 0
        assert_eq!(dsp.dsr, 0x0A);

        dsp.x0 = 0x8000_0000; // sx < 0
        dsp.y0 = 0x0049_0000; // sy7 = 0x49 (s=9) -> res40 = 0
        dsp.dsr = 0;
        dsp.exec_alu(0x9107, 0); // SR.S=0 -> Z=1, N=0
        assert_eq!(dsp.dsr & 0xF1, DSR_Z);
        dsp.dsr = 0;
        dsp.exec_alu(0x9107, SR_S); // SR.S=1 -> Z=1 AND N=1
        assert_eq!(dsp.dsr & 0xF1, DSR_Z | DSR_N);

        // Undocumented PSHA Sy[22:21]==0b10 overflow/saturation unit checks `sx >> (32 - s)`:
        // A1 = 0x02_0000_0001 overflows i32 after >> 2 (sy7=0x5E) but fits after >> 3 (sy7=0x5D).
        dsp.set_a1(0x0000_0001);
        dsp.set_a1g(0x02);
        dsp.y0 = 0x005E_0000; // s=30, r=2 -> (sx >> 2) = 0x00_8000_0000 > i32::MAX
        dsp.dsr = 0;
        dsp.exec_alu(0x91CB, SR_S); // PSHA A1, Y0, Y1 with SR.S=1 -> saturates!
        assert_eq!(dsp.y1, 0x7FFF_FFFF);
        assert_eq!(dsp.dsr & DSR_V, 0);
        dsp.dsr = 0;
        dsp.exec_alu(0x91CB, 0); // SR.S=0 -> left-shifted output + DSR.V=1
        assert_eq!(dsp.y1, 0x4000_0000);
        assert_eq!(dsp.dsr & DSR_V, DSR_V);

        dsp.y0 = 0x005D_0000; // s=29, r=3 -> (sx >> 3) = 0x00_4000_0000 <= i32::MAX
        dsp.dsr = 0;
        dsp.exec_alu(0x91CB, SR_S); // no overflow -> no saturation
        assert_eq!(dsp.y1, 0x2000_0000);
        dsp.dsr = 0;
        dsp.exec_alu(0x91CB, 0);
        assert_eq!(dsp.dsr & DSR_V, 0);

        // Logic ops (POR) zero-extend into guard bits even when bit 31 is set
        dsp.a0 = -1;
        dsp.x0 = 0x8000_1234;
        dsp.y0 = 0x0001_5678;
        dsp.exec_alu(0xB507, 0); // POR X0, Y0, A0
        assert_eq!(dsp.a0_lo(), 0x8001_0000);
        assert_eq!(dsp.a0g(), 0x00); // zero-extended, not 0xFF

        // PDMSB counts redundant sign bits (0x4000_0000 -> 0 redundant sign bits -> 0)
        dsp.x0 = 0x0800_0000; // 3 redundant sign bits below bit 31
        dsp.exec_alu(0x9D07, 0); // PDMSB X0, A0
        assert_eq!(dsp.a0_lo(), 3 << 16);
    }

    #[test]
    fn dsp_parallel_conflict_and_extended_alu_ops() {
        // 1. Parallel XY + ALU conflict priority (verified live on SH7305 silicon):
        //    Unconditional ALU wins over XY load; false DCF lets XY load win.
        let mut bus = Bus::new();
        bus.write32(0xE500_7000, 0x5555_6666).unwrap();
        let mut dsp = Dsp {
            x0: 0x0001_0000,
            y0: 0x0002_0000,
            dsr: DSR_DC,
            ..Default::default()
        };
        let mut r = [0u32; 16];
        r[4] = 0xE500_7000;
        let (mut mach, mut macl) = (0x1234_5678u32, 0x9ABC_DEF0u32);

        // Unconditional PADD X0, Y0, X0 (0xB108) + MOVX.W @R4, X0 (0xF804) -> ALU wins (0x0003_0000)
        let pre = dsp;
        dsp.exec_xy_transfer(0xF804, &mut r, 0, 0, &mut bus)
            .unwrap();
        dsp.exec_alu_with_inputs(&pre, 0xB108, 0, &mut mach, &mut macl);
        assert_eq!(dsp.x0, 0x0003_0000);

        // False DCF PADD X0, Y0, X0 (0xB308) with DC=1 + MOVX.W @R4, X0 -> XY load wins (0x5555_0000)
        dsp.x0 = 0x0001_0000;
        dsp.dsr = DSR_DC;
        let pre = dsp;
        dsp.exec_xy_transfer(0xF804, &mut r, 0, 0, &mut bus)
            .unwrap();
        dsp.exec_alu_with_inputs(&pre, 0xB308, 0, &mut mach, &mut macl);
        assert_eq!(dsp.x0, 0x5555_0000);

        // 2. MOVX+MOVY atomicity: odd YRAM address faults without mutating X0 or R4
        r[4] = 0xE500_7000;
        r[6] = 0xE501_7001; // odd YRAM address
        dsp.x0 = 0xAAAA_BBBB;
        let err = dsp.exec_xy_transfer(0xF00A, &mut r, 0, 0, &mut bus);
        assert!(matches!(
            err,
            Err(BusError::AddressError {
                addr: 0xE501_7001,
                is_write: false
            })
        ));
        assert_eq!(dsp.x0, 0xAAAA_BBBB);
        assert_eq!(r[4], 0xE500_7000);

        // 3. Extended SH4AL-DSP ALU ops: PMULS -> A0/A1, PCMP, PRND, PSWAP, PNEG Sy, PCOPY Sy, PSTS/PLDS
        dsp.x0 = 0x4000_0000;
        dsp.y0 = 0x2000_0000;
        dsp.a0 = 0;
        dsp.exec_alu(0x4008, 0); // PMULS X0, Y0, A0 (gg=2 -> A0)
        assert_eq!(dsp.a0_lo(), 0x1000_0000);

        // Verified on SH7305 silicon: PMULS -32768 * -32768 -> A1 with SR.S=0 is +0x00_8000_0000 (A1G=0x00)
        dsp.set_a1(0x8000_0000);
        dsp.exec_alu(0x4F0C, 0); // PMULS A1, A1, A1 (ee=3, ff=3, dg=3)
        assert_eq!(dsp.a1_lo(), 0x8000_0000);
        assert_eq!(dsp.a1g(), 0x00);

        // Verified on SH7305 silicon: PNEG borrow (CS=0 -> DC) tests 32-bit low word `(sx as u32) != 0`, not guard bits
        dsp.set_a0(0x0000_0000);
        dsp.set_a0g(0x4B);
        dsp.dsr = DSR_DC; // CS=0, DC=1
        dsp.exec_alu(0xC98E, SR_S); // PNEG A0, M1
        assert_eq!(dsp.dsr & DSR_DC, 0);

        dsp.x0 = 0x0005_0000;
        dsp.y0 = 0x0008_0000;
        dsp.a0 = 0x1111_2222;
        dsp.dsr = 0;
        dsp.exec_alu(0x8407, 0); // dz!=0 is NOP on SH7305 silicon
        assert_eq!(dsp.dsr, 0);
        dsp.exec_alu(0x8400, 0); // PCMP X0, Y0 (dz=0) -> updates DSR (N=1), does NOT overwrite A0
        assert_eq!(dsp.a0_lo(), 0x1111_2222);
        assert_ne!(dsp.dsr & DSR_N, 0);

        dsp.x0 = 0x0001_8000;
        dsp.exec_alu(0x9807, 0); // PRND X0, A0 -> 0x0002_0000
        assert_eq!(dsp.a0_lo(), 0x0002_0000);

        dsp.dsr = 4 << 1; // CS=4 (GT)
        dsp.x0 = 0x1234_5678;
        dsp.exec_alu(0x9D17, 0); // PSWAP X0, A0 -> 0x5678_1234 (sets GT & DC on silicon)
        assert_eq!(dsp.a0_lo(), 0x5678_1234);
        assert_eq!(dsp.dsr & (DSR_GT | DSR_DC), DSR_GT | DSR_DC);

        dsp.y0 = 0x0003_0000;
        dsp.exec_alu(0xE907, 0); // PNEG Y0, A0 -> -0x0003_0000
        assert_eq!(dsp.a0_lo(), 0xFFFD_0000);
        dsp.exec_alu(0xF907, 0); // PCOPY Y0, A0 -> 0x0003_0000
        assert_eq!(dsp.a0_lo(), 0x0003_0000);

        let pre = dsp;
        dsp.exec_alu_with_inputs(&pre, 0xCD07, 0, &mut mach, &mut macl); // PSTS MACH, A0
        assert_eq!(dsp.a0_lo(), 0x1234_5678);
        let pre = dsp;
        dsp.exec_alu_with_inputs(&pre, 0xDD05, 0, &mut mach, &mut macl); // PSTS MACL, A1
        assert_eq!(dsp.a1_lo(), 0x9ABC_DEF0);
        dsp.x1 = 0xDEAD_BEEF;
        let pre = dsp;
        dsp.exec_alu_with_inputs(&pre, 0xED09, 0, &mut mach, &mut macl); // PLDS X1, MACH
        assert_eq!(mach, 0xDEAD_BEEF);
        let pre = dsp;
        dsp.exec_alu_with_inputs(&pre, 0xFD09, 0, &mut mach, &mut macl); // PLDS X1, MACL
        assert_eq!(macl, 0xDEAD_BEEF);
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    const MIN_40: i64 = -(1i64 << 39);
    const MAX_40: i64 = (1i64 << 39) - 1;

    fn any_canonical_dsp() -> Dsp {
        let a0 = Dsp::sext40(kani::any());
        let a1 = Dsp::sext40(kani::any());
        Dsp {
            a0,
            a1,
            x0: kani::any(),
            x1: kani::any(),
            y0: kani::any(),
            y1: kani::any(),
            m0: kani::any(),
            m1: kani::any(),
            dsr: kani::any(),
        }
    }

    #[kani::proof]
    fn verify_sext40_bounds_and_idempotence() {
        let v: i64 = kani::any();
        let s = Dsp::sext40(v);
        assert!((MIN_40..=MAX_40).contains(&s));
        assert_eq!(Dsp::sext40(s), s);
        assert_eq!((s as u64) & 0xFF_FFFF_FFFF, (v as u64) & 0xFF_FFFF_FFFF);
    }

    #[kani::proof]
    fn verify_acc_guard_roundtrip_and_sign_ext() {
        let mut dsp = Dsp::default();
        let lo: u32 = kani::any();
        let g: u8 = kani::any();

        dsp.set_a0(lo);
        assert_eq!(dsp.a0_lo(), lo);
        assert_eq!(dsp.a0g(), if (lo as i32) < 0 { 0xFF } else { 0x00 });
        assert_eq!(dsp.a0, Dsp::sext40(dsp.a0));

        dsp.set_a0g(g);
        assert_eq!(dsp.a0_lo(), lo);
        assert_eq!(dsp.a0g(), g);
        assert_eq!(dsp.a0, Dsp::sext40(dsp.a0));

        dsp.set_a1(lo);
        assert_eq!(dsp.a1_lo(), lo);
        assert_eq!(dsp.a1g(), if (lo as i32) < 0 { 0xFF } else { 0x00 });
        dsp.set_a1g(g);
        assert_eq!(dsp.a1_lo(), lo);
        assert_eq!(dsp.a1g(), g);
        assert_eq!(dsp.a1, Dsp::sext40(dsp.a1));
    }

    #[kani::proof]
    fn verify_write_reg40_saturation_and_40bit_invariant() {
        let mut dsp = any_canonical_dsp();
        let code: u8 = kani::any();
        let val: i64 = kani::any();
        let sat: bool = kani::any();

        dsp.write_reg40(code, val, sat);

        assert_eq!(dsp.a0, Dsp::sext40(dsp.a0));
        assert_eq!(dsp.a1, Dsp::sext40(dsp.a1));

        if sat {
            match code & 0xF {
                0x5 => {
                    assert!((i32::MIN as i64..=i32::MAX as i64).contains(&dsp.a1));
                    assert_eq!(dsp.a1, dsp.a1_lo() as i32 as i64);
                }
                0x7 => {
                    assert!((i32::MIN as i64..=i32::MAX as i64).contains(&dsp.a0));
                    assert_eq!(dsp.a0, dsp.a0_lo() as i32 as i64);
                }
                _ => {}
            }
        }
    }

    #[kani::proof]
    fn verify_exec_alu_all_opcodes_safe_and_preserves_invariants() {
        let mut dsp = any_canonical_dsp();
        let old_dsr = dsp.dsr;
        let op2: u16 = kani::any();
        let sr: u32 = kani::any();

        dsp.exec_alu(op2, sr);

        // Accumulators remain canonical 40-bit signed values for every opcode and operand.
        assert_eq!(dsp.a0, Dsp::sext40(dsp.a0));
        assert_eq!(dsp.a1, Dsp::sext40(dsp.a1));

        // Reserved/CS bits outside 0xF1 in DSR are never modified.
        assert_eq!(dsp.dsr & !0xF1, old_dsr & !0xF1);

        // Conditional DCT/DCF instructions (top2 >= 2, cond >= 2) never modify DSR.
        let top2 = (op2 >> 14) & 3;
        let cond = (op2 >> 8) & 3;
        if top2 >= 2 && cond >= 2 {
            assert_eq!(dsp.dsr, old_dsr);
        }

        // Whenever DSR is updated in saturation mode (SR.S=1), DSR.V is always 0.
        if (sr & SR_S) != 0 && dsp.dsr != old_dsr {
            assert_eq!(dsp.dsr & DSR_V, 0);
        }
    }

    #[kani::proof]
    fn verify_modulo_addressing_bounds() {
        let addr: u32 = kani::any();
        let delta: u32 = kani::any();
        let mod_reg: u32 = kani::any();
        let modulo: bool = kani::any();

        let next = Dsp::step_modulo_addr(addr, delta, mod_reg, modulo);
        let mod_start = mod_reg & 0xFFFF;
        let mod_end = (mod_reg >> 16) & 0xFFFF;

        if modulo && (addr & 0xFFFF) == mod_end {
            assert_eq!(next & 0xFFFF_0000, addr & 0xFFFF_0000);
            assert_eq!(next & 0xFFFF, mod_start);
        } else {
            assert_eq!(next, addr.wrapping_add(delta));
        }
    }
}
