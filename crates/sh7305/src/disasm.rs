//! SH-4A & SH4AL-DSP instruction disassembler for the debugger UI.

use crate::bus::Bus;
use crate::debug::{CASIO_SYSCALL_DISPATCH, casio_syscall_name};

/// Structured disassembled instruction with raw words, byte length, and annotations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisasmLine {
    pub addr: u32,
    pub op1: u16,
    pub op2: Option<u16>,
    pub len: u8,
    pub mapped: bool,
    pub text: String,
    pub comment: String,
    pub has_delay_slot: bool,
}

/// Returns true if `op` is the first 16-bit halfword of a 32-bit SH4AL-DSP instruction (`0xF800..=0xFFFF`).
#[inline]
pub fn is_dsp32(op: u16) -> bool {
    (op & 0xF800) == 0xF800
}

/// Returns true if `op` executes the following instruction in a branch delay slot.
#[inline]
pub fn is_delayed_branch(op: u16) -> bool {
    matches!(op, 0x000B | 0x002B) // rts, rte
        || matches!(op >> 12, 0xA | 0xB) // bra, bsr
        || matches!(op >> 8, 0x8D | 0x8F) // bt/s, bf/s
        || ((op & 0xF0FF) == 0x0003 || (op & 0xF0FF) == 0x0023) // bsrf, braf
        || ((op & 0xF0FF) == 0x400B || (op & 0xF0FF) == 0x402B) // jsr, jmp
}

/// If `op` is a subroutine call or trap (`bsr`, `bsrf`, `jsr`, `trapa`), returns the byte offset
/// from `pc` to the instruction executed when the call returns (used by Step Over).
#[inline]
pub fn call_return_offset(op: u16) -> Option<u32> {
    if (op >> 12) == 0xB // bsr
        || (op & 0xF0FF) == 0x0003 // bsrf
        || (op & 0xF0FF) == 0x400B
    // jsr
    {
        Some(4)
    } else if (op >> 8) == 0xC3 {
        // trapa #imm
        Some(2)
    } else {
        None
    }
}

/// Disassembles one instruction at `pc`, reading 2 or 4 bytes from `bus` and resolving literal pools.
pub fn disassemble_at_bus(bus: &Bus, pc: u32) -> DisasmLine {
    let Some(op1) = bus.peek16_checked(pc) else {
        return DisasmLine {
            addr: pc,
            op1: 0,
            op2: None,
            len: 2,
            mapped: false,
            text: "<unmapped>".into(),
            comment: String::new(),
            has_delay_slot: false,
        };
    };

    if is_dsp32(op1) {
        let op2 = bus.peek16_checked(pc.wrapping_add(2));
        let text = match op2 {
            Some(w2) => disassemble_dsp32(op1, w2),
            None => format!("dsp32 0x{op1:04X} <unmapped>"),
        };
        return DisasmLine {
            addr: pc,
            op1,
            op2,
            len: 4,
            mapped: true,
            text,
            comment: String::new(),
            has_delay_slot: false,
        };
    }

    let text = disassemble(op1, pc);
    let comment = match op1 >> 12 {
        0xD => {
            let disp = (op1 & 0xFF) as u32;
            let lit_addr = (pc.wrapping_add(4) & !3).wrapping_add(disp * 4);
            match bus.peek32_checked(lit_addr) {
                Some(CASIO_SYSCALL_DISPATCH) => {
                    let paired = peek_r0_imm(bus, pc.wrapping_add(2))
                        .or_else(|| peek_r0_imm(bus, pc.wrapping_sub(2)))
                        .and_then(casio_syscall_name);
                    match paired {
                        Some(name) => format!("=0x{CASIO_SYSCALL_DISPATCH:08X} (syscall: {name})"),
                        None => format!("=0x{CASIO_SYSCALL_DISPATCH:08X} (syscall)"),
                    }
                }
                Some(val) => {
                    let is_r0 = ((op1 >> 8) & 0xF) == 0;
                    if is_r0
                        && (loads_syscall_dispatch(bus, pc.wrapping_sub(2))
                            || loads_syscall_dispatch(bus, pc.wrapping_add(2)))
                        && let Some(name) = casio_syscall_name(val)
                    {
                        format!("=0x{val:08X} ({name})")
                    } else {
                        format!("=0x{val:08X}")
                    }
                }
                None => "=<unmapped>".into(),
            }
        }
        0x9 => {
            let disp = (op1 & 0xFF) as u32;
            let lit_addr = pc.wrapping_add(4).wrapping_add(disp * 2);
            match bus.peek16_checked(lit_addr) {
                Some(val) => {
                    let is_r0 = ((op1 >> 8) & 0xF) == 0;
                    if is_r0
                        && (loads_syscall_dispatch(bus, pc.wrapping_sub(2))
                            || loads_syscall_dispatch(bus, pc.wrapping_add(2)))
                        && let Some(name) = casio_syscall_name(val as u32)
                    {
                        format!("=0x{val:04X} ({name})")
                    } else {
                        format!("=0x{val:04X}")
                    }
                }
                None => "=<unmapped>".into(),
            }
        }
        0xC if ((op1 >> 8) & 0xF) == 0x7 => {
            let disp = (op1 & 0xFF) as u32;
            let target = (pc.wrapping_add(4) & !3).wrapping_add(disp * 4);
            format!("-> 0x{target:08X}")
        }
        _ => String::new(),
    };

    DisasmLine {
        addr: pc,
        op1,
        op2: None,
        len: 2,
        mapped: true,
        text,
        comment,
        has_delay_slot: is_delayed_branch(op1),
    }
}

