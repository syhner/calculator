//! Renesas SH-4A (SH7305) big-endian CPU core.

use crate::bus::{Bus, BusError};
use crate::dsp::Dsp;

pub const SR_T: u32 = 1 << 0;
pub const SR_S: u32 = 1 << 1;
pub const SR_RF_MASK: u32 = 0x3 << 2;
pub const SR_IMASK_MASK: u32 = 0xF << 4;
pub const SR_Q: u32 = 1 << 8;
pub const SR_M: u32 = 1 << 9;
pub const SR_DMX: u32 = 1 << 10;
pub const SR_DMY: u32 = 1 << 11;
pub const SR_DSP: u32 = 1 << 12;
pub const SR_FD: u32 = 1 << 15;
pub const SR_RC_MASK: u32 = 0xFFF << 16;
pub const SR_BL: u32 = 1 << 28;
pub const SR_RB: u32 = 1 << 29;
pub const SR_MD: u32 = 1 << 30;
// Verified on real fx-9860GII SH7305 silicon (SH4AL-DSP: 12-bit RC, DSP/DMY/DMX, RF[3:2], no FPU FD):
pub(crate) const SR_VALID_MASK: u32 = 0x7FFF_1FFF;
// Verified live on SH7305 silicon: in User Mode (SR.MD=0) with SR.DSP=1, LDC SR / LDC.L SR
// updates only the DSP fields (RC[27:16], DMY[11], DMX[10], RF[3:2]) while preserving all other bits.
const USER_SR_DSP_MASK: u32 = SR_RC_MASK | SR_DMY | SR_DMX | SR_RF_MASK;

pub const RESET_PC: u32 = 0xA000_0000;
pub const RESET_SR: u32 = SR_MD | SR_RB | SR_BL | SR_IMASK_MASK; // 0x7000_00F0

#[derive(Clone, Debug)]
pub struct Cpu {
    pub r: [u32; 16],
    pub r_bank: [u32; 8],
    pub pc: u32,
    pub pr: u32,
    pub gbr: u32,
    pub vbr: u32,
    pub sgr: u32,
    pub dbr: u32,
    pub tbr: u32,
    pub mod_reg: u32,
    pub rs: u32,
    pub re: u32,
    pub ssr: u32,
    pub spc: u32,
    pub sr: u32,
    pub mach: u32,
    pub macl: u32,
    pub dsp: Dsp,

    pub sleeping: bool,
    pub halted: bool,
    pub cycles: u64,
    /// Load-locked reservation flag set by `MOVLI.L` and consumed by `MOVCO.L`.
    pub ll_active: bool,
    /// SH4AL-DSP repeat-loop arming delay (verified on SH7305 silicon: `RE` must be >= 3 instructions after `SETRC`).
    pub(crate) repeat_arm_delay: u8,
    /// SH4AL-DSP delayed `SR.RC` clear: after a `SETRC` loop (`RE[0]==0 && RF>=2`) exits on `RC==1`,
    /// `SR.RF` clears immediately while `SR.RC` remains `1` for the instruction at `RE+2`, then clears to `0`.
    pub(crate) repeat_rc_clear_pending: bool,