/// If the instruction at `pc` loads a constant into `r0` (`mov.l`, `mov.w`, or `mov #imm`),
/// returns that constant value (used to identify Casio syscall trampoline IDs).
fn peek_r0_imm(bus: &Bus, pc: u32) -> Option<u32> {
    let op = bus.peek16_checked(pc)?;
    match op >> 8 {
        0xD0 => {
            let lit = (pc.wrapping_add(4) & !3).wrapping_add(((op & 0xFF) as u32) * 4);
            bus.peek32_checked(lit)
        }
        0x90 => {
            let lit = pc.wrapping_add(4).wrapping_add(((op & 0xFF) as u32) * 2);
            bus.peek16_checked(lit).map(|v| (v as i16) as i32 as u32)
        }
        0xE0 => Some(((op & 0xFF) as i8) as i32 as u32),
        _ => None,
    }
}

/// Returns true if the instruction at `pc` is `mov.l @(disp,pc), rN` loading `0x8001_0070`.
fn loads_syscall_dispatch(bus: &Bus, pc: u32) -> bool {
    let Some(op) = bus.peek16_checked(pc) else {
        return false;
    };
    if (op >> 12) != 0xD {
        return false;
    }
    let lit = (pc.wrapping_add(4) & !3).wrapping_add(((op & 0xFF) as u32) * 4);
    bus.peek32_checked(lit) == Some(CASIO_SYSCALL_DISPATCH)
}

fn dsp_reg_name(code: u8) -> &'static str {
    match code & 0xF {
        0x5 => "a1",
        0x7 => "a0",
        0x8 => "x0",
        0x9 => "x1",
        0xA => "y0",
        0xB => "y1",
        0xC => "m0",
        0xD => "a1g",
        0xE => "m1",
        0xF => "a0g",
        _ => "dsp?",
    }
}

fn dsp_sx_name(xx: u8) -> &'static str {
    match xx & 3 {
        0 => "x0",
        1 => "x1",
        2 => "a0",
        _ => "a1",
    }
}

fn dsp_sy_name(yy: u8) -> &'static str {
    match yy & 3 {
        0 => "y0",
        1 => "y1",
        2 => "m0",
        _ => "m1",
    }
}

fn dsp_se_name(ee: u8) -> &'static str {
    match ee & 3 {
        0 => "x0",
        1 => "x1",
        2 => "y0",
        _ => "a1",
    }
}

fn dsp_sf_name(ff: u8) -> &'static str {
    match ff & 3 {
        0 => "y0",
        1 => "y1",
        2 => "x0",
        _ => "a1",
    }
}

fn disassemble_xy(op: u16) -> String {
    let ix = (op >> 2) & 3;
    let iy = op & 3;
    let ax = if (op & (1 << 9)) != 0 { 5 } else { 4 };
    let ay = if (op & (1 << 8)) != 0 { 7 } else { 6 };
    let da = (op >> 6) & 3;
    let x_st = (op & (1 << 5)) != 0;
    let y_st = (op & (1 << 4)) != 0;

    let x_part = match ix {
        0 => None,
        _ => {
            let ea = match ix {
                1 => format!("@r{ax}"),
                2 => format!("@r{ax}+"),
                _ => format!("@r{ax}+r8"),
            };
            if x_st {
                let src = if (da & 2) != 0 { "a1" } else { "a0" };
                Some(format!("movx.w {src}, {ea}"))
            } else {
                let dst = if (da & 2) != 0 { "x1" } else { "x0" };
                Some(format!("movx.w {ea}, {dst}"))
            }
        }
    };
    let y_part = match iy {
        0 => None,
        _ => {
            let ea = match iy {
                1 => format!("@r{ay}"),
                2 => format!("@r{ay}+"),
                _ => format!("@r{ay}+r9"),
            };
            if y_st {
                let src = if (da & 1) != 0 { "a1" } else { "a0" };
                Some(format!("movy.w {src}, {ea}"))
            } else {
                let dst = if (da & 1) != 0 { "y1" } else { "y0" };
                Some(format!("movy.w {ea}, {dst}"))
            }
        }
    };
    match (x_part, y_part) {
        (Some(x), Some(y)) => format!("{x} ; {y}"),
        (Some(x), None) => x,
        (None, Some(y)) => y,
        (None, None) => "nopx ; nopy".into(),
    }
}