    /// Pending branch target while executing a delay slot instruction.
    pub(crate) delayed_target: Option<u32>,
    /// Deferred `SR` value to load after an `RTE` delay slot completes (so the delay slot fetches/runs in kernel mode).
    pub(crate) pending_rte_sr: Option<u32>,
    /// Address of the branch instruction that opened the current delay slot (for exception SPC).
    pub(crate) branch_pc: u32,
    /// Last unhandled/illegal opcode address for debugger diagnostics.
    pub last_illegal: Option<(u32, u16)>,
    /// Incremented whenever an exception is raised (allows debugger break-on-exception).
    pub exception_count: u64,
    /// Incremented whenever a hardware interrupt is vectored (allows debugger break-on-IRQ).
    pub interrupt_count: u64,
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Cpu {
    pub fn new() -> Self {
        Self {
            r: [0; 16],
            r_bank: [0; 8],
            pc: RESET_PC,
            pr: 0,
            gbr: 0,
            vbr: 0,
            sgr: 0,
            dbr: 0,
            tbr: 0,
            mod_reg: 0,
            rs: 0,
            re: 0,
            ssr: 0,
            spc: 0,
            sr: RESET_SR,
            mach: 0,
            macl: 0,
            dsp: Dsp::default(),
            sleeping: false,
            halted: false,
            cycles: 0,
            ll_active: false,
            repeat_arm_delay: 0,
            repeat_rc_clear_pending: false,
            delayed_target: None,
            pending_rte_sr: None,
            branch_pc: 0,
            last_illegal: None,
            exception_count: 0,
            interrupt_count: 0,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    #[inline]
    pub fn t_bit(&self) -> bool {
        (self.sr & SR_T) != 0
    }

    #[inline]
    pub fn set_t(&mut self, value: bool) {
        if value {
            self.sr |= SR_T;
        } else {
            self.sr &= !SR_T;
        }
    }

    #[inline]
    pub fn imask(&self) -> u8 {
        ((self.sr >> 4) & 0xF) as u8
    }

    #[inline]
    pub fn privileged(&self) -> bool {
        (self.sr & SR_MD) != 0
    }

    #[inline]
    pub fn delayed_target(&self) -> Option<u32> {
        self.delayed_target
    }

    #[inline]
    fn active_bank(sr: u32) -> bool {
        (sr & SR_MD) != 0 && (sr & SR_RB) != 0
    }

    /// Updates SR and automatically swaps R0..R7 with R0_BANK..R7_BANK when active bank flips.
    pub fn set_sr(&mut self, new_sr: u32) {
        self.repeat_rc_clear_pending = false;
        let masked = new_sr & SR_VALID_MASK;
        if Self::active_bank(self.sr) != Self::active_bank(masked) {
            for i in 0..8 {
                std::mem::swap(&mut self.r[i], &mut self.r_bank[i]);
            }
        }
        self.sr = masked;
    }

    /// Checks and services a pending hardware interrupt if priority > `SR.IMASK`.
    /// Per SH-4A spec and verified on real SH7305 silicon: while in `SLEEP`, an unmasked
    /// interrupt wakes the CPU and is accepted even when `SR.BL == 1`. Outside `SLEEP`,
    /// `SR.BL == 1` defers vectoring until `SR.BL` is cleared.
    pub fn check_interrupt(&mut self, bus: &mut Bus) -> bool {
        if self.delayed_target.is_some() {
            return false;
        }
        let Some(irq) = bus.intc.highest_pending(self.imask()) else {
            return false;
        };
        let was_sleeping = self.sleeping;
        self.sleeping = false;
        if !was_sleeping && (self.sr & SR_BL) != 0 {
            return false;
        }
        bus.intevt = irq.intevt;
        self.ll_active = false;
        self.spc = self.pc;
        self.ssr = self.sr;
        self.sgr = self.r[15];
        self.set_sr(self.sr | SR_MD | SR_RB | SR_BL);
        bus.privileged = self.privileged();
        self.pc = self.vbr.wrapping_add(0x600);
        self.interrupt_count += 1;
        true
    }

    fn raise_exception(&mut self, bus: &mut Bus, expevt: u32, vector_offset: u32, spc: u32) {
        self.exception_count += 1;
        // Per SH-4A architecture manual: an exception taken while SR.BL == 1 causes a CPU reset.
        if (self.sr & SR_BL) != 0 {
            bus.expevt = 0x000;
            self.ll_active = false;
            self.delayed_target = None;
            self.pending_rte_sr = None;
            self.repeat_arm_delay = 0;
            self.vbr = 0;
            self.set_sr(RESET_SR);
            bus.mmucr &= !1;
            bus.privileged = self.privileged();
            self.pc = RESET_PC;
            return;
        }
        bus.expevt = expevt;
        self.ll_active = false;
        self.delayed_target = None;
        self.pending_rte_sr = None;
        self.spc = spc;
        self.ssr = self.sr;
        self.sgr = self.r[15];
        self.set_sr(self.sr | SR_MD | SR_RB | SR_BL);
        bus.privileged = self.privileged();
        self.pc = self.vbr.wrapping_add(vector_offset);
    }

    fn handle_bus_error(&mut self, bus: &mut Bus, err: BusError, fault_pc: u32) {
        let spc = if self.delayed_target.is_some() {
            self.branch_pc
        } else {
            fault_pc
        };
        match err {
            BusError::TlbMiss { is_write, .. } => {
                let code = if is_write { 0x060 } else { 0x040 };
                self.raise_exception(bus, code, 0x400, spc);
            }
            BusError::TlbProtection { is_write, .. } => {
                let code = if is_write { 0x0C0 } else { 0x0A0 };
                self.raise_exception(bus, code, 0x100, spc);
            }
            BusError::InitialPageWrite { .. } => {
                self.raise_exception(bus, 0x080, 0x100, spc);
            }
            BusError::AddressError { is_write, addr } => {
                bus.tea = addr;
                let code = if is_write { 0x100 } else { 0x0E0 };
                self.raise_exception(bus, code, 0x100, spc);
            }
        }
    }

    /// Executes a single SH-4A instruction. Returns cycles consumed (1..=4).
    pub fn step(&mut self, bus: &mut Bus) -> u32 {
        if self.halted {
            return 1;
        }
        if self.sleeping {
            self.cycles += 1;
            return 1;
        }

        let current_pc = self.pc;
        let entry_sr = self.sr;
        bus.debug_pc = current_pc;
        let in_delay_slot = self.delayed_target.is_some();
        let rc_clear_armed = self.repeat_rc_clear_pending;
        // Verified live on SH7305 silicon: RTE loads SR = SSR immediately, while its delay slot
        // instruction FETCH still uses kernel privilege (pipelined IF before RTE updates SR).
        let rte_priv_fetch = self.pending_rte_sr.take().is_some();
        bus.privileged = self.privileged() || rte_priv_fetch;
        bus.wait_cycles = 0;

        let op = match bus.fetch16(current_pc) {
            Ok(v) => v,
            Err(err) => {
                bus.privileged = self.privileged();
                self.handle_bus_error(bus, err, current_pc);
                let c = 2 + bus.wait_cycles;
                bus.wait_cycles = 0;
                self.cycles += c as u64;
                return c;
            }
        };
        bus.privileged = self.privileged();

        let next_pc = current_pc.wrapping_add(2);
        let mut jump_immediate: Option<u32> = None;
        let mut new_delayed: Option<u32> = None;
        let mut step_len: u32 = 2;

        if let Err(err) = self.execute(
            op,
            current_pc,
            in_delay_slot,
            rte_priv_fetch,
            bus,
            &mut jump_immediate,
            &mut new_delayed,
            &mut step_len,
        ) {
            self.handle_bus_error(bus, err, current_pc);
            let c = 2 + bus.wait_cycles;
            bus.wait_cycles = 0;
            self.cycles += c as u64;
            return c;
        }
        bus.privileged = self.privileged();

        let fallthrough_pc = current_pc.wrapping_add(step_len);
        // Advance PC (+1 extra cycle for taken branches)
        // UNPINNED: per-instruction cycle cost (1 base + 1 branch + wait states) is approximate, not full SH-4A pipeline timing.
        let mut cycles = 1 + bus.wait_cycles;
        bus.wait_cycles = 0;
        let arm_ready = self.repeat_arm_delay == 0;
        if let Some(target) = jump_immediate {
            self.delayed_target = None;
            self.pc = target;
            cycles += 1;
        } else if in_delay_slot {
            self.pc = self.delayed_target.take().unwrap_or(fallthrough_pc);
            cycles += 1;
        } else if let Some(target) = new_delayed {
            self.branch_pc = current_pc;
            self.delayed_target = Some(target);
            self.pc = fallthrough_pc;
        } else if arm_ready && (self.sr & SR_RC_MASK) != 0 {
            // SH4AL-DSP zero-overhead repeat loop end check (verified live on SH7305 silicon):
            // - RE[0]==0 && RF==0: 1-insn repeat at `RE - 2` (re-executes `RE - 2`, then sets
            //   `RS = RE = (RE - 2) | 1` and clears RC/RF on final iteration)
            // - RE[0]==0 && RF>=2: triggers at `RE`; on final iteration clears RF, defers RC clear
            //   by 1 instruction, and updates `RE = (RE + 2) | 1`
            // - RE[0]==1 (0x8Aii/0x4n34/odd RE) or RF==1: triggers at `RE & !1`; clears RC/RF on end
            let rf = (self.sr & SR_RF_MASK) >> 2;
            let re_odd = (self.re & 1) != 0;
            let single_re_minus_2 = !re_odd && rf == 0;
            let end_pc = if single_re_minus_2 {
                self.re.wrapping_sub(2)
            } else {
                self.re & !1
            };
            if current_pc == end_pc {
                let rc = (self.sr & SR_RC_MASK) >> 16;
                if rc > 1 {
                    let next_rc = rc - 1;
                    self.sr = (self.sr & !SR_RC_MASK) | (next_rc << 16);
                    self.pc = if single_re_minus_2 { end_pc } else { self.rs };
                } else {
                    if !re_odd && rf >= 2 {
                        self.sr &= !SR_RF_MASK;
                        self.re = self.re.wrapping_add(2) | 1;
                        self.repeat_rc_clear_pending = true;
                    } else if single_re_minus_2 {
                        self.sr &= !(SR_RC_MASK | SR_RF_MASK);
                        let end_odd = end_pc | 1;
                        self.rs = end_odd;
                        self.re = end_odd;
                    } else {
                        self.sr &= !(SR_RC_MASK | SR_RF_MASK);
                    }
                    self.pc = fallthrough_pc;
                }
            } else {
                self.pc = fallthrough_pc;
            }
        } else {
            self.pc = fallthrough_pc;
        }
        if rc_clear_armed && self.repeat_rc_clear_pending {
            self.sr &= !SR_RC_MASK;
            self.repeat_rc_clear_pending = false;
        }
        if self.repeat_arm_delay > 0 {
            self.repeat_arm_delay -= 1;
        }
        let _ = next_pc;

        self.cycles += cycles as u64;
        // If this instruction unblocked interrupts (cleared SR.BL or lowered SR.IMASK),
        // flush any deferred cycles from prior instructions in a `step_cycles` chunk first
        // so interrupt priority matches single-instruction stepping exactly.
        if bus.pending_periph_cycles != 0
            && self.delayed_target.is_none()
            && (self.sr & SR_BL) == 0
            && ((entry_sr & SR_BL) != 0 || self.imask() < (((entry_sr >> 4) & 0xF) as u8))
        {
            bus.flush_pending_peripherals();
        }
        // Service any already-pending unmasked interrupt immediately (e.g. right after LDC SR / RTE clears SR.BL)
        if !bus.intc.pending.is_empty() && self.delayed_target.is_none() && (self.sr & SR_BL) == 0 {
            self.check_interrupt(bus);
        }
        cycles
    }

    /// Executes SH4AL-DSP `SETRC` (`0x82ii` / `0x4n14`): sets 12-bit `SR.RC` and (when `RE[0] == 0`) `SR.RF`.
    fn set_rc(&mut self, count: u32) {
        self.repeat_rc_clear_pending = false;
        let rc = count & 0x0FFF;
        self.sr = (self.sr & !(SR_RC_MASK | SR_RF_MASK)) | (rc << 16);
        if (self.re & 1) == 0 {
            let rf = if self.re == self.rs { 0x0C } else { 0x08 };
            self.sr |= rf;
        }
        // Verified on physical SH7305 silicon: SETRC takes 2 instructions before RE match arms
        self.repeat_arm_delay = if rc > 0 { 3 } else { 0 };
    }

    /// Executes SH4AL-DSP `0x8Aii` / `0x4n34` repeat count: sets `RE |= 1`, clears `SR.RF`, sets `SR.RC`.
    fn set_rc_re1(&mut self, count: u32) {
        self.repeat_rc_clear_pending = false;
        let rc = count & 0x0FFF;
        self.re |= 1;
        self.sr = (self.sr & !(SR_RC_MASK | SR_RF_MASK)) | (rc << 16);
        self.repeat_arm_delay = if rc > 0 { 3 } else { 0 };
    }

    /// Writes `SR` from `LDC Rn, SR` / `LDC.L @Rn+, SR`, honoring User Mode DSP-only mask.
    fn ldc_sr_value(&mut self, value: u32) {
        self.repeat_rc_clear_pending = false;
        if self.privileged() {
            self.set_sr(value);
        } else {
            self.sr = (self.sr & !USER_SR_DSP_MASK) | (value & USER_SR_DSP_MASK);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn execute(
        &mut self,
        op: u16,
        pc: u32,
        in_delay_slot: bool,
        rte_priv_fetch: bool,
        bus: &mut Bus,
        jump_immediate: &mut Option<u32>,
        new_delayed: &mut Option<u32>,
        step_len: &mut u32,
    ) -> Result<(), BusError> {
        let n = ((op >> 8) & 0xF) as usize;
        let m = ((op >> 4) & 0xF) as usize;
        let d4 = (op & 0xF) as u32;
        let d8 = (op & 0xFF) as u32;
        let s8 = (op as i8) as i32 as u32;

        match op >> 12 {
            0x0 => self.exec_0(
                op,
                pc,
                n,
                m,
                in_delay_slot,
                bus,
                jump_immediate,
                new_delayed,
            )?,
            // 1nmd: MOV.L Rm, @(disp*4, Rn)
            0x1 => {
                let addr = self.r[n].wrapping_add(d4 * 4);
                bus.write32(addr, self.r[m])?;
            }
            0x2 => self.exec_2(op, pc, n, m, in_delay_slot, bus, jump_immediate)?,
            0x3 => self.exec_3(op, pc, n, m, in_delay_slot, bus, jump_immediate),
            0x4 => self.exec_4(
                op,
                pc,
                n,
                m,
                in_delay_slot,
                bus,
                jump_immediate,
                new_delayed,
            )?,
            // 5nmd: MOV.L @(disp*4, Rm), Rn
            0x5 => {
                let addr = self.r[m].wrapping_add(d4 * 4);
                self.r[n] = bus.read32(addr)?;
            }
            0x6 => self.exec_6(op, n, m, bus)?,
            // 7nii: ADD #imm, Rn
            0x7 => {
                self.r[n] = self.r[n].wrapping_add(s8);
            }
            0x8 => self.exec_8(
                op,
                pc,
                n,
                m,
                d4,
                s8,
                in_delay_slot,
                bus,
                jump_immediate,
                new_delayed,
            )?,
            // 9ndd: MOV.W @(disp*2, PC), Rn
            0x9 => {
                if in_delay_slot {
                    self.slot_illegal(pc, op, bus, jump_immediate);
                    return Ok(());
                }
                let addr = pc.wrapping_add(4).wrapping_add(d8 * 2);
                let val = bus.read16(addr)? as i16 as i32 as u32;
                self.r[n] = val;
            }
            // Addd: BRA disp (delayed)
            0xA => {
                if in_delay_slot {
                    self.slot_illegal(pc, op, bus, jump_immediate);
                    return Ok(());
                }
                let disp = ((((op & 0x0FFF) as i16) << 4) >> 4) as i32;
                *new_delayed = Some(pc.wrapping_add(4).wrapping_add((disp * 2) as u32));
            }
            // Bddd: BSR disp (delayed)
            0xB => {
                if in_delay_slot {
                    self.slot_illegal(pc, op, bus, jump_immediate);
                    return Ok(());
                }
                let disp = ((((op & 0x0FFF) as i16) << 4) >> 4) as i32;
                self.pr = pc.wrapping_add(4);
                *new_delayed = Some(pc.wrapping_add(4).wrapping_add((disp * 2) as u32));
            }
            0xC => self.exec_c(op, pc, n, d8, in_delay_slot, bus, jump_immediate)?,
            // Dndd: MOV.L @(disp*4, PC), Rn
            0xD => {
                if in_delay_slot {
                    self.slot_illegal(pc, op, bus, jump_immediate);
                    return Ok(());
                }
                let addr = (pc.wrapping_add(4) & !3).wrapping_add(d8 * 4);
                self.r[n] = bus.read32(addr)?;
            }
            // Enii: MOV #imm, Rn
            0xE => {
                self.r[n] = s8;
            }
            // Fxxx: SH4AL-DSP instructions (verified EXPEVT=0x180 when SR.DSP == 0)
            _ => {
                if (self.sr & SR_DSP) == 0 {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                } else if (op & 0x0C00) == 0x0400 {
                    // 0xF400..=0xF7FF: 16-bit MOVS.W / MOVS.L
                    self.dsp.exec_movs(op, &mut self.r, bus)?;
                } else if (op & 0x0800) == 0 {
                    // 0xF000..=0xF3FF: 16-bit standalone MOVX.W / MOVY.W
                    self.dsp
                        .exec_xy_transfer(op, &mut self.r, self.sr, self.mod_reg, bus)?;
                } else {
                    // 0xF800..=0xFFFF: 32-bit parallel DSP instruction (XY transfer + ALU/MAC word)
                    // Verified live on SH7305 silicon: allowed in branch delay slots, and ALU writes
                    // take priority over conflicting XY loads when the ALU condition holds.
                    bus.privileged = self.privileged() || rte_priv_fetch;
                    let op2 = bus.fetch16(pc.wrapping_add(2))?;
                    bus.privileged = self.privileged();
                    *step_len = 4;
                    let pre = self.dsp;
                    self.dsp
                        .exec_xy_transfer(op, &mut self.r, self.sr, self.mod_reg, bus)?;
                    self.dsp.exec_alu_with_inputs(
                        &pre,
                        op2,
                        self.sr,
                        &mut self.mach,
                        &mut self.macl,
                    );
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_0(
        &mut self,
        op: u16,
        pc: u32,
        n: usize,
        m: usize,
        in_delay_slot: bool,
        bus: &mut Bus,
        jump_immediate: &mut Option<u32>,
        new_delayed: &mut Option<u32>,
    ) -> Result<(), BusError> {
        match op {
            0x0008 => self.set_t(false), // CLRT
            0x0018 => self.set_t(true),  // SETT
            0x0028 => {
                self.mach = 0;
                self.macl = 0;
            } // CLRMAC
            0x0038 => {
                if !self.privileged() {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                bus.ldtlb();
            } // LDTLB
            0x0048 => self.sr &= !SR_S,  // CLRS
            0x0058 => self.sr |= SR_S,   // SETS
            // SH4AL-DSP modulo-addressing flag ops (verified live on SH7305 silicon):
            // trap EXPEVT=0x180 when SR.DSP == 0; allowed in User Mode & delay slots when SR.DSP == 1.
            0x0088 => {
                if (self.sr & SR_DSP) == 0 {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                self.sr &= !(SR_DMX | SR_DMY); // CLRDMXY
            }
            0x0098 => {
                if (self.sr & SR_DSP) == 0 {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                self.sr = (self.sr & !SR_DMY) | SR_DMX; // SETDMX
            }
            0x00C8 => {
                if (self.sr & SR_DSP) == 0 {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                self.sr = (self.sr & !SR_DMX) | SR_DMY; // SETDMY
            }
            0x0009 => {}                                // NOP
            0x0019 => self.sr &= !(SR_M | SR_Q | SR_T), // DIV0U
            0x000B => {
                if in_delay_slot {
                    self.slot_illegal(pc, op, bus, jump_immediate);
                    return Ok(());
                }
                *new_delayed = Some(self.pr);
            } // RTS
            0x001B => {
                if !self.privileged() {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                self.ll_active = false;
                self.sleeping = true;
            } // SLEEP
            0x002B => {
                if in_delay_slot {
                    self.slot_illegal(pc, op, bus, jump_immediate);
                    return Ok(());
                }
                if !self.privileged() {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                // RTE: verified on SH7305 silicon — loads SR = SSR immediately (so delay slot execution
                // observes new RB/BL/T/MD), while delay slot instruction FETCH stays privileged.
                let target = self.spc;
                self.ll_active = false;
                self.set_sr(self.ssr);
                self.pending_rte_sr = Some(1);
                *new_delayed = Some(target);
            }
            0x00AB => {} // SYNCO (SH-4A memory barrier)
            _ => match op & 0xF {
                0x2 => match m {
                    0x0 => {
                        // Verified live on SH7305 silicon: STC SR is allowed in User Mode when SR.DSP == 1
                        if !self.privileged() && (self.sr & SR_DSP) == 0 {
                            self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                            return Ok(());
                        }
                        self.r[n] = self.sr;
                    }
                    0x1 => self.r[n] = self.gbr,
                    0x2 => {
                        if !self.privileged() {
                            self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                            return Ok(());
                        }
                        self.r[n] = self.vbr;
                    }
                    0x3 => {
                        if !self.privileged() {
                            self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                            return Ok(());
                        }
                        self.r[n] = self.ssr;
                    }
                    0x4 => {
                        if !self.privileged() {
                            self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                            return Ok(());
                        }
                        self.r[n] = self.spc;
                    }
                    0x5 => {
                        if (self.sr & SR_DSP) == 0 {
                            self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                            return Ok(());
                        }
                        self.r[n] = self.mod_reg;
                    }
                    0x6 => {
                        if (self.sr & SR_DSP) == 0 {
                            self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                            return Ok(());
                        }
                        self.r[n] = self.rs;
                    }
                    0x7 => {
                        if (self.sr & SR_DSP) == 0 {
                            self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                            return Ok(());
                        }
                        self.r[n] = self.re;
                    }
                    0x8..=0xF => {
                        if !self.privileged() {
                            self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                            return Ok(());
                        }
                        self.r[n] = self.r_bank[m - 8];
                    }
                    _ => self.illegal(pc, op, in_delay_slot, bus, jump_immediate),
                },
                0x3 => match m {
                    // BSRF Rn
                    0x0 => {
                        if in_delay_slot {
                            self.slot_illegal(pc, op, bus, jump_immediate);
                            return Ok(());
                        }
                        self.pr = pc.wrapping_add(4);
                        *new_delayed = Some(pc.wrapping_add(4).wrapping_add(self.r[n]));
                    }
                    // BRAF Rn
                    0x2 => {
                        if in_delay_slot {
                            self.slot_illegal(pc, op, bus, jump_immediate);
                            return Ok(());
                        }
                        *new_delayed = Some(pc.wrapping_add(4).wrapping_add(self.r[n]));
                    }
                    // 0n43: verified pure NOP/hint on SH7305 silicon (no bus/cache/MMU side effects)
                    0x4 => {}
                    // MOVLI.L @Rn, R0 (SH-4A LL/SC load)
                    0x6 => {
                        self.r[0] = bus.read32(self.r[n])?;
                        self.ll_active = true;
                    }
                    // MOVCO.L R0, @Rn (SH-4A LL/SC store)
                    0x7 => {
                        if self.ll_active {
                            bus.write32(self.r[n], self.r[0])?;
                            self.set_t(true);
                        } else {
                            self.set_t(false);
                        }
                        self.ll_active = false;
                    }
                    // PREF @Rn (flushes Store Queue when targeting 0xE000_0000..0xE3FF_FFFF)
                    0x8 => {
                        bus.pref(self.r[n])?;
                    }
                    // Cache control instructions: OCBI, OCBP, OCBWB, PREFI, ICBI
                    0x9 => bus.ocbi(self.r[n])?,
                    0xA => bus.ocbp(self.r[n])?,
                    0xB => bus.ocbwb(self.r[n])?,
                    0xD => {
                        // Verified live on SH7305 silicon: PREFI is slot-illegal (EXPEVT=0x1A0)
                        if in_delay_slot {
                            self.slot_illegal(pc, op, bus, jump_immediate);
                            return Ok(());
                        }
                    } // PREFI @Rn (prefetch hint)
                    0xE => {
                        // Verified live on SH7305 silicon: ICBI is slot-illegal (EXPEVT=0x1A0)
                        if in_delay_slot {
                            self.slot_illegal(pc, op, bus, jump_immediate);
                            return Ok(());
                        }
                        bus.icbi(self.r[n])?;
                    }
                    // MOVCA.L R0, @Rn
                    0xC => {
                        bus.write32(self.r[n], self.r[0])?;
                    }
                    _ => self.illegal(pc, op, in_delay_slot, bus, jump_immediate),
                },
                // MOV.{B,W,L} Rm, @(R0, Rn)
                0x4 => bus.write8(self.r[0].wrapping_add(self.r[n]), self.r[m] as u8)?,
                0x5 => bus.write16(self.r[0].wrapping_add(self.r[n]), self.r[m] as u16)?,
                0x6 => bus.write32(self.r[0].wrapping_add(self.r[n]), self.r[m])?,
                // MUL.L Rm, Rn
                0x7 => {
                    self.macl = self.r[n].wrapping_mul(self.r[m]);
                }
                // 0nm9: MOVT Rn (0n29)
                0x9 if m == 0x2 => {
                    self.r[n] = if self.t_bit() { 1 } else { 0 };
                }
                // STS / STC (SGR, TBR, DBR)
                0xA => match m {
                    0x0 => self.r[n] = self.mach,
                    0x1 => self.r[n] = self.macl,
                    0x2 => self.r[n] = self.pr,
                    0x3 => {
                        if !self.privileged() {
                            self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                            return Ok(());
                        }
                        self.r[n] = self.sgr;
                    }
                    // SH4AL-DSP STS {DSR, A0, X0, X1, Y0, Y1}, Rn (trap EXPEVT=0x180 when SR.DSP == 0)
                    0x6..=0xB => {
                        if (self.sr & SR_DSP) == 0 {
                            self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                            return Ok(());
                        }
                        self.r[n] = match m {
                            0x6 => self.dsp.dsr,
                            0x7 => self.dsp.a0_lo(),
                            0x8 => self.dsp.x0,
                            0x9 => self.dsp.x1,
                            0xA => self.dsp.y0,
                            _ => self.dsp.y1,
                        };
                    }
                    0xF => {
                        if !self.privileged() {
                            self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                            return Ok(());
                        }
                        self.r[n] = self.dbr;
                    }
                    _ => self.illegal(pc, op, in_delay_slot, bus, jump_immediate),
                },
                // MOV.{B,W,L} @(R0, Rm), Rn
                0xC => {
                    let v = bus.read8(self.r[0].wrapping_add(self.r[m]))?;
                    self.r[n] = (v as i8) as i32 as u32;
                }
                0xD => {
                    let v = bus.read16(self.r[0].wrapping_add(self.r[m]))?;
                    self.r[n] = (v as i16) as i32 as u32;
                }
                0xE => {
                    self.r[n] = bus.read32(self.r[0].wrapping_add(self.r[m]))?;
                }
                // MAC.L @Rm+, @Rn+ (with SR.S 48-bit saturation)
                0xF => {
                    let addr_n = self.r[n];
                    let addr_m = if n == m {
                        self.r[m].wrapping_add(4)
                    } else {
                        self.r[m]
                    };
                    let a = bus.read32(addr_n)? as i32;
                    let b = bus.read32(addr_m)? as i32;
                    self.r[n] = self.r[n].wrapping_add(4);
                    self.r[m] = self.r[m].wrapping_add(4);
                    self.mac_l_acc(a, b);
                }
                _ => self.illegal(pc, op, in_delay_slot, bus, jump_immediate),
            },
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_2(
        &mut self,
        op: u16,
        pc: u32,
        n: usize,
        m: usize,
        in_delay_slot: bool,
        bus: &mut Bus,
        jump_immediate: &mut Option<u32>,
    ) -> Result<(), BusError> {
        match op & 0xF {
            0x0 => bus.write8(self.r[n], self.r[m] as u8)?,
            0x1 => bus.write16(self.r[n], self.r[m] as u16)?,
            0x2 => bus.write32(self.r[n], self.r[m])?,
            0x4 => {
                let addr = self.r[n].wrapping_sub(1);
                bus.write8(addr, self.r[m] as u8)?;
                self.r[n] = addr;
            }
            0x5 => {
                let addr = self.r[n].wrapping_sub(2);
                bus.write16(addr, self.r[m] as u16)?;
                self.r[n] = addr;
            }
            0x6 => {
                let addr = self.r[n].wrapping_sub(4);
                bus.write32(addr, self.r[m])?;
                self.r[n] = addr;
            }
            // DIV0S Rm, Rn
            0x7 => self.div0s(n, m),
            // TST Rm, Rn
            0x8 => self.set_t((self.r[n] & self.r[m]) == 0),
            // AND Rm, Rn
            0x9 => self.r[n] &= self.r[m],
            // XOR Rm, Rn
            0xA => self.r[n] ^= self.r[m],
            // OR Rm, Rn
            0xB => self.r[n] |= self.r[m],
            // CMP/STR Rm, Rn (any matching byte)
            0xC => {
                let diff = self.r[n] ^ self.r[m];
                let hit = (diff & 0xFF) == 0
                    || ((diff >> 8) & 0xFF) == 0
                    || ((diff >> 16) & 0xFF) == 0
                    || ((diff >> 24) & 0xFF) == 0;
                self.set_t(hit);
            }
            // XTRCT Rm, Rn
            0xD => {
                self.r[n] = ((self.r[m] & 0xFFFF) << 16) | ((self.r[n] >> 16) & 0xFFFF);
            }
            // MULU.W Rm, Rn
            0xE => {
                let a = self.r[n] & 0xFFFF;
                let b = self.r[m] & 0xFFFF;
                self.macl = a.wrapping_mul(b);
            }
            // MULS.W Rm, Rn
            0xF => {
                let a = (self.r[n] as i16) as i32;
                let b = (self.r[m] as i16) as i32;
                self.macl = a.wrapping_mul(b) as u32;
            }
            _ => self.illegal(pc, op, in_delay_slot, bus, jump_immediate),
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_3(
        &mut self,
        op: u16,
        pc: u32,
        n: usize,
        m: usize,
        in_delay_slot: bool,
        bus: &mut Bus,
        jump_immediate: &mut Option<u32>,
    ) {
        match op & 0xF {
            0x0 => self.set_t(self.r[n] == self.r[m]), // CMP/EQ
            0x2 => self.set_t(self.r[n] >= self.r[m]), // CMP/HS
            0x3 => self.set_t((self.r[n] as i32) >= (self.r[m] as i32)), // CMP/GE
            0x4 => self.div1(n, m),                    // DIV1
            0x5 => {
                // DMULU.L Rm, Rn
                self.dmulu_l(n, m);
            }
            0x6 => self.set_t(self.r[n] > self.r[m]), // CMP/HI
            0x7 => self.set_t((self.r[n] as i32) > (self.r[m] as i32)), // CMP/GT
            0x8 => self.r[n] = self.r[n].wrapping_sub(self.r[m]), // SUB
            0xA => self.subc(n, m),                   // SUBC Rm, Rn
            0xB => self.subv(n, m),                   // SUBV Rm, Rn
            0xC => self.r[n] = self.r[n].wrapping_add(self.r[m]), // ADD
            0xD => {
                // DMULS.L Rm, Rn
                self.dmuls_l(n, m);
            }
            0xE => self.addc(n, m), // ADDC Rm, Rn
            0xF => self.addv(n, m), // ADDV Rm, Rn
            _ => self.illegal(pc, op, in_delay_slot, bus, jump_immediate),
        }
    }

    #[inline]
    fn div0s(&mut self, n: usize, m: usize) {
        let q = (self.r[n] & 0x8000_0000) != 0;
        let mb = (self.r[m] & 0x8000_0000) != 0;
        self.sr = (self.sr & !(SR_Q | SR_M | SR_T))
            | if q { SR_Q } else { 0 }
            | if mb { SR_M } else { 0 }
            | if q != mb { SR_T } else { 0 };
    }

    #[inline]
    fn addc(&mut self, n: usize, m: usize) {
        let carry = if self.t_bit() { 1u64 } else { 0u64 };
        let sum = (self.r[n] as u64) + (self.r[m] as u64) + carry;
        self.r[n] = sum as u32;
        self.set_t((sum >> 32) != 0);
    }

    #[inline]
    fn subc(&mut self, n: usize, m: usize) {
        let borrow = if self.t_bit() { 1u64 } else { 0u64 };
        let rn = self.r[n] as u64;
        let rm = self.r[m] as u64;
        let res = rn.wrapping_sub(rm).wrapping_sub(borrow);
        self.r[n] = res as u32;
        self.set_t(rn < rm + borrow);
    }

    #[inline]
    fn addv(&mut self, n: usize, m: usize) {
        let (res, overflow) = (self.r[n] as i32).overflowing_add(self.r[m] as i32);
        self.r[n] = res as u32;
        self.set_t(overflow);
    }

    #[inline]
    fn subv(&mut self, n: usize, m: usize) {
        let (res, overflow) = (self.r[n] as i32).overflowing_sub(self.r[m] as i32);
        self.r[n] = res as u32;
        self.set_t(overflow);
    }

    #[inline]
    fn dmulu_l(&mut self, n: usize, m: usize) {
        let prod = (self.r[n] as u64) * (self.r[m] as u64);
        self.mach = (prod >> 32) as u32;
        self.macl = prod as u32;
    }

    #[inline]
    fn dmuls_l(&mut self, n: usize, m: usize) {
        let prod = ((self.r[n] as i32) as i64) * ((self.r[m] as i32) as i64);
        self.mach = ((prod as u64) >> 32) as u32;
        self.macl = prod as u32;
    }

    #[inline]
    fn shad(&mut self, n: usize, m: usize) {
        let s = self.r[m] as i32;
        self.r[n] = if s >= 0 {
            self.r[n] << (s & 0x1F)
        } else if (s & 0x1F) == 0 {
            if (self.r[n] & 0x8000_0000) != 0 {
                0xFFFF_FFFF
            } else {
                0
            }
        } else {
            ((self.r[n] as i32) >> ((!s & 0x1F) + 1)) as u32
        };
    }

    #[inline]
    fn shld(&mut self, n: usize, m: usize) {
        let s = self.r[m] as i32;
        self.r[n] = if s >= 0 {
            self.r[n] << (s & 0x1F)
        } else if (s & 0x1F) == 0 {
            0
        } else {
            self.r[n] >> ((!s & 0x1F) + 1)
        };
    }

    #[inline]
    fn rotcl(&mut self, n: usize) {
        let bit = (self.r[n] & 0x8000_0000) != 0;
        let old_t = self.t_bit();
        self.r[n] = (self.r[n] << 1) | if old_t { 1 } else { 0 };
        self.set_t(bit);
    }

    #[inline]
    fn mac_w_acc(&mut self, a: i16, b: i16) {
        let prod = (a as i64) * (b as i64);
        if (self.sr & SR_S) != 0 {
            let sum = (self.macl as i32 as i64) + prod;
            if sum > i32::MAX as i64 {
                self.macl = i32::MAX as u32;
                self.mach = 1;
            } else if sum < i32::MIN as i64 {
                self.macl = i32::MIN as u32;
                self.mach = 1;
            } else {
                self.macl = sum as i32 as u32;
            }
        } else {
            let mac = (((self.mach as u64) << 32) | (self.macl as u64)) as i64;
            let res = mac.wrapping_add(prod);
            self.mach = ((res as u64) >> 32) as u32;
            self.macl = res as u32;
        }
    }

    #[inline]
    fn mac_l_acc(&mut self, a: i32, b: i32) {
        let mac = (((self.mach as u64) << 32) | (self.macl as u64)) as i64;
        let prod = (a as i64) * (b as i64);
        let res = if (self.sr & SR_S) != 0 {
            const MIN_48: i64 = -(1i64 << 47);
            const MAX_48: i64 = (1i64 << 47) - 1;
            let sum = (mac as i128) + (prod as i128);
            sum.clamp(MIN_48 as i128, MAX_48 as i128) as i64
        } else {
            mac.wrapping_add(prod)
        };
        self.mach = ((res as u64) >> 32) as u32;
        self.macl = res as u32;
    }

    /// Exact SH-4 1-bit non-restoring division step (`DIV1 Rm, Rn`).
    fn div1(&mut self, n: usize, m: usize) {
        let old_q = (self.sr & SR_Q) != 0;
        let mb = (self.sr & SR_M) != 0;
        let rm = self.r[m];
        let mut q = (self.r[n] & 0x8000_0000) != 0;

        self.r[n] = (self.r[n] << 1) | if self.t_bit() { 1 } else { 0 };
        let tmp0 = self.r[n];

        if old_q == mb {
            // Subtract Rm
            let (diff, borrow) = tmp0.overflowing_sub(rm);
            self.r[n] = diff;
            if !old_q {
                q ^= borrow;
            } else {
                q = !(q ^ borrow);
            }
        } else {
            // Add Rm
            let (sum, carry) = tmp0.overflowing_add(rm);
            self.r[n] = sum;
            if !old_q {
                q = !(q ^ carry);
            } else {
                q ^= carry;
            }
        }

        if q {
            self.sr |= SR_Q;
        } else {
            self.sr &= !SR_Q;
        }
        self.set_t(q == mb);
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_4(
        &mut self,
        op: u16,
        pc: u32,
        n: usize,
        m: usize,
        in_delay_slot: bool,
        bus: &mut Bus,
        jump_immediate: &mut Option<u32>,
        new_delayed: &mut Option<u32>,
    ) -> Result<(), BusError> {
        let low = op & 0xFF;
        // Handle 4nmC (SHAD), 4nmD (SHLD), 4nmF (MAC.W) first since m is a register
        match op & 0xF {
            0xC => {
                // SHAD Rm, Rn (arithmetic dynamic shift)
                self.shad(n, m);
                return Ok(());
            }
            0xD => {
                // SHLD Rm, Rn (logical dynamic shift)
                self.shld(n, m);
                return Ok(());
            }
            0xF => {
                // MAC.W @Rm+, @Rn+ (with SR.S 32-bit saturation)
                let addr_n = self.r[n];
                let addr_m = if n == m {
                    self.r[m].wrapping_add(2)
                } else {
                    self.r[m]
                };
                let a = bus.read16(addr_n)? as i16;
                let b = bus.read16(addr_m)? as i16;
                self.r[n] = self.r[n].wrapping_add(2);
                self.r[m] = self.r[m].wrapping_add(2);
                self.mac_w_acc(a, b);
                return Ok(());
            }
            _ => {}
        }

        match low {
            // Shifts & rotates
            0x00 => {
                // SHLL
                self.set_t((self.r[n] & 0x8000_0000) != 0);
                self.r[n] <<= 1;
            }
            0x01 => {
                // SHLR
                self.set_t((self.r[n] & 1) != 0);
                self.r[n] >>= 1;
            }
            0x04 => {
                // ROTL
                let bit = (self.r[n] & 0x8000_0000) != 0;
                self.set_t(bit);
                self.r[n] = (self.r[n] << 1) | if bit { 1 } else { 0 };
            }
            0x05 => {
                // ROTR
                let bit = (self.r[n] & 1) != 0;
                self.set_t(bit);
                self.r[n] = (self.r[n] >> 1) | if bit { 0x8000_0000 } else { 0 };
            }
            0x08 => self.r[n] <<= 2,  // SHLL2
            0x09 => self.r[n] >>= 2,  // SHLR2
            0x18 => self.r[n] <<= 8,  // SHLL8
            0x19 => self.r[n] >>= 8,  // SHLR8
            0x28 => self.r[n] <<= 16, // SHLL16
            0x29 => self.r[n] >>= 16, // SHLR16
            0x20 => {
                // SHAL
                self.set_t((self.r[n] & 0x8000_0000) != 0);
                self.r[n] <<= 1;
            }
            0x21 => {
                // SHAR
                self.set_t((self.r[n] & 1) != 0);
                self.r[n] = ((self.r[n] as i32) >> 1) as u32;
            }
            0x24 => self.rotcl(n), // ROTCL
            0x25 => {
                // ROTCR
                let bit = (self.r[n] & 1) != 0;
                let old_t = self.t_bit();
                self.r[n] = (self.r[n] >> 1) | if old_t { 0x8000_0000 } else { 0 };
                self.set_t(bit);
            }
            // DT Rn
            0x10 => {
                self.r[n] = self.r[n].wrapping_sub(1);
                self.set_t(self.r[n] == 0);
            }
            // SETRC Rn (SH4AL-DSP repeat count; traps EXPEVT=0x180 when SR.DSP == 0, verified on silicon)
            0x14 => {
                if (self.sr & SR_DSP) == 0 {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                self.set_rc(self.r[n]);
            }
            // SH4AL-DSP repeat count variant (`0x4n34`: sets RE |= 1, clears SR.RF, sets SR.RC)
            0x34 => {
                if (self.sr & SR_DSP) == 0 {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                self.set_rc_re1(self.r[n]);
            }
            // CMP/PZ Rn (>= 0)
            0x11 => self.set_t((self.r[n] as i32) >= 0),
            // CMP/PL Rn (> 0)
            0x15 => self.set_t((self.r[n] as i32) > 0),
            // TAS.B @Rn (fault-atomic: only update SR.T after write succeeds)
            0x1B => {
                let v = bus.read8(self.r[n])?;
                bus.write8(self.r[n], v | 0x80)?;
                self.set_t(v == 0);
            }
            // JSR @Rn
            0x0B => {
                if in_delay_slot {
                    self.slot_illegal(pc, op, bus, jump_immediate);
                    return Ok(());
                }
                self.pr = pc.wrapping_add(4);
                *new_delayed = Some(self.r[n]);
            }
            // JMP @Rn
            0x2B => {
                if in_delay_slot {
                    self.slot_illegal(pc, op, bus, jump_immediate);
                    return Ok(());
                }
                *new_delayed = Some(self.r[n]);
            }
            // MOVUA.L @Rn, R0 (SH-4A unaligned 32-bit load)
            0xA9 => {
                let a = self.r[n];
                let b0 = bus.read8(a)?;
                let b1 = bus.read8(a.wrapping_add(1))?;
                let b2 = bus.read8(a.wrapping_add(2))?;
                let b3 = bus.read8(a.wrapping_add(3))?;
                self.r[0] = u32::from_be_bytes([b0, b1, b2, b3]);
            }
            // MOVUA.L @Rn+, R0 (SH-4A unaligned 32-bit load with post-increment)
            0xE9 => {
                let a = self.r[n];
                let b0 = bus.read8(a)?;
                let b1 = bus.read8(a.wrapping_add(1))?;
                let b2 = bus.read8(a.wrapping_add(2))?;
                let b3 = bus.read8(a.wrapping_add(3))?;
                self.r[n] = a.wrapping_add(4);
                self.r[0] = u32::from_be_bytes([b0, b1, b2, b3]);
            }
            // STS.L {MACH,MACL,PR,SGR,DBR}, @-Rn
            0x02 => {
                let addr = self.r[n].wrapping_sub(4);
                bus.write32(addr, self.mach)?;
                self.r[n] = addr;
            }
            0x12 => {
                let addr = self.r[n].wrapping_sub(4);
                bus.write32(addr, self.macl)?;
                self.r[n] = addr;
            }
            0x22 => {
                let addr = self.r[n].wrapping_sub(4);
                bus.write32(addr, self.pr)?;
                self.r[n] = addr;
            }
            0x32 => {
                if !self.privileged() {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                let addr = self.r[n].wrapping_sub(4);
                bus.write32(addr, self.sgr)?;
                self.r[n] = addr;
            }
            // SH4AL-DSP STS.L {DSR, A0, X0, X1, Y0, Y1}, @-Rn (trap when SR.DSP == 0)
            0x62 | 0x72 | 0x82 | 0x92 | 0xA2 | 0xB2 => {
                if (self.sr & SR_DSP) == 0 {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                let val = match low {
                    0x62 => self.dsp.dsr,
                    0x72 => self.dsp.a0_lo(),
                    0x82 => self.dsp.x0,
                    0x92 => self.dsp.x1,
                    0xA2 => self.dsp.y0,
                    _ => self.dsp.y1,
                };
                let addr = self.r[n].wrapping_sub(4);
                bus.write32(addr, val)?;
                self.r[n] = addr;
            }
            0xF2 => {
                if !self.privileged() {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                let addr = self.r[n].wrapping_sub(4);
                bus.write32(addr, self.dbr)?;
                self.r[n] = addr;
            }
            // STC.L {SR,GBR,VBR,SSR,SPC,MOD,RS,RE,R0..7_BANK}, @-Rn
            0x03 => {
                if !self.privileged() && (self.sr & SR_DSP) == 0 {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                let addr = self.r[n].wrapping_sub(4);
                bus.write32(addr, self.sr)?;
                self.r[n] = addr;
            }
            0x13 => {
                let addr = self.r[n].wrapping_sub(4);
                bus.write32(addr, self.gbr)?;
                self.r[n] = addr;
            }
            0x23 => {
                if !self.privileged() {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                let addr = self.r[n].wrapping_sub(4);
                bus.write32(addr, self.vbr)?;
                self.r[n] = addr;
            }
            0x33 => {
                if !self.privileged() {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                let addr = self.r[n].wrapping_sub(4);
                bus.write32(addr, self.ssr)?;
                self.r[n] = addr;
            }
            0x43 => {
                if !self.privileged() {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                let addr = self.r[n].wrapping_sub(4);
                bus.write32(addr, self.spc)?;
                self.r[n] = addr;
            }
            0x53 | 0x63 | 0x73 => {
                if (self.sr & SR_DSP) == 0 {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                let val = match low {
                    0x53 => self.mod_reg,
                    0x63 => self.rs,
                    _ => self.re,
                };
                let addr = self.r[n].wrapping_sub(4);
                bus.write32(addr, val)?;
                self.r[n] = addr;
            }
            0x83 | 0x93 | 0xA3 | 0xB3 | 0xC3 | 0xD3 | 0xE3 | 0xF3 => {
                if !self.privileged() {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                let bank_idx = ((low >> 4) - 8) as usize;
                let addr = self.r[n].wrapping_sub(4);
                bus.write32(addr, self.r_bank[bank_idx])?;
                self.r[n] = addr;
            }
            // LDS.L @Rn+, {MACH,MACL,PR,SGR}
            0x06 => {
                self.mach = bus.read32(self.r[n])?;
                self.r[n] = self.r[n].wrapping_add(4);
            }
            0x16 => {
                self.macl = bus.read32(self.r[n])?;
                self.r[n] = self.r[n].wrapping_add(4);
            }
            0x26 => {
                self.pr = bus.read32(self.r[n])?;
                self.r[n] = self.r[n].wrapping_add(4);
            }
            // SH-4A LDS.L @Rn+, SGR (verified live on SH7305 silicon: privileged)
            0x36 => {
                if !self.privileged() {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                self.sgr = bus.read32(self.r[n])?;
                self.r[n] = self.r[n].wrapping_add(4);
            }
            // SH4AL-DSP LDS.L @Rn+, {DSR, A0, X0, X1, Y0, Y1} (trap when SR.DSP == 0)
            0x66 | 0x76 | 0x86 | 0x96 | 0xA6 | 0xB6 => {
                if (self.sr & SR_DSP) == 0 {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                let v = bus.read32(self.r[n])?;
                self.r[n] = self.r[n].wrapping_add(4);
                match low {
                    0x66 => self.dsp.dsr = v,
                    0x76 => self.dsp.set_a0(v),
                    0x86 => self.dsp.x0 = v,
                    0x96 => self.dsp.x1 = v,
                    0xA6 => self.dsp.y0 = v,
                    _ => self.dsp.y1 = v,
                }
            }
            // LDS Rn, {MACH,MACL,PR,SGR,DSR,A0,X0,X1,Y0,Y1} (TBR is SH-2A only; verified illegal on SH7305 silicon)
            0x0A => self.mach = self.r[n],
            0x1A => self.macl = self.r[n],
            0x2A => self.pr = self.r[n],
            // SH-4A LDS Rn, SGR (verified live on SH7305 silicon: privileged)
            0x3A => {
                if !self.privileged() {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                self.sgr = self.r[n];
            }
            0x6A | 0x7A | 0x8A | 0x9A | 0xAA | 0xBA => {
                if (self.sr & SR_DSP) == 0 {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                match low {
                    0x6A => self.dsp.dsr = self.r[n],
                    0x7A => self.dsp.set_a0(self.r[n]),
                    0x8A => self.dsp.x0 = self.r[n],
                    0x9A => self.dsp.x1 = self.r[n],
                    0xAA => self.dsp.y0 = self.r[n],
                    _ => self.dsp.y1 = self.r[n],
                }
            }
            // LDC.L @Rn+, {SR,GBR,VBR,SSR,SPC,MOD,RS,RE,DBR,R0..7_BANK}
            0x07 => {
                // Verified live on SH7305 silicon: slot-illegal (0x1A0), and allowed in User Mode when SR.DSP == 1
                if in_delay_slot {
                    self.slot_illegal(pc, op, bus, jump_immediate);
                    return Ok(());
                }
                if !self.privileged() && (self.sr & SR_DSP) == 0 {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                let v = bus.read32(self.r[n])?;
                self.r[n] = self.r[n].wrapping_add(4);
                self.ldc_sr_value(v);
            }
            0x17 => {
                self.gbr = bus.read32(self.r[n])?;
                self.r[n] = self.r[n].wrapping_add(4);
            }
            0x27 => {
                if !self.privileged() {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                self.vbr = bus.read32(self.r[n])?;
                self.r[n] = self.r[n].wrapping_add(4);
            }
            0x37 => {
                if !self.privileged() {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                self.ssr = bus.read32(self.r[n])?;
                self.r[n] = self.r[n].wrapping_add(4);
            }
            0x47 => {
                if !self.privileged() {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                self.spc = bus.read32(self.r[n])?;
                self.r[n] = self.r[n].wrapping_add(4);
            }
            0x57 | 0x67 | 0x77 => {
                if (self.sr & SR_DSP) == 0 {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                let v = bus.read32(self.r[n])?;
                self.r[n] = self.r[n].wrapping_add(4);
                match low {
                    0x57 => self.mod_reg = v,
                    0x67 => self.rs = v,
                    _ => self.re = v,
                }
            }
            0xF6 => {
                if !self.privileged() {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                self.dbr = bus.read32(self.r[n])?;
                self.r[n] = self.r[n].wrapping_add(4);
            }
            0x87 | 0x97 | 0xA7 | 0xB7 | 0xC7 | 0xD7 | 0xE7 | 0xF7 => {
                if !self.privileged() {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                let bank_idx = ((low >> 4) - 8) as usize;
                let v = bus.read32(self.r[n])?;
                self.r[n] = self.r[n].wrapping_add(4);
                self.r_bank[bank_idx] = v;
            }
            // LDC Rn, {SR,GBR,VBR,SSR,SPC,MOD,RS,RE,DBR,R0..7_BANK}
            0x0E => {
                // Verified live on SH7305 silicon: slot-illegal (0x1A0), and allowed in User Mode when SR.DSP == 1
                if in_delay_slot {
                    self.slot_illegal(pc, op, bus, jump_immediate);
                    return Ok(());
                }
                if !self.privileged() && (self.sr & SR_DSP) == 0 {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                self.ldc_sr_value(self.r[n]);
            }
            0x1E => self.gbr = self.r[n],
            0x2E => {
                if !self.privileged() {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                self.vbr = self.r[n];
            }
            0x3E => {
                if !self.privileged() {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                self.ssr = self.r[n];
            }
            0x4E => {
                if !self.privileged() {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                self.spc = self.r[n];
            }
            0x5E | 0x6E | 0x7E => {
                if (self.sr & SR_DSP) == 0 {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                match low {
                    0x5E => self.mod_reg = self.r[n],
                    0x6E => self.rs = self.r[n],
                    _ => self.re = self.r[n],
                }
            }
            0xFA => {
                if !self.privileged() {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                self.dbr = self.r[n];
            }
            0x8E | 0x9E | 0xAE | 0xBE | 0xCE | 0xDE | 0xEE | 0xFE => {
                if !self.privileged() {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                let bank_idx = ((low >> 4) - 8) as usize;
                self.r_bank[bank_idx] = self.r[n];
            }
            _ => {
                self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
            }
        }
        Ok(())
    }

    fn exec_6(&mut self, op: u16, n: usize, m: usize, bus: &mut Bus) -> Result<(), BusError> {
        match op & 0xF {
            0x0 => self.r[n] = (bus.read8(self.r[m])? as i8) as i32 as u32,
            0x1 => self.r[n] = (bus.read16(self.r[m])? as i16) as i32 as u32,
            0x2 => self.r[n] = bus.read32(self.r[m])?,
            0x3 => self.r[n] = self.r[m],
            0x4 => {
                let v = (bus.read8(self.r[m])? as i8) as i32 as u32;
                self.r[m] = self.r[m].wrapping_add(1);
                self.r[n] = v;
            }
            0x5 => {
                let v = (bus.read16(self.r[m])? as i16) as i32 as u32;
                self.r[m] = self.r[m].wrapping_add(2);
                self.r[n] = v;
            }
            0x6 => {
                let v = bus.read32(self.r[m])?;
                self.r[m] = self.r[m].wrapping_add(4);
                self.r[n] = v;
            }
            0x7 => self.r[n] = !self.r[m],
            0x8 => {
                let v = self.r[m];
                self.r[n] = (v & 0xFFFF_0000) | ((v & 0xFF) << 8) | ((v >> 8) & 0xFF);
            }
            0x9 => {
                self.r[n] = self.r[m].rotate_left(16);
            }
            0xA => {
                // NEGC Rm, Rn
                let borrow = if self.t_bit() { 1u64 } else { 0u64 };
                let rm = self.r[m] as u64;
                let res = 0u64.wrapping_sub(rm).wrapping_sub(borrow);
                self.r[n] = res as u32;
                self.set_t(rm + borrow != 0);
            }
            0xB => self.r[n] = 0u32.wrapping_sub(self.r[m]),
            0xC => self.r[n] = self.r[m] & 0xFF,
            0xD => self.r[n] = self.r[m] & 0xFFFF,
            0xE => self.r[n] = (self.r[m] as i8) as i32 as u32,
            0xF => self.r[n] = (self.r[m] as i16) as i32 as u32,
            _ => unreachable!(),
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_8(
        &mut self,
        op: u16,
        pc: u32,
        sub: usize,
        m: usize,
        d4: u32,
        s8: u32,
        in_delay_slot: bool,
        bus: &mut Bus,
        jump_immediate: &mut Option<u32>,
        new_delayed: &mut Option<u32>,
    ) -> Result<(), BusError> {
        match sub {
            0x0 => bus.write8(self.r[m].wrapping_add(d4), self.r[0] as u8)?,
            0x1 => bus.write16(self.r[m].wrapping_add(d4 * 2), self.r[0] as u16)?,
            // SETRC #imm (SH4AL-DSP; traps EXPEVT=0x180 when SR.DSP == 0, verified on silicon)
            0x2 => {
                if (self.sr & SR_DSP) == 0 {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                self.set_rc((op & 0xFF) as u32);
            }
            0x4 => {
                self.r[0] = (bus.read8(self.r[m].wrapping_add(d4))? as i8) as i32 as u32;
            }
            0x5 => {
                self.r[0] = (bus.read16(self.r[m].wrapping_add(d4 * 2))? as i16) as i32 as u32;
            }
            0x8 => self.set_t(self.r[0] == s8),
            // BT disp (no delay slot)
            0x9 => {
                if in_delay_slot {
                    self.slot_illegal(pc, op, bus, jump_immediate);
                    return Ok(());
                }
                if self.t_bit() {
                    let disp = (op as i8) as i32;
                    *jump_immediate = Some(pc.wrapping_add(4).wrapping_add((disp * 2) as u32));
                }
            }
            // 8Aii: SH4AL-DSP repeat count variant (sets RE |= 1, clears SR.RF, sets SR.RC; traps when SR.DSP == 0)
            0xA => {
                if (self.sr & SR_DSP) == 0 {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                self.set_rc_re1((op & 0xFF) as u32);
            }
            // BF disp (no delay slot)
            0xB => {
                if in_delay_slot {
                    self.slot_illegal(pc, op, bus, jump_immediate);
                    return Ok(());
                }
                if !self.t_bit() {
                    let disp = (op as i8) as i32;
                    *jump_immediate = Some(pc.wrapping_add(4).wrapping_add((disp * 2) as u32));
                }
            }
            // LDRS @(disp*2, PC) (SH4AL-DSP repeat start; traps when SR.DSP == 0, verified on silicon)
            0xC => {
                if in_delay_slot {
                    self.slot_illegal(pc, op, bus, jump_immediate);
                    return Ok(());
                }
                if (self.sr & SR_DSP) == 0 {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                let disp = (op & 0xFF) as u32;
                self.rs = pc.wrapping_add(4).wrapping_add(disp * 2);
            }
            // BT/S disp (delayed)
            0xD => {
                if in_delay_slot {
                    self.slot_illegal(pc, op, bus, jump_immediate);
                    return Ok(());
                }
                if self.t_bit() {
                    let disp = (op as i8) as i32;
                    *new_delayed = Some(pc.wrapping_add(4).wrapping_add((disp * 2) as u32));
                }
            }
            // LDRE @(disp*2, PC) (SH4AL-DSP repeat end; traps when SR.DSP == 0, verified on silicon)
            0xE => {
                if in_delay_slot {
                    self.slot_illegal(pc, op, bus, jump_immediate);
                    return Ok(());
                }
                if (self.sr & SR_DSP) == 0 {
                    self.illegal(pc, op, in_delay_slot, bus, jump_immediate);
                    return Ok(());
                }
                let disp = (op & 0xFF) as u32;
                self.re = pc.wrapping_add(4).wrapping_add(disp * 2);
            }
            // BF/S disp (delayed)
            0xF => {
                if in_delay_slot {
                    self.slot_illegal(pc, op, bus, jump_immediate);
                    return Ok(());
                }
                if !self.t_bit() {
                    let disp = (op as i8) as i32;
                    *new_delayed = Some(pc.wrapping_add(4).wrapping_add((disp * 2) as u32));
                }
            }
            _ => self.illegal(pc, op, in_delay_slot, bus, jump_immediate),
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_c(
        &mut self,
        op: u16,
        pc: u32,
        sub: usize,
        d8: u32,
        in_delay_slot: bool,
        bus: &mut Bus,
        jump_immediate: &mut Option<u32>,
    ) -> Result<(), BusError> {
        match sub {
            0x0 => bus.write8(self.gbr.wrapping_add(d8), self.r[0] as u8)?,
            0x1 => bus.write16(self.gbr.wrapping_add(d8 * 2), self.r[0] as u16)?,
            0x2 => bus.write32(self.gbr.wrapping_add(d8 * 4), self.r[0])?,
            // TRAPA #imm
            0x3 => {
                if in_delay_slot {
                    self.slot_illegal(pc, op, bus, jump_immediate);
                    return Ok(());
                }
                bus.tra = d8 << 2;
                self.raise_exception(bus, 0x160, 0x100, pc.wrapping_add(2));
                *jump_immediate = Some(self.pc);
            }
            0x4 => self.r[0] = (bus.read8(self.gbr.wrapping_add(d8))? as i8) as i32 as u32,
            0x5 => self.r[0] = (bus.read16(self.gbr.wrapping_add(d8 * 2))? as i16) as i32 as u32,
            0x6 => self.r[0] = bus.read32(self.gbr.wrapping_add(d8 * 4))?,
            // MOVA @(disp*4, PC), R0
            0x7 => {
                if in_delay_slot {
                    self.slot_illegal(pc, op, bus, jump_immediate);
                    return Ok(());
                }
                self.r[0] = (pc.wrapping_add(4) & !3).wrapping_add(d8 * 4);
            }
            0x8 => self.set_t((self.r[0] & d8) == 0),
            0x9 => self.r[0] &= d8,
            0xA => self.r[0] ^= d8,
            0xB => self.r[0] |= d8,
            0xC => {
                let v = bus.read8(self.r[0].wrapping_add(self.gbr))?;
                self.set_t((v & (d8 as u8)) == 0);
            }
            0xD => {
                let addr = self.r[0].wrapping_add(self.gbr);
                let v = bus.read8(addr)?;
                bus.write8(addr, v & (d8 as u8))?;
            }
            0xE => {
                let addr = self.r[0].wrapping_add(self.gbr);
                let v = bus.read8(addr)?;
                bus.write8(addr, v ^ (d8 as u8))?;
            }
            0xF => {
                let addr = self.r[0].wrapping_add(self.gbr);
                let v = bus.read8(addr)?;
                bus.write8(addr, v | (d8 as u8))?;
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    fn illegal(
        &mut self,
        pc: u32,
        op: u16,
        in_delay_slot: bool,
        bus: &mut Bus,
        jump_immediate: &mut Option<u32>,
    ) {
        self.last_illegal = Some((pc, op));
        if in_delay_slot {
            self.raise_exception(bus, 0x1A0, 0x100, self.branch_pc);
        } else {
            self.raise_exception(bus, 0x180, 0x100, pc);
        }
        *jump_immediate = Some(self.pc);
    }

    fn slot_illegal(&mut self, pc: u32, op: u16, bus: &mut Bus, jump_immediate: &mut Option<u32>) {
        self.last_illegal = Some((pc, op));
        self.raise_exception(bus, 0x1A0, 0x100, self.branch_pc);
        *jump_immediate = Some(self.pc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load_ops(bus: &mut Bus, ops: &[u16]) {
        for (i, &op) in ops.iter().enumerate() {
            let bytes = op.to_be_bytes();
            bus.flash[i * 2] = bytes[0];
            bus.flash[i * 2 + 1] = bytes[1];
        }
    }

    #[test]
    fn arithmetic_and_delayed_branch() {
        let mut bus = Bus::new();
        let mut cpu = Cpu::new();
        // 0: mov #10, r1        (E10A)
        // 2: mov #0, r2         (E200)
        // loop (4):
        // 4: add r1, r2         (321C)
        // 6: dt r1              (4110)
        // 8: bf/s 4             (8FFC) -> disp = -4 (pc=8 -> 8+4+(-8)=4)
        // A: nop                (0009)
        // C: nop                (0009)
        load_ops(
            &mut bus,
            &[0xE10A, 0xE200, 0x321C, 0x4110, 0x8FFC, 0x0009, 0x0009],
        );

        for _ in 0..50 {
            if cpu.pc == 0xA000_000C {
                break;
            }
            cpu.step(&mut bus);
        }
        assert_eq!(cpu.r[1], 0);
        assert_eq!(cpu.r[2], 55); // 10 + 9 + ... + 1
        assert_eq!(cpu.pc, 0xA000_000C);
    }

    #[test]
    fn sh4_unsigned_division_using_div1() {
        // Compute 100 / 7 = 14 remainder 2 using SH-4 DIV0U + 32x (ROTCL + DIV1)
        let mut bus = Bus::new();
        let mut cpu = Cpu::new();
        let mut ops = vec![0x0019u16]; // DIV0U
        for _ in 0..32 {
            ops.push(0x4124); // ROTCL R1 (dividend/quotient)
            ops.push(0x3234); // DIV1 R3, R2 (remainder, divisor)
        }
        ops.push(0x4124); // final ROTCL R1
        load_ops(&mut bus, &ops);

        cpu.r[1] = 100; // dividend
        cpu.r[2] = 0; // high/remainder
        cpu.r[3] = 7; // divisor

        for _ in 0..ops.len() {
            cpu.step(&mut bus);
        }
        // Non-restoring division: quotient is exact in R1; if T == 0, restore remainder with +R3
        let rem = if cpu.t_bit() {
            cpu.r[2]
        } else {
            cpu.r[2].wrapping_add(cpu.r[3])
        };
        assert_eq!(cpu.r[1], 14);
        assert_eq!(rem, 2);
    }

    #[test]
    fn trapa_and_rte_swap_register_banks() {
        let mut bus = Bus::new();
        let mut cpu = Cpu::new();
        // Set VBR = 0xA000_0000, clear RB=0 and BL=0 so TRAPA flips RB to 1
        cpu.vbr = 0xA000_0000;
        cpu.set_sr(SR_MD);
        cpu.r[0] = 0x1234_5678;

        // 0x000: trapa #0x20 (C320)
        // 0x002: nop         (0009)
        load_ops(&mut bus, &[0xC320, 0x0009]);

        // Handler at 0x100: mov #0x42, r0 (E042); rte (002B); nop (0009)
        for (i, &op) in [0xE042u16, 0x002B, 0x0009].iter().enumerate() {
            let b = op.to_be_bytes();
            bus.flash[0x100 + i * 2] = b[0];
            bus.flash[0x100 + i * 2 + 1] = b[1];
        }

        cpu.step(&mut bus); // TRAPA
        assert_eq!(cpu.pc, 0xA000_0100);
        assert_eq!(bus.tra, 0x20 << 2);
        assert_eq!(bus.expevt, 0x160);

        cpu.step(&mut bus); // mov #0x42, r0 (in bank 1)
        assert_eq!(cpu.r[0], 0x42);

        cpu.step(&mut bus); // rte
        cpu.step(&mut bus); // delay slot nop -> returns to 0xA000_0002 with bank 0 restored
        assert_eq!(cpu.pc, 0xA000_0002);
        assert_eq!(cpu.r[0], 0x1234_5678);
    }

    #[test]
    fn movua_reads_unaligned_big_endian() {
        let mut bus = Bus::new();
        let mut cpu = Cpu::new();
        bus.ram[1..5].copy_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
        cpu.r[1] = 0x8800_0001; // unaligned
        // 41A9: movua.l @r1, r0; 41E9: movua.l @r1+, r0
        load_ops(&mut bus, &[0x41A9, 0x41E9]);

        cpu.step(&mut bus);
        assert_eq!(cpu.r[0], 0xDEAD_BEEF);
        assert_eq!(cpu.r[1], 0x8800_0001);

        cpu.r[0] = 0;
        cpu.step(&mut bus);
        assert_eq!(cpu.r[0], 0xDEAD_BEEF);
        assert_eq!(cpu.r[1], 0x8800_0005);
    }

    #[test]
    fn mac_saturation_respects_sr_s() {
        let mut bus = Bus::new();
        let mut cpu = Cpu::new();
        // Put 0x7FFF (32767) and 0x7FFF in RAM for MAC.W
        bus.ram[0..4].copy_from_slice(&[0x7F, 0xFF, 0x7F, 0xFF]);
        cpu.r[1] = 0x8800_0000;
        cpu.r[2] = 0x8800_0002;
        cpu.macl = 0x7FFF_0000; // near i32::MAX
        cpu.mach = 0x1234_5678;
        // 0058: sets; 412F: mac.w @r2+, @r1+
        load_ops(&mut bus, &[0x0058, 0x412F]);

        cpu.step(&mut bus); // SETS
        cpu.step(&mut bus); // MAC.W (overflows i32::MAX -> clamps, sets MACH = 1 per SH7305 silicon)
        assert_eq!(cpu.macl, i32::MAX as u32);
        assert_eq!(cpu.mach, 1);
    }

    #[test]
    fn movli_movco_tracks_reservation() {
        let mut bus = Bus::new();
        let mut cpu = Cpu::new();
        bus.ram[0..4].copy_from_slice(&0x1122_3344u32.to_be_bytes());
        cpu.r[1] = 0x8800_0000;
        // 0173: movco.l r0, @r1 (no reservation -> T=0, no write)
        // 0163: movli.l @r1, r0 (sets reservation)
        // E055: mov #0x55, r0
        // 0173: movco.l r0, @r1 (succeeds -> T=1, writes 0x55)
        load_ops(&mut bus, &[0x0173, 0x0163, 0xE055, 0x0173]);

        cpu.r[0] = 0x99;
        cpu.step(&mut bus);
        assert!(!cpu.t_bit());
        assert_eq!(bus.read32(0x8800_0000).unwrap(), 0x1122_3344);

        cpu.step(&mut bus); // movli.l
        assert_eq!(cpu.r[0], 0x1122_3344);
        cpu.step(&mut bus); // mov #0x55, r0
        cpu.step(&mut bus); // movco.l
        assert!(cpu.t_bit());
        assert_eq!(bus.read32(0x8800_0000).unwrap(), 0x55);
    }

    #[test]
    fn slot_illegal_and_user_mode_privilege_checks() {
        let mut bus = Bus::new();
        let mut cpu = Cpu::new();
        cpu.vbr = 0xA000_0000;
        cpu.set_sr(SR_MD); // Clear SR.BL so exceptions vector instead of resetting
        // BRA +0 (A000) followed by RTS (000B) in delay slot -> slot illegal (0x1A0)
        load_ops(&mut bus, &[0xA000, 0x000B]);
        cpu.step(&mut bus); // BRA
        cpu.step(&mut bus); // RTS in delay slot
        assert_eq!(bus.expevt, 0x1A0);
        assert_eq!(cpu.spc, 0xA000_0000);

        // Exception while SR.BL == 1 triggers CPU reset to 0xA000_0000 per SH-4A spec
        cpu.reset();
        cpu.vbr = 0x8800_0000;
        cpu.pc = 0xA000_0000;
        load_ops(&mut bus, &[0xFFFF]); // illegal opcode while SR.BL == 1
        cpu.step(&mut bus);
        assert_eq!(cpu.pc, RESET_PC);
        assert_eq!(cpu.vbr, 0);
        assert_eq!(bus.expevt, 0x000);

        // User mode executing SLEEP (001B) -> general illegal (0x180)
        cpu.reset();
        cpu.vbr = 0xA000_0000;
        // Map P0 0x0000_0000 -> physical 0x0000_0000, PR=2 (user R)
        bus.pteh = 0x0000_0000;
        bus.ptel = (1 << 8) | (2 << 5) | (1 << 4);
        bus.ldtlb();
        bus.mmucr |= 1;
        load_ops(&mut bus, &[0x001B]); // SLEEP
        cpu.pc = 0x0000_0000;
        cpu.set_sr(0); // User mode (SR.MD = 0, SR.BL = 0)
        cpu.step(&mut bus);
        assert_eq!(bus.expevt, 0x180);
        assert!(cpu.privileged());
    }

    #[test]
    fn div1_same_register_uses_pre_shift_rm() {
        let mut bus = Bus::new();
        let mut cpu = Cpu::new();
        // DIV1 R0, R0 (0x3004): must read Rm before shifting Rn left
        load_ops(&mut bus, &[0x0019, 0x3004]); // div0u; div1 r0, r0
        cpu.r[0] = 0x4000_0000;
        cpu.step(&mut bus); // div0u (M=0, Q=0, T=0)
        cpu.step(&mut bus); // div1 r0, r0 -> (0x4000_0000<<1) - 0x4000_0000 = 0x4000_0000
        assert_eq!(cpu.r[0], 0x4000_0000);
        assert!(cpu.t_bit());
    }

    #[test]
    fn rte_delay_slot_fetches_in_kernel_mode_before_dropping_to_user() {
        let mut bus = Bus::new();
        let mut cpu = Cpu::new();
        // Map P0 0x0000_0000 -> phys 0x0800_1000 (PR=3 user RW, V=1, D=1, SH=1)
        bus.pteh = 0x0000_0000;
        bus.ptel = 0x0800_1000 | 0x0176;
        bus.ldtlb();
        bus.mmucr |= 1;
        // Put `mov #0x2A, r0` (0xE02A) in user page at phys 0x0800_1000
        bus.write16(0xA800_1000, 0xE02A).unwrap();
        // Kernel RTE; NOP at P2 0xA000_0000
        load_ops(&mut bus, &[0x002B, 0x0009]);
        cpu.vbr = 0xA000_1000;
        cpu.set_sr(SR_MD); // Privileged, BL=0
        cpu.spc = 0x0000_0000;
        cpu.ssr = 0x0000_0000; // User mode (MD=0)

        cpu.step(&mut bus); // RTE
        cpu.step(&mut bus); // Delay slot NOP in P2 must NOT address-error!
        assert_eq!(cpu.pc, 0x0000_0000);
        assert!(!cpu.privileged());
        cpu.step(&mut bus); // User `mov #0x2A, r0`
        assert_eq!(cpu.r[0], 0x2A);
    }

    #[test]
    fn sleep_wakes_and_vectors_on_irq_even_when_sr_bl_is_set() {
        let mut bus = Bus::new();
        let mut cpu = Cpu::new();
        cpu.vbr = 0xA000_1000;
        // Set SR.MD=1, SR.BL=1, IMASK=0
        cpu.set_sr(SR_MD | SR_BL);
        // Raise an unmasked level-5 interrupt (TMU0 = 0x400) while NOT sleeping -> deferred because SR.BL=1
        bus.intc.write16(0xA408_0000, 0x5000); // IPRA priority 5 for TMU0
        bus.intc.write8(0xA408_00D0, 1 << 4); // IMCR4: unmask TMU0
        bus.intc.raise(0x400);
        assert!(!cpu.check_interrupt(&mut bus));
        assert_eq!(cpu.pc, RESET_PC);

        // Execute SLEEP (0x001B) with SR.BL=1 -> CPU enters sleep, then interrupt wakes & vectors
        load_ops(&mut bus, &[0x001B, 0x0009]);
        cpu.step(&mut bus);
        assert!(cpu.sleeping);
        assert!(cpu.check_interrupt(&mut bus));
        assert!(!cpu.sleeping);
        assert_eq!(cpu.pc, 0xA000_1600); // VBR + 0x600
        assert_eq!(cpu.spc, RESET_PC + 2);
        assert_eq!(bus.intevt, 0x400);
    }

    #[test]
    fn sr_mask_strips_fd_and_tbr_ops_trap_as_illegal() {
        let mut bus = Bus::new();
        let mut cpu = Cpu::new();
        cpu.vbr = 0xA000_2000;
        cpu.set_sr(SR_MD); // privileged, BL=0

        // LDC R0, SR (0x400E) must keep SH4AL-DSP RC/DSP/DMY/DMX bits and strip FPU FD (bit 15)
        load_ops(&mut bus, &[0x400E, 0x0002, 0x004A]); // ldc r0,sr; stc sr,r0; sts tbr,r0
        cpu.r[0] = SR_MD | SR_FD | SR_DSP | (1 << 11) | (1 << 10) | (0x123 << 16);
        cpu.step(&mut bus);
        cpu.step(&mut bus);
        assert_eq!(cpu.sr & SR_FD, 0);
        assert_eq!(cpu.sr & SR_DSP, SR_DSP);
        assert_eq!((cpu.sr & SR_RC_MASK) >> 16, 0x123);
        assert_eq!(cpu.r[0], cpu.sr);

        // STS TBR, R0 (0x004A) is SH-2A only -> traps EXPEVT=0x180 on SH7305
        cpu.step(&mut bus);
        assert_eq!(bus.expevt, 0x180);
        assert_eq!(cpu.pc, 0xA000_2100);

        // LDS R0, TBR (0x404A) also traps EXPEVT=0x180
        cpu.pc = RESET_PC;
        cpu.set_sr(SR_MD);
        bus.expevt = 0;
        load_ops(&mut bus, &[0x404A]);
        cpu.step(&mut bus);
        assert_eq!(bus.expevt, 0x180);
        assert_eq!(cpu.pc, 0xA000_2100);
    }

    #[test]
    fn dsp_instructions_trap_when_sr_dsp_is_zero_and_run_parallel_when_enabled() {
        let mut bus = Bus::new();
        let mut cpu = Cpu::new();
        cpu.vbr = 0xA000_2000;

        // With SR.DSP == 0, MOVS.W X0, @R4 (0xF485) traps EXPEVT=0x180
        cpu.set_sr(SR_MD);
        load_ops(&mut bus, &[0xF485]);
        cpu.step(&mut bus);
        assert_eq!(bus.expevt, 0x180);
        assert_eq!(cpu.pc, 0xA000_2100);

        // With SR.DSP == 1, 32-bit parallel MOVX.W @R4+,X0 + MOVY.W @R6+,Y0 + PADD X0,Y0,A0
        // reads OLD X0/Y0 for PADD while loading NEW X0/Y0 from XRAM/YRAM
        cpu.pc = RESET_PC;
        cpu.set_sr(SR_MD | SR_DSP);
        bus.expevt = 0;
        bus.write16(0xE500_7000, 0x1111).unwrap();
        bus.write16(0xE501_7000, 0x2222).unwrap();
        cpu.r[4] = 0xE500_7000;
        cpu.r[6] = 0xE501_7000;
        cpu.dsp.x0 = 0x0003_0000;
        cpu.dsp.y0 = 0x0004_0000;
        // 0xF80A (MOVX.W @R4+, X0; MOVY.W @R6+, Y0; 32-bit prefix) + 0xB107 (PADD X0, Y0, A0)
        load_ops(&mut bus, &[0xF80A, 0xB107]);
        cpu.step(&mut bus);
        assert_eq!(cpu.pc, RESET_PC + 4);
        assert_eq!(cpu.dsp.a0_lo(), 0x0007_0000); // sum of OLD X0 + Y0
        assert_eq!(cpu.dsp.x0, 0x1111_0000); // loaded from XRAM
        assert_eq!(cpu.dsp.y0, 0x2222_0000); // loaded from YRAM
        assert_eq!(cpu.r[4], 0xE500_7002);
        assert_eq!(cpu.r[6], 0xE501_7002);
    }

    #[test]
    fn repeat_loop_executes_count_and_respects_two_insn_arming_delay() {
        let mut bus = Bus::new();
        let mut cpu = Cpu::new();
        cpu.set_sr(SR_MD | SR_DSP);

        // Properly armed loop: RE is 3 instructions after SETRC
        // 0x00: LDRS @(2*2, PC) -> 0x08 (0x8C02)
        // 0x02: LDRE @(2*2, PC) -> 0x0A (0x8E02)
        // 0x04: SETRC #4                 (0x8204) -> repeat_arm_delay: 3 -> 2
        // 0x06: NOP                      (0x0009) -> repeat_arm_delay: 2 -> 1
        // 0x08: ADD #1, R0               (0x7001) -> repeat_arm_delay: 1 -> 0 (RS)
        // 0x0A: ADD #10, R1              (0x710A) -> repeat_arm_delay == 0, PC == RE -> loops!
        // 0x0C: NOP                      (0x0009)
        load_ops(
            &mut bus,
            &[0x8C02, 0x8E02, 0x8204, 0x0009, 0x7001, 0x710A, 0x0009],
        );
        for _ in 0..12 {
            cpu.step(&mut bus);
        }
        assert_eq!(cpu.r[0], 4);
        assert_eq!(cpu.r[1], 40);
        assert_eq!(cpu.pc, RESET_PC + 0x0C);
        // Verified live on SH7305 silicon: SETRC repeat loop clears SR.RF and leaves SR.RC == 1 on exit
        assert_eq!(cpu.sr & SR_RF_MASK, 0);
        assert_eq!((cpu.sr & SR_RC_MASK) >> 16, 1);

        // Silicon arming-delay edge case: RE only 2 instructions after SETRC does NOT fire
        cpu.reset();
        cpu.set_sr(SR_MD | SR_DSP);
        // 0x00: LDRS @(1*2, PC) -> 0x06 (0x8C01)
        // 0x02: LDRE @(1*2, PC) -> 0x08 (0x8E01)
        // 0x04: SETRC #3                 (0x8203) -> delay 3 -> 2
        // 0x06: ADD #1, R0               (0x7001) -> delay 2 -> 1 (RS)
        // 0x08: ADD #1, R1               (0x7101) -> delay 1 -> 0 (RE, NOT armed yet -> falls through!)
        // 0x0A: NOP                      (0x0009)
        load_ops(&mut bus, &[0x8C01, 0x8E01, 0x8203, 0x7001, 0x7101, 0x0009]);
        for _ in 0..5 {
            cpu.step(&mut bus);
        }
        assert_eq!(cpu.r[0], 1);
        assert_eq!(cpu.r[1], 1);
        assert_eq!(cpu.pc, RESET_PC + 0x0A);
    }

    #[test]
    fn silicon_verified_dsp_gating_user_sr_mask_and_new_opcodes() {
        let mut bus = Bus::new();
        let mut cpu = Cpu::new();
        cpu.vbr = 0xA800_1000;

        // 1. SR_VALID_MASK preserves SR.RF (bits 3..2) in kernel mode (verified live: 0x4F00_1FFF)
        cpu.set_sr(0xCF00_FFFF);
        assert_eq!(cpu.sr, 0x4F00_1FFF);

        // 2. DSP reg STC/LDC/STS/LDS trap EXPEVT=0x180 when SR.DSP == 0
        cpu.reset();
        cpu.vbr = 0xA800_1000;
        cpu.set_sr(SR_MD); // DSP=0
        load_ops(&mut bus, &[0x0052, 0x006A, 0x0088, 0x4034, 0x8A03]);
        for &(i, expected_op) in &[
            (0u32, 0x0052u16),
            (1, 0x006A),
            (2, 0x0088),
            (3, 0x4034),
            (4, 0x8A03),
        ] {
            cpu.pc = RESET_PC + i * 2;
            cpu.set_sr(SR_MD);
            bus.expevt = 0;
            cpu.step(&mut bus);
            assert_eq!(
                bus.expevt, 0x180,
                "op 0x{expected_op:04X} must trap when SR.DSP==0"
            );
        }

        // 3. User-mode STC SR / LDC SR: allowed when SR.DSP==1, LDC writes ONLY USER_SR_DSP_MASK
        cpu.reset();
        bus.expevt = 0;
        cpu.vbr = 0xA800_1000;
        // Put code in P0 RAM (0x0800_0200, MMU off) so user mode can fetch
        let base = 0x0800_0200u32;
        for (i, &op) in [0x0002u16, 0x410E, 0x0002, 0x0098, 0x00C8, 0x0088, 0x0043]
            .iter()
            .enumerate()
        {
            bus.write16(base + (i as u32) * 2, op).unwrap();
        }
        cpu.pc = base;
        cpu.set_sr(SR_DSP | 0x0000_0051); // MD=0, DSP=1, IMASK=5, T=1
        cpu.r[1] = 0x7FFF_FFFF; // attempt to escalate MD/RB/BL/IMASK/S/T + set RC/DMY/DMX/RF
        cpu.step(&mut bus); // STC SR, R0
        assert_eq!(cpu.r[0], SR_DSP | 0x0000_0051);
        cpu.step(&mut bus); // LDC R1, SR (user mode with DSP=1)
        assert_eq!(cpu.sr, (SR_DSP | 0x0000_0051) | USER_SR_DSP_MASK);
        assert!(!cpu.privileged());
        cpu.step(&mut bus); // STC SR, R0
        assert_eq!(cpu.r[0], cpu.sr);
        // SETDMX (0x0098), SETDMY (0x00C8), CLRDMXY (0x0088), NOP hint (0x0043) in user mode
        cpu.step(&mut bus);
        assert_eq!(cpu.sr & (SR_DMX | SR_DMY), SR_DMX);
        cpu.step(&mut bus);
        assert_eq!(cpu.sr & (SR_DMX | SR_DMY), SR_DMY);
        cpu.step(&mut bus);
        assert_eq!(cpu.sr & (SR_DMX | SR_DMY), 0);
        cpu.step(&mut bus); // 0x0043 pure NOP
        assert_eq!(bus.expevt, 0);

        // 4. LDS/LDS.L SGR (0x4n3A / 0x4n36) privileged; slot-illegal LDC SR / PREFI / ICBI
        cpu.reset();
        bus.privileged = true;
        bus.expevt = 0;
        cpu.vbr = 0xA800_1000;
        cpu.set_sr(SR_MD);
        cpu.r[2] = 0xCAFE_1234;
        cpu.r[3] = 0xA800_0300;
        bus.write32(0xA800_0300, 0xBEEF_5678).unwrap();
        // 423A: lds r2, sgr; 003A: stc sgr, r0; 4336: lds.l @r3+, sgr; 013A: stc sgr, r1
        // A000; 400E (BRA +0; LDC R0, SR -> slot illegal 0x1A0!)
        load_ops(&mut bus, &[0x423A, 0x003A, 0x4336, 0x013A, 0xA000, 0x400E]);
        for _ in 0..4 {
            cpu.step(&mut bus);
        }
        assert_eq!(cpu.r[0], 0xCAFE_1234);
        assert_eq!(cpu.r[1], 0xBEEF_5678);
        assert_eq!(cpu.r[3], 0xA800_0304);
        cpu.step(&mut bus); // BRA +0
        cpu.step(&mut bus); // LDC R0, SR in delay slot -> 0x1A0
        assert_eq!(bus.expevt, 0x1A0);

        // 5. 32-bit parallel DSP allowed in branch delay slot + RTE kernel->user word-2 fetch
        cpu.reset();
        bus.privileged = true;
        bus.expevt = 0;
        cpu.vbr = 0xA800_1000;
        cpu.set_sr(SR_MD | SR_DSP);
        cpu.spc = 0x0800_0400; // user target
        cpu.ssr = SR_DSP; // drops to user mode (MD=0, DSP=1)
        cpu.dsp.x0 = 0x0001_0000;
        cpu.dsp.y0 = 0x0002_0000;
        // At P2 RESET_PC: RTE (0x002B); parallel PADD X0, Y0, A0 (0xF800, 0xB107)
        load_ops(&mut bus, &[0x002B, 0xF800, 0xB107]);
        cpu.step(&mut bus); // RTE
        cpu.step(&mut bus); // 32-bit DSP in RTE delay slot fetches op2 in kernel mode without AddressError!
        assert_eq!(bus.expevt, 0);
        assert_eq!(cpu.pc, 0x0800_0400);
        assert_eq!(cpu.dsp.a0_lo(), 0x0003_0000);
    }

    #[test]
    fn tas_b_is_fault_atomic_and_op8a_repeat_loop_clears_rc_and_keeps_re0() {
        let mut bus = Bus::new();
        let mut cpu = Cpu::new();
        cpu.vbr = 0xA800_1000;

        // 1. TAS.B @R2 faulting on InitialPageWrite (D=0) must NOT mutate SR.T
        bus.mmucr = 1; // AT=1
        bus.pteh = 0x0000_0010; // ASID=0x10
        // Map 0x0020_0000 -> 0x0800_0500 (4K, V=1, D=0, PR=3)
        bus.write32(0xF600_0000, 0x0020_0110).unwrap();
        bus.write32(0xF700_0000, 0x0800_0172).unwrap();
        bus.write8(0xA800_0500, 0x00).unwrap(); // zero byte -> would set T=1 if not fault-atomic!
        cpu.set_sr(SR_MD); // T=0
        cpu.r[2] = 0x0020_0500;
        load_ops(&mut bus, &[0x421B]); // TAS.B @R2
        cpu.step(&mut bus);
        assert_eq!(bus.expevt, 0x080); // Initial Page Write
        assert_eq!(cpu.ssr & SR_T, 0, "TAS.B write fault must not modify SR.T");

        // 2. 0x8A03 repeat loop (RE |= 1) runs 3 iterations, clears both RC and RF, leaves RE[0] == 1
        cpu.reset();
        bus.mmucr = 0;
        cpu.set_sr(SR_MD | SR_DSP);
        // +0: LDRS +3 (+10), +2: LDRE +3 (+12), +4: 0x8A03, +6: NOP, +8: NOP, +10: ADD #1, R2, +12: ADD #1, R2, +14: NOP
        load_ops(
            &mut bus,
            &[
                0x8C03, 0x8E03, 0x8A03, 0x0009, 0x0009, 0x7201, 0x7201, 0x0009,
            ],
        );
        for _ in 0..32 {
            if cpu.pc == RESET_PC + 14 {
                break;
            }
            cpu.step(&mut bus);
        }
        assert_eq!(cpu.r[2], 6);
        assert_eq!(cpu.sr & (SR_RC_MASK | SR_RF_MASK), 0);
        assert_eq!(cpu.re & 1, 1);

        // 3. SETRC repeat loop (RE even, RF>=2): STC SR at RE+2 sees RC=1/RF=0; next insn clears RC->0
        cpu.reset();
        cpu.set_sr(SR_MD | SR_DSP);
        // +0: LDRS +3 (+10), +2: LDRE +3 (+12), +4: SETRC #3, +6: NOP, +8: NOP,
        // +10: ADD #1, R2, +12: ADD #1, R2, +14: STC SR, R3 (RE+2), +16: STC SR, R4 (RE+4)
        load_ops(
            &mut bus,
            &[
                0x8C03, 0x8E03, 0x8203, 0x0009, 0x0009, 0x7201, 0x7201, 0x0302, 0x0402,
            ],
        );
        for _ in 0..32 {
            if cpu.pc == RESET_PC + 18 {
                break;
            }
            cpu.step(&mut bus);
        }
        assert_eq!(cpu.r[2], 6);
        assert_eq!(cpu.r[3] & (SR_RC_MASK | SR_RF_MASK), 1 << 16); // RE+2: RC=1, RF=0
        assert_eq!(cpu.r[4] & (SR_RC_MASK | SR_RF_MASK), 0); // RE+4: RC=0, RF=0
        assert_eq!(cpu.re, (RESET_PC + 14) | 1); // RF>=2 completion sets RE = (RE + 2) | 1

        // 4. Verified live on SH7305 silicon (`dsp-explore` A1 -> A2):
        //    LDRS/LDRE preserve SR.RF, A1 leaves RE odd so A2's `SETRC #5` before `LDRS`/`LDRE`
        //    sets RF=0, and RF=0 with even RE repeats only the single instruction at `RE - 2`
        //    (setting RS = RE = (RE - 2) | 1 on completion, running the body prologue only once).
        let base = RESET_PC + 18;
        cpu.r[1] = 0;
        cpu.r[2] = 0;
        let ops: [u16; 9] = [
            0x8205, // +0:  setrc #5 (RE is odd from A1 -> RF=0)
            0x8C01, // +2:  ldrs +1 -> +8 (preserves RF=0)
            0x8E03, // +4:  ldre +3 -> +14 (preserves RF=0)
            0x0009, // +6:  nop
            0x7107, // +8:  add #7, r1 (RS)
            0x7201, // +10: add #1, r2
            0x0009, // +12: nop (RE - 2: repeated 5 times!)
            0x0009, // +14: nop (RE)
            0x0009, // +16: sentinel
        ];
        for (i, &op) in ops.iter().enumerate() {
            let off = 18 + i * 2;
            bus.flash[off..off + 2].copy_from_slice(&op.to_be_bytes());
        }
        for _ in 0..32 {
            if cpu.pc == base + 16 {
                break;
            }
            cpu.step(&mut bus);
        }
        assert_eq!(cpu.r[1], 7);
        assert_eq!(cpu.r[2], 1);
        assert_eq!(cpu.sr & (SR_RC_MASK | SR_RF_MASK), 0);
        assert_eq!(cpu.rs, (base + 12) | 1);
        assert_eq!(cpu.re, (base + 12) | 1);
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    fn verify_addc_subc_64bit_chaining() {
        let a: u64 = kani::any();
        let b: u64 = kani::any();

        // 64-bit addition via two chained ADDC instructions (with T=0 initially)
        let mut cpu = Cpu::new();
        cpu.set_t(false);
        cpu.r[0] = a as u32;
        cpu.r[1] = b as u32;
        cpu.r[2] = (a >> 32) as u32;
        cpu.r[3] = (b >> 32) as u32;
        cpu.addc(0, 1);
        cpu.addc(2, 3);
        let sum = ((cpu.r[2] as u64) << 32) | (cpu.r[0] as u64);
        let (exp_sum, exp_carry) = a.overflowing_add(b);
        assert_eq!(sum, exp_sum);
        assert_eq!(cpu.t_bit(), exp_carry);

        // 64-bit subtraction via two chained SUBC instructions (with T=0 initially)
        cpu.set_t(false);
        cpu.r[0] = a as u32;
        cpu.r[1] = b as u32;
        cpu.r[2] = (a >> 32) as u32;
        cpu.r[3] = (b >> 32) as u32;
        cpu.subc(0, 1);
        cpu.subc(2, 3);
        let diff = ((cpu.r[2] as u64) << 32) | (cpu.r[0] as u64);
        let (exp_diff, exp_borrow) = a.overflowing_sub(b);
        assert_eq!(diff, exp_diff);
        assert_eq!(cpu.t_bit(), exp_borrow);
    }

    #[kani::proof]
    fn verify_addv_subv_signed_overflow() {
        let a: i32 = kani::any();
        let b: i32 = kani::any();
        let mut cpu = Cpu::new();

        cpu.r[0] = a as u32;
        cpu.r[1] = b as u32;
        cpu.addv(0, 1);
        let sum = (a as i64) + (b as i64);
        assert_eq!(cpu.r[0], a.wrapping_add(b) as u32);
        assert_eq!(
            cpu.t_bit(),
            !(i32::MIN as i64..=i32::MAX as i64).contains(&sum)
        );

        cpu.r[0] = a as u32;
        cpu.r[1] = b as u32;
        cpu.subv(0, 1);
        let diff = (a as i64) - (b as i64);
        assert_eq!(cpu.r[0], a.wrapping_sub(b) as u32);
        assert_eq!(
            cpu.t_bit(),
            !(i32::MIN as i64..=i32::MAX as i64).contains(&diff)
        );
    }

    #[kani::proof]
    fn verify_shad_shld_no_overflow_and_spec() {
        let val: u32 = kani::any();
        let shift: u32 = kani::any();
        let mut cpu = Cpu::new();

        cpu.r[0] = val;
        cpu.r[1] = shift;
        cpu.shad(0, 1);
        let s = shift as i32;
        let exp_shad = if s >= 0 {
            val << (s & 31)
        } else {
            let amt = 32 - (s & 31);
            if amt == 32 {
                if (val as i32) < 0 { 0xFFFF_FFFF } else { 0 }
            } else {
                ((val as i32) >> amt) as u32
            }
        };
        assert_eq!(cpu.r[0], exp_shad);

        cpu.r[0] = val;
        cpu.r[1] = shift;
        cpu.shld(0, 1);
        let exp_shld = if s >= 0 {
            val << (s & 31)
        } else {
            let amt = 32 - (s & 31);
            if amt == 32 { 0 } else { val >> amt }
        };
        assert_eq!(cpu.r[0], exp_shld);
    }

    #[kani::proof]
    #[kani::solver(cadical)]
    fn verify_dmulu_dmuls_exact_64bit() {
        let a: u32 = kani::any();
        let b: u32 = kani::any();
        let mut cpu = Cpu::new();

        cpu.r[0] = a;
        cpu.r[1] = b;
        cpu.dmulu_l(0, 1);
        let got_u = ((cpu.mach as u64) << 32) | (cpu.macl as u64);
        assert_eq!(got_u, (a as u64) * (b as u64));

        cpu.dmuls_l(0, 1);
        let got_s = (((cpu.mach as u64) << 32) | (cpu.macl as u64)) as i64;
        assert_eq!(got_s, ((a as i32) as i64) * ((b as i32) as i64));
    }

    #[kani::proof]
    fn verify_mac_w_saturation() {
        let mut cpu = Cpu::new();
        let sat: bool = kani::any();
        cpu.sr = if sat { SR_S } else { 0 };
        let init_mach: u32 = kani::any();
        let init_macl: u32 = kani::any();
        cpu.mach = init_mach;
        cpu.macl = init_macl;

        let a16: i16 = kani::any();
        let b16: i16 = kani::any();
        let prod = (a16 as i64) * (b16 as i64);
        cpu.mac_w_acc(a16, b16);

        if sat {
            let exact = (init_macl as i32 as i64) + prod;
            assert_eq!(
                cpu.macl as i32 as i64,
                exact.clamp(i32::MIN as i64, i32::MAX as i64)
            );
            if exact > i32::MAX as i64 || exact < i32::MIN as i64 {
                assert_eq!(cpu.mach, 1);
            } else {
                assert_eq!(cpu.mach, init_mach);
            }
        } else {
            let mac = (((init_mach as u64) << 32) | (init_macl as u64)) as i64;
            let got = (((cpu.mach as u64) << 32) | (cpu.macl as u64)) as i64;
            assert_eq!(got, mac.wrapping_add(prod));
        }
    }

    #[kani::proof]
    #[kani::solver(cadical)]
    fn verify_mac_l_saturation() {
        let mut cpu = Cpu::new();
        let sat: bool = kani::any();
        cpu.sr = if sat { SR_S } else { 0 };
        let init_mach: u32 = kani::any();
        let init_macl: u32 = kani::any();
        cpu.mach = init_mach;
        cpu.macl = init_macl;

        let a32: i32 = kani::any();
        let b32: i32 = kani::any();
        cpu.mac_l_acc(a32, b32);

        let got_l = (((cpu.mach as u64) << 32) | (cpu.macl as u64)) as i64;
        if sat {
            const MIN_48: i64 = -(1i64 << 47);
            const MAX_48: i64 = (1i64 << 47) - 1;
            // Always clamped strictly within signed 48-bit range and no intermediate overflow.
            assert!((MIN_48..=MAX_48).contains(&got_l));
            // Sign-extended upper 16 bits of MACH must match bit 47.
            let upper16 = (cpu.mach >> 16) as u16;
            assert_eq!(upper16, if got_l < 0 { 0xFFFF } else { 0x0000 });
        }
    }

    #[kani::proof]
    fn verify_div0s_and_div1_step_invariant() {
        let mut cpu = Cpu::new();
        let rn: u32 = kani::any();
        let rm: u32 = kani::any();
        let sr_in: u32 = kani::any();
        cpu.r[0] = rn;
        cpu.r[1] = rm;
        cpu.sr = sr_in;

        // DIV0S sets Q = sign(Rn), M = sign(Rm), T = Q ^ M, preserving all other SR bits.
        cpu.div0s(0, 1);
        assert_eq!(
            cpu.sr & !(SR_Q | SR_M | SR_T),
            sr_in & !(SR_Q | SR_M | SR_T)
        );
        assert_eq!((cpu.sr & SR_Q) != 0, (rn & 0x8000_0000) != 0);
        assert_eq!((cpu.sr & SR_M) != 0, (rm & 0x8000_0000) != 0);
        assert_eq!(cpu.t_bit(), ((rn ^ rm) & 0x8000_0000) != 0);

        // DIV1 single-step algebraic invariant (exact SH-4 non-restoring step):
        // Let signed 33-bit remainder R_in = (if old_Q { -1 } else { 0 }) * 2^32 + rn_shifted
        // where rn_shifted = (rn << 1) | old_T.
        // Wait: on SH-4, when old_Q == M we subtract Rm; when old_Q != M we add Rm.
        // In both cases, post-step T == (new_Q == M) and other SR bits are untouched.
        let sr_before = kani::any();
        cpu.sr = sr_before;
        cpu.r[0] = rn;
        cpu.r[1] = rm;
        let old_q = (sr_before & SR_Q) != 0;
        let mb = (sr_before & SR_M) != 0;
        let old_t = (sr_before & SR_T) != 0;

        cpu.div1(0, 1);

        assert_eq!(cpu.sr & !(SR_Q | SR_T), sr_before & !(SR_Q | SR_T));
        let new_q = (cpu.sr & SR_Q) != 0;
        assert_eq!(cpu.t_bit(), new_q == mb);
        let shifted = (rn << 1) | if old_t { 1 } else { 0 };
        if old_q == mb {
            assert_eq!(cpu.r[0], shifted.wrapping_sub(rm));
        } else {
            assert_eq!(cpu.r[0], shifted.wrapping_add(rm));
        }
    }

    #[kani::proof]
    fn verify_div1_non_restoring_inductive_invariant() {
        // Inductive proof that DIV0U + 32x(ROTCL + DIV1) + ROTCL computes exact
        // unsigned Euclidean division for all 32-bit dividends and divisors 0 < d < 2^31:
        //
        // Loop invariant after k steps (M = 0):
        //   r_signed = (rn as i64) - if Q { 1 << 32 } else { 0 }
        //   -d <= r_signed < d   and   Q == (r_signed < 0)
        //   P_k = (q_k + Q) * d + r_signed
        //
        // Here we verify the inductive step for ANY valid (d, r_signed, next_bit):
        // after shifting next_bit into rn and running DIV1, the post-state preserves
        //   -d <= r_signed' < d,  Q' == (r_signed' < 0),  T' == !Q',
        //   and  r_signed' = 2*r_signed + next_bit + (if Q { d } else { -d }),
        // which algebraically implies P_{k+1} = (q_{k+1} + Q') * d + r_signed'
        // with q_{k+1} = 2*q_k + T'. At k=32, adding d when Q=1 yields rem in [0, d).
        let d: u32 = kani::any();
        kani::assume(d > 0 && (d & 0x8000_0000) == 0);
        let d64 = d as i64;

        let r_signed: i64 = kani::any();
        kani::assume(r_signed >= -d64 && r_signed < d64);
        let old_q = r_signed < 0;
        let next_bit: bool = kani::any();

        let mut cpu = Cpu::new();
        cpu.sr = if old_q { SR_Q } else { 0 } | if next_bit { SR_T } else { 0 };
        cpu.r[1] = d;
        cpu.r[2] = if old_q {
            (r_signed + (1i64 << 32)) as u32
        } else {
            r_signed as u32
        };

        cpu.div1(2, 1);

        let new_q = (cpu.sr & SR_Q) != 0;
        let new_t = cpu.t_bit();
        let r_next = (cpu.r[2] as i64) - if new_q { 1i64 << 32 } else { 0 };
        let expected_r_next =
            2 * r_signed + if next_bit { 1 } else { 0 } + if old_q { d64 } else { -d64 };

        assert_eq!(r_next, expected_r_next);
        assert!(r_next >= -d64 && r_next < d64);
        assert_eq!(new_q, r_next < 0);
        assert_eq!(new_t, !new_q);

        // Final remainder restoration check: if new_q, adding d lands strictly in [0, d).
        let restored_rem = if new_q {
            cpu.r[2].wrapping_add(d)
        } else {
            cpu.r[2]
        };
        assert!(restored_rem < d);
        assert_eq!(restored_rem as i64, r_next + if new_q { d64 } else { 0 });
    }

    #[kani::proof]
    fn verify_set_sr_bank_swap_involution() {
        let mut cpu = Cpu::new();
        let r_init: [u32; 8] = kani::any();
        let rb_init: [u32; 8] = kani::any();
        cpu.r[..8].copy_from_slice(&r_init);
        cpu.r_bank = rb_init;
        let orig_sr = cpu.sr;

        let sr1: u32 = kani::any();
        cpu.set_sr(sr1);
        assert_eq!(cpu.sr, sr1 & SR_VALID_MASK);

        let flipped = Cpu::active_bank(orig_sr) != Cpu::active_bank(cpu.sr);
        if flipped {
            assert_eq!(&cpu.r[..8], &rb_init);
            assert_eq!(cpu.r_bank, r_init);
        } else {
            assert_eq!(&cpu.r[..8], &r_init);
            assert_eq!(cpu.r_bank, rb_init);
        }

        // Restoring original SR always restores original register banks.
        cpu.set_sr(orig_sr);
        assert_eq!(&cpu.r[..8], &r_init);
        assert_eq!(cpu.r_bank, rb_init);
    }
}