fn disassemble_dsp_alu(op2: u16) -> String {
    if op2 == 0x0000 {
        return "pnop".into();
    }
    let top2 = (op2 >> 14) & 3;
    if top2 == 1 {
        let sub_op = (op2 >> 12) & 3;
        let se = dsp_se_name(((op2 >> 10) & 3) as u8);
        let sf = dsp_sf_name(((op2 >> 8) & 3) as u8);
        let sx = dsp_sx_name(((op2 >> 6) & 3) as u8);
        let sy = dsp_sy_name(((op2 >> 4) & 3) as u8);
        let dg = match (op2 >> 2) & 3 {
            0 => "m0",
            1 => "m1",
            2 => "a0",
            _ => "a1",
        };
        let du = match op2 & 3 {
            0 => "x0",
            1 => "y0",
            2 => "a0",
            _ => "a1",
        };
        return match sub_op {
            0 => format!("pmuls {se}, {sf}, {dg}"),
            2 => format!("psub {sx}, {sy}, {du} ; pmuls {se}, {sf}, {dg}"),
            3 => format!("padd {sx}, {sy}, {du} ; pmuls {se}, {sf}, {dg}"),
            _ => format!("dsp.alu 0x{op2:04X}"),
        };
    }
    if top2 == 0 {
        let dz = dsp_reg_name((op2 & 0xF) as u8);
        let imm = (((op2 >> 4) & 0x7F) as i8) << 1 >> 1;
        let mnem = if (op2 & 0x1000) != 0 { "psha" } else { "pshl" };
        return format!("{mnem} #{imm}, {dz}");
    }

    let op_hi = (op2 >> 10) & 0x0F;
    let cond = (op2 >> 8) & 3;
    let cond_pfx = match cond {
        2 => "dct ",
        3 => "dcf ",
        _ => "",
    };
    let xx = ((op2 >> 6) & 3) as u8;
    let yy = ((op2 >> 4) & 3) as u8;
    let sx = dsp_sx_name(xx);
    let sy = dsp_sy_name(yy);
    let dz = dsp_reg_name((op2 & 0xF) as u8);

    if top2 == 2 {
        return match op_hi {
            0x0 => format!("{cond_pfx}pshl {sx}, {sy}, {dz}"),
            0x1 => {
                if cond == 0 {
                    format!("pcmp {sx}, {sy}")
                } else {
                    format!("{cond_pfx}psub {sy}, {sx}, {dz}")
                }
            }
            0x2 => {
                if cond == 0 {
                    format!("pabs {sx}, {dz}")
                } else {
                    format!("{cond_pfx}pdec {sx}, {dz}")
                }
            }
            0x3 => format!("{cond_pfx}pclr {dz}"),
            0x4 => format!("{cond_pfx}psha {sx}, {sy}, {dz}"),
            0x5 => format!("{cond_pfx}pand {sx}, {sy}, {dz}"),
            0x6 => {
                if cond == 0 {
                    format!("prnd {sx}, {dz}")
                } else {
                    format!("{cond_pfx}pinc {sx}, {dz}")
                }
            }
            0x7 => {
                if yy == 1 {
                    format!("{cond_pfx}pswap {sx}, {dz}")
                } else {
                    format!("{cond_pfx}pdmsb {sx}, {dz}")
                }
            }
            0x8 => {
                if cond == 0 {
                    format!("psubc {sx}, {sy}, {dz}")
                } else {
                    format!("{cond_pfx}psub {sx}, {sy}, {dz}")
                }
            }
            0x9 => format!("{cond_pfx}pxor {sx}, {sy}, {dz}"),
            0xA => {
                if cond == 0 {
                    format!("pabs {sy}, {dz}")
                } else {
                    format!("{cond_pfx}pdec {sy}, {dz}")
                }
            }
            0xC => {
                if cond == 0 {
                    format!("paddc {sx}, {sy}, {dz}")
                } else {
                    format!("{cond_pfx}padd {sx}, {sy}, {dz}")
                }
            }
            0xD => format!("{cond_pfx}por {sx}, {sy}, {dz}"),
            0xE => {
                if cond == 0 {
                    format!("prnd {sy}, {dz}")
                } else {
                    format!("{cond_pfx}pinc {sy}, {dz}")
                }
            }
            0xF => {
                if xx == 1 {
                    format!("{cond_pfx}pswap {sy}, {dz}")
                } else {
                    format!("{cond_pfx}pdmsb {sy}, {dz}")
                }
            }
            _ => format!("dsp.alu 0x{op2:04X}"),
        };
    }

    // top2 == 3
    if cond == 0 {
        return format!("dsp.alu 0x{op2:04X}");
    }
    match op_hi {
        0x2 => format!("{cond_pfx}pneg {sx}, {dz}"),
        0x3 => format!("{cond_pfx}psts mach, {dz}"),
        0x6 => format!("{cond_pfx}pcopy {sx}, {dz}"),
        0x7 => format!("{cond_pfx}psts macl, {dz}"),
        0xA => format!("{cond_pfx}pneg {sy}, {dz}"),
        0xB => format!("{cond_pfx}plds {dz}, mach"),
        0xE => format!("{cond_pfx}pcopy {sy}, {dz}"),
        0xF => format!("{cond_pfx}plds {dz}, macl"),
        _ => format!("dsp.alu 0x{op2:04X}"),
    }
}

/// Disassembles a 32-bit SH4AL-DSP parallel instruction (`op1` in `0xF800..=0xFFFF`, followed by `op2`).
pub fn disassemble_dsp32(op1: u16, op2: u16) -> String {
    let alu = disassemble_dsp_alu(op2);
    if (op1 & 0x000F) == 0 {
        alu
    } else {
        format!("{alu} ; {}", disassemble_xy(op1))
    }
}

pub fn disassemble(op: u16, pc: u32) -> String {
    let n = (op >> 8) & 0xF;
    let m = (op >> 4) & 0xF;
    let d4 = op & 0xF;
    let d8 = op & 0xFF;
    let s8 = (d8 as i8) as i32;
    let s12 = (((op & 0x0FFF) as i16) << 4) >> 4;

    match op {
        0x0009 => "nop".into(),
        0x000B => "rts".into(),
        0x001B => "sleep".into(),
        0x002B => "rte".into(),
        0x0038 => "ldtlb".into(),
        0x0008 => "clrt".into(),
        0x0018 => "sett".into(),
        0x0028 => "clrmac".into(),
        0x0048 => "clrs".into(),
        0x0058 => "sets".into(),
        0x0088 => "clrdmxy".into(),
        0x0098 => "setdmx".into(),
        0x00C8 => "setdmy".into(),
        0x0019 => "div0u".into(),
        0x00AB => "synco".into(),
        _ => match op >> 12 {
            0x0 => match op & 0xF {
                0x2 => match m {
                    0x0 => format!("stc sr, r{n}"),
                    0x1 => format!("stc gbr, r{n}"),
                    0x2 => format!("stc vbr, r{n}"),
                    0x3 => format!("stc ssr, r{n}"),
                    0x4 => format!("stc spc, r{n}"),
                    0x5 => format!("stc mod, r{n}"),
                    0x6 => format!("stc rs, r{n}"),
                    0x7 => format!("stc re, r{n}"),
                    0x8..=0xF => format!("stc r{}_bank, r{n}", m - 8),
                    _ => format!(".word 0x{op:04X}"),
                },
                0x3 => match m {
                    0x0 => format!("bsrf r{n}"),
                    0x2 => format!("braf r{n}"),
                    0x4 => format!("nop.hint r{n}"),
                    0x6 => format!("movli.l @r{n}, r0"),
                    0x7 => format!("movco.l r0, @r{n}"),
                    0x8 => format!("pref @r{n}"),
                    0x9 => format!("ocbi @r{n}"),
                    0xA => format!("ocbp @r{n}"),
                    0xB => format!("ocbwb @r{n}"),
                    0xC => format!("movca.l r0, @r{n}"),
                    0xD => format!("prefi @r{n}"),
                    0xE => format!("icbi @r{n}"),
                    _ => format!(".word 0x{op:04X}"),
                },
                0x4 => format!("mov.b r{m}, @(r0,r{n})"),
                0x5 => format!("mov.w r{m}, @(r0,r{n})"),
                0x6 => format!("mov.l r{m}, @(r0,r{n})"),
                0x7 => format!("mul.l r{m}, r{n}"),
                0x9 => match m {
                    0x2 => format!("movt r{n}"),
                    _ => format!(".word 0x{op:04X}"),
                },
                0xA => match m {
                    0x0 => format!("sts mach, r{n}"),
                    0x1 => format!("sts macl, r{n}"),
                    0x2 => format!("sts pr, r{n}"),
                    0x3 => format!("stc sgr, r{n}"),
                    0x6 => format!("sts dsr, r{n}"),
                    0x7 => format!("sts a0, r{n}"),
                    0x8 => format!("sts x0, r{n}"),
                    0x9 => format!("sts x1, r{n}"),
                    0xA => format!("sts y0, r{n}"),
                    0xB => format!("sts y1, r{n}"),
                    0xF => format!("stc dbr, r{n}"),
                    _ => format!(".word 0x{op:04X}"),
                },
                0xC => format!("mov.b @(r0,r{m}), r{n}"),
                0xD => format!("mov.w @(r0,r{m}), r{n}"),
                0xE => format!("mov.l @(r0,r{m}), r{n}"),
                0xF => format!("mac.l @r{m}+, @r{n}+"),
                _ => format!(".word 0x{op:04X}"),
            },
            0x1 => format!("mov.l r{m}, @({},r{n})", d4 * 4),
            0x2 => match op & 0xF {
                0x0 => format!("mov.b r{m}, @r{n}"),
                0x1 => format!("mov.w r{m}, @r{n}"),
                0x2 => format!("mov.l r{m}, @r{n}"),
                0x4 => format!("mov.b r{m}, @-r{n}"),
                0x5 => format!("mov.w r{m}, @-r{n}"),
                0x6 => format!("mov.l r{m}, @-r{n}"),
                0x7 => format!("div0s r{m}, r{n}"),
                0x8 => format!("tst r{m}, r{n}"),
                0x9 => format!("and r{m}, r{n}"),
                0xA => format!("xor r{m}, r{n}"),
                0xB => format!("or r{m}, r{n}"),
                0xC => format!("cmp/str r{m}, r{n}"),
                0xD => format!("xtrct r{m}, r{n}"),
                0xE => format!("mulu.w r{m}, r{n}"),
                0xF => format!("muls.w r{m}, r{n}"),
                _ => format!(".word 0x{op:04X}"),
            },
            0x3 => match op & 0xF {
                0x0 => format!("cmp/eq r{m}, r{n}"),
                0x2 => format!("cmp/hs r{m}, r{n}"),
                0x3 => format!("cmp/ge r{m}, r{n}"),
                0x4 => format!("div1 r{m}, r{n}"),
                0x5 => format!("dmulu.l r{m}, r{n}"),
                0x6 => format!("cmp/hi r{m}, r{n}"),
                0x7 => format!("cmp/gt r{m}, r{n}"),
                0x8 => format!("sub r{m}, r{n}"),
                0xA => format!("subc r{m}, r{n}"),
                0xB => format!("subv r{m}, r{n}"),
                0xC => format!("add r{m}, r{n}"),
                0xD => format!("dmuls.l r{m}, r{n}"),
                0xE => format!("addc r{m}, r{n}"),
                0xF => format!("addv r{m}, r{n}"),
                _ => format!(".word 0x{op:04X}"),
            },
            0x4 => match op & 0xF {
                0xC => format!("shad r{m}, r{n}"),
                0xD => format!("shld r{m}, r{n}"),
                0xF => format!("mac.w @r{m}+, @r{n}+"),
                _ => match op & 0xFF {
                    0x00 => format!("shll r{n}"),
                    0x01 => format!("shlr r{n}"),
                    0x02 => format!("sts.l mach, @-r{n}"),
                    0x03 => format!("stc.l sr, @-r{n}"),
                    0x04 => format!("rotl r{n}"),
                    0x05 => format!("rotr r{n}"),
                    0x06 => format!("lds.l @r{n}+, mach"),
                    0x07 => format!("ldc.l @r{n}+, sr"),
                    0x08 => format!("shll2 r{n}"),
                    0x09 => format!("shlr2 r{n}"),
                    0x0A => format!("lds r{n}, mach"),
                    0x0B => format!("jsr @r{n}"),
                    0x0E => format!("ldc r{n}, sr"),
                    0x10 => format!("dt r{n}"),
                    0x11 => format!("cmp/pz r{n}"),
                    0x12 => format!("sts.l macl, @-r{n}"),
                    0x13 => format!("stc.l gbr, @-r{n}"),
                    0x14 => format!("setrc r{n}"),
                    0x15 => format!("cmp/pl r{n}"),
                    0x16 => format!("lds.l @r{n}+, macl"),
                    0x17 => format!("ldc.l @r{n}+, gbr"),
                    0x18 => format!("shll8 r{n}"),
                    0x19 => format!("shlr8 r{n}"),
                    0x1A => format!("lds r{n}, macl"),
                    0x1B => format!("tas.b @r{n}"),
                    0x1E => format!("ldc r{n}, gbr"),
                    0x20 => format!("shal r{n}"),
                    0x21 => format!("shar r{n}"),
                    0x22 => format!("sts.l pr, @-r{n}"),
                    0x23 => format!("stc.l vbr, @-r{n}"),
                    0x24 => format!("rotcl r{n}"),
                    0x25 => format!("rotcr r{n}"),
                    0x26 => format!("lds.l @r{n}+, pr"),
                    0x27 => format!("ldc.l @r{n}+, vbr"),
                    0x28 => format!("shll16 r{n}"),
                    0x29 => format!("shlr16 r{n}"),
                    0x2A => format!("lds r{n}, pr"),
                    0x2B => format!("jmp @r{n}"),
                    0x2E => format!("ldc r{n}, vbr"),
                    0x32 => format!("stc.l sgr, @-r{n}"),
                    0x33 => format!("stc.l ssr, @-r{n}"),
                    0x34 => format!("setrc/re1 r{n}"),
                    0x36 => format!("lds.l @r{n}+, sgr"),
                    0x37 => format!("ldc.l @r{n}+, ssr"),
                    0x3A => format!("lds r{n}, sgr"),
                    0x3E => format!("ldc r{n}, ssr"),
                    0x43 => format!("stc.l spc, @-r{n}"),
                    0x47 => format!("ldc.l @r{n}+, spc"),
                    0x4E => format!("ldc r{n}, spc"),
                    0x53 => format!("stc.l mod, @-r{n}"),
                    0x57 => format!("ldc.l @r{n}+, mod"),
                    0x5E => format!("ldc r{n}, mod"),
                    0x62 => format!("sts.l dsr, @-r{n}"),
                    0x63 => format!("stc.l rs, @-r{n}"),
                    0x66 => format!("lds.l @r{n}+, dsr"),
                    0x67 => format!("ldc.l @r{n}+, rs"),
                    0x6A => format!("lds r{n}, dsr"),
                    0x6E => format!("ldc r{n}, rs"),
                    0x72 => format!("sts.l a0, @-r{n}"),
                    0x73 => format!("stc.l re, @-r{n}"),
                    0x76 => format!("lds.l @r{n}+, a0"),
                    0x77 => format!("ldc.l @r{n}+, re"),
                    0x7A => format!("lds r{n}, a0"),
                    0x7E => format!("ldc r{n}, re"),
                    0x82 => format!("sts.l x0, @-r{n}"),
                    0x86 => format!("lds.l @r{n}+, x0"),
                    0x8A => format!("lds r{n}, x0"),
                    0x92 => format!("sts.l x1, @-r{n}"),
                    0x96 => format!("lds.l @r{n}+, x1"),
                    0x9A => format!("lds r{n}, x1"),
                    0xA2 => format!("sts.l y0, @-r{n}"),
                    0xA6 => format!("lds.l @r{n}+, y0"),
                    0xA9 => format!("movua.l @r{n}, r0"),
                    0xAA => format!("lds r{n}, y0"),
                    0xB2 => format!("sts.l y1, @-r{n}"),
                    0xB6 => format!("lds.l @r{n}+, y1"),
                    0xBA => format!("lds r{n}, y1"),
                    0xE9 => format!("movua.l @r{n}+, r0"),
                    0xF2 => format!("stc.l dbr, @-r{n}"),
                    0xF6 => format!("ldc.l @r{n}+, dbr"),
                    0xFA => format!("ldc r{n}, dbr"),
                    0x83 | 0x93 | 0xA3 | 0xB3 | 0xC3 | 0xD3 | 0xE3 | 0xF3 => {
                        format!("stc.l r{}_bank, @-r{n}", m - 8)
                    }
                    0x87 | 0x97 | 0xA7 | 0xB7 | 0xC7 | 0xD7 | 0xE7 | 0xF7 => {
                        format!("ldc.l @r{n}+, r{}_bank", m - 8)
                    }
                    0x8E | 0x9E | 0xAE | 0xBE | 0xCE | 0xDE | 0xEE | 0xFE => {
                        format!("ldc r{n}, r{}_bank", m - 8)
                    }
                    _ => format!("op4 0x{op:04X}"),
                },
            },
            0x5 => format!("mov.l @({},r{m}), r{n}", d4 * 4),
            0x6 => match op & 0xF {
                0x0 => format!("mov.b @r{m}, r{n}"),
                0x1 => format!("mov.w @r{m}, r{n}"),
                0x2 => format!("mov.l @r{m}, r{n}"),
                0x3 => format!("mov r{m}, r{n}"),
                0x4 => format!("mov.b @r{m}+, r{n}"),
                0x5 => format!("mov.w @r{m}+, r{n}"),
                0x6 => format!("mov.l @r{m}+, r{n}"),
                0x7 => format!("not r{m}, r{n}"),
                0x8 => format!("swap.b r{m}, r{n}"),
                0x9 => format!("swap.w r{m}, r{n}"),
                0xA => format!("negc r{m}, r{n}"),
                0xB => format!("neg r{m}, r{n}"),
                0xC => format!("extu.b r{m}, r{n}"),
                0xD => format!("extu.w r{m}, r{n}"),
                0xE => format!("exts.b r{m}, r{n}"),
                0xF => format!("exts.w r{m}, r{n}"),
                _ => unreachable!(),
            },
            0x7 => format!("add #{s8}, r{n}"),
            0x8 => match n {
                0x0 => format!("mov.b r0, @({d4},r{m})"),
                0x1 => format!("mov.w r0, @({},r{m})", d4 * 2),
                0x2 => format!("setrc #{d8}"),
                0x4 => format!("mov.b @({d4},r{m}), r0"),
                0x5 => format!("mov.w @({},r{m}), r0", d4 * 2),
                0x8 => format!("cmp/eq #{s8}, r0"),
                0x9 => format!(
                    "bt 0x{:08X}",
                    pc.wrapping_add(4).wrapping_add((s8 * 2) as u32)
                ),
                0xA => format!("setrc/re1 #{d8}"),
                0xB => format!(
                    "bf 0x{:08X}",
                    pc.wrapping_add(4).wrapping_add((s8 * 2) as u32)
                ),
                0xC => format!(
                    "ldrs 0x{:08X}",
                    pc.wrapping_add(4).wrapping_add((d8 as u32) * 2)
                ),
                0xD => format!(
                    "bt/s 0x{:08X}",
                    pc.wrapping_add(4).wrapping_add((s8 * 2) as u32)
                ),
                0xE => format!(
                    "ldre 0x{:08X}",
                    pc.wrapping_add(4).wrapping_add((d8 as u32) * 2)
                ),
                0xF => format!(
                    "bf/s 0x{:08X}",
                    pc.wrapping_add(4).wrapping_add((s8 * 2) as u32)
                ),
                _ => format!(".word 0x{op:04X}"),
            },
            0x9 => {
                let target = pc.wrapping_add(4).wrapping_add((d8 as u32) * 2);
                format!("mov.w @(0x{target:08X}), r{n}")
            }
            0xA => {
                let target = pc.wrapping_add(4).wrapping_add((s12 as i32 * 2) as u32);
                format!("bra 0x{target:08X}")
            }
            0xB => {
                let target = pc.wrapping_add(4).wrapping_add((s12 as i32 * 2) as u32);
                format!("bsr 0x{target:08X}")
            }
            0xC => match n {
                0x0 => format!("mov.b r0, @({d8},gbr)"),
                0x1 => format!("mov.w r0, @({},gbr)", d8 * 2),
                0x2 => format!("mov.l r0, @({},gbr)", d8 * 4),
                0x3 => format!("trapa #0x{d8:02X}"),
                0x4 => format!("mov.b @({d8},gbr), r0"),
                0x5 => format!("mov.w @({},gbr), r0", d8 * 2),
                0x6 => format!("mov.l @({},gbr), r0", d8 * 4),
                0x7 => {
                    let target = (pc.wrapping_add(4) & !3).wrapping_add((d8 as u32) * 4);
                    format!("mova @(0x{target:08X}), r0")
                }
                0x8 => format!("tst #0x{d8:02X}, r0"),
                0x9 => format!("and #0x{d8:02X}, r0"),
                0xA => format!("xor #0x{d8:02X}, r0"),
                0xB => format!("or #0x{d8:02X}, r0"),
                0xC => format!("tst.b #0x{d8:02X}, @(r0,gbr)"),
                0xD => format!("and.b #0x{d8:02X}, @(r0,gbr)"),
                0xE => format!("xor.b #0x{d8:02X}, @(r0,gbr)"),
                0xF => format!("or.b #0x{d8:02X}, @(r0,gbr)"),
                _ => unreachable!(),
            },
            0xD => {
                let target = (pc.wrapping_add(4) & !3).wrapping_add((d8 as u32) * 4);
                format!("mov.l @(0x{target:08X}), r{n}")
            }
            0xE => format!("mov #{s8}, r{n}"),
            0xF => match (op >> 10) & 3 {
                0x1 => {
                    // Single data transfer: MOVS.{W,L}
                    let as_reg = [4, 5, 2, 3][((op >> 8) & 3) as usize];
                    let dsp_name = dsp_reg_name(((op >> 4) & 0xF) as u8);
                    let ea = match (op >> 2) & 3 {
                        0 => format!("@-r{as_reg}"),
                        1 => format!("@r{as_reg}"),
                        2 => format!("@r{as_reg}+"),
                        _ => format!("@r{as_reg}+r8"),
                    };
                    let sz = if (op & 2) != 0 { "l" } else { "w" };
                    if (op & 1) != 0 {
                        format!("movs.{sz} {dsp_name}, {ea}")
                    } else {
                        format!("movs.{sz} {ea}, {dsp_name}")
                    }
                }
                0x0 => disassemble_xy(op),
                _ => format!("dsp32 0x{op:04X}"),
            },
            _ => format!(".word 0x{op:04X}"),
        },
    }
}
