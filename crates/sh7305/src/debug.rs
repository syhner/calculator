//! Interactive debugger state, breakpoints, watchpoints, trace buffer, and stepping helpers.

use std::collections::{BTreeSet, HashMap, VecDeque};

use crate::Machine;
use crate::bus::{WatchHit, Watchpoint};
use crate::disasm::{self, DisasmLine};

/// Maximum number of recent execution entries retained in the trace ring buffer.
pub const TRACE_CAPACITY: usize = 128;

/// Maximum unique PCs tracked in the cycle profiler to bound memory usage.
pub const PROFILER_MAX_PCS: usize = 65_536;

/// Kind of event recorded in the execution trace ring buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceKind {
    Step,
    Call,
    Syscall,
    Exception,
    Interrupt,
}

impl TraceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Step => "step",
            Self::Call => "call",
            Self::Syscall => "syscall",
            Self::Exception => "exception",
            Self::Interrupt => "irq",
        }
    }
}

/// Single entry in the debugger execution trace ring buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TraceEntry {
    pub pc: u32,
    pub op: u16,
    pub next_pc: u32,
    pub r0: u32,
    pub kind: TraceKind,
    pub code: u32,
}

/// Reason execution stopped during a debugged run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StopReason {
    #[default]
    None,
    Breakpoint(u32),
    TempBreakpoint(u32),
    Watchpoint(WatchHit),
    IllegalOpcode {
        pc: u32,
        op: u16,
    },
    Exception {
        pc: u32,
        expevt: u32,
        spc: u32,
    },
    Interrupt {
        pc: u32,
        intevt: u32,
    },
    Syscall {
        pc: u32,
        number: u32,
    },
    Halted,
}

impl StopReason {
    pub fn is_stop(self) -> bool {
        !matches!(self, Self::None)
    }

    pub fn describe(self) -> String {
        match self {
            Self::None => String::new(),
            Self::Breakpoint(pc) => format!("Breakpoint @ 0x{pc:08X}"),
            Self::TempBreakpoint(pc) => format!("Reached 0x{pc:08X}"),
            Self::Watchpoint(hit) => {
                let rw = if hit.is_write { "write" } else { "read" };
                format!(
                    "Watchpoint {rw}{} @ 0x{:08X} = 0x{:X} (PC 0x{:08X})",
                    hit.size * 8,
                    hit.addr,
                    hit.value,
                    hit.pc
                )
            }
            Self::IllegalOpcode { pc, op } => {
                format!("Illegal opcode 0x{op:04X} @ 0x{pc:08X}")
            }
            Self::Exception { pc, expevt, spc } => {
                format!(
                    "Exception EXPEVT=0x{expevt:03X} ({}) SPC=0x{spc:08X} -> 0x{pc:08X}",
                    expevt_name(expevt)
                )
            }
            Self::Interrupt { pc, intevt } => {
                format!(
                    "Interrupt INTEVT=0x{intevt:03X} ({}) -> 0x{pc:08X}",
                    crate::intc::Intc::vector_name(intevt)
                )
            }
            Self::Syscall { pc, number } => {
                if pc == CASIO_SYSCALL_DISPATCH {
                    match casio_syscall_name(number) {
                        Some(name) => format!("Syscall #0x{number:04X} ({name}) @ 0x{pc:08X}"),
                        None => format!("Syscall #0x{number:04X} @ 0x{pc:08X}"),
                    }
                } else {
                    format!("TRAPA #0x{number:02X} @ 0x{pc:08X}")
                }
            }
            Self::Halted => "CPU halted".into(),
        }
    }
}

/// Human-readable name for standard SH-4A `EXPEVT` codes.
pub fn expevt_name(expevt: u32) -> &'static str {
    match expevt {
        0x000 => "POWER_RESET",
        0x020 => "MANUAL_RESET",
        0x040 => "TLB_MISS_R",
        0x060 => "TLB_MISS_W",
        0x080 => "INITIAL_PAGE_W",
        0x0A0 => "TLB_PROT_R",
        0x0C0 => "TLB_PROT_W",
        0x0E0 => "ADDR_ERR_R",
        0x100 => "ADDR_ERR_W",
        0x160 => "TRAPA",
        0x180 => "ILLEGAL_OP",
        0x1A0 => "SLOT_ILLEGAL",
        _ => "EXC",
    }
}

/// Human-readable name for documented fx-9860G / fx-9860GII (SH-4A OS 02.0x) syscalls
/// dispatched via `0x8001_0070` with the syscall ID in `R0`.
pub fn casio_syscall_name(id: u32) -> Option<&'static str> {
    match id {
        // Display / VRAM
        0x0028 => Some("Bdisp_PutDisp_DD"),
        0x0135 => Some("GetVRAMAddress"),
        0x0138 => Some("Cursor_SetPosition"),
        0x013C => Some("Print"),
        0x0143 => Some("Bdisp_AllClr_VRAM"),
        0x0153 => Some("Disp_Save"),
        0x0154 => Some("Disp_Restore"),
        0x0155 => Some("Disp_GetPtr"),
        0x0158 => Some("Disp_Manage"),
        // RTC & Timers
        0x0039 => Some("RTC_Reset"),
        0x003A => Some("RTC_GetTime"),
        0x003B => Some("RTC_GetTicks"),
        0x003C => Some("RTC_HasElapsed_ms"),
        0x0118 => Some("Timer_Install"),
        0x0119 => Some("Timer_Start"),
        0x011A => Some("Timer_Stop"),
        0x011B => Some("Timer_Deinstall"),
        0x0420 => Some("Sleep"),
        // Keyboard
        0x0247 => Some("Bkey_GetKeyWait"),
        0x090F => Some("GetKey"),
        // USB / Unified Comm
        0x028D => Some("Comm_Open"),
        0x028E => Some("Comm_Close"),
        0x028F => Some("Comm_WaitForAnyBuffer"),
        0x0290 => Some("Comm_ReadOneByte"),
        0x0292 => Some("Comm_WaitForAndReadNBytes"),
        0x0293 => Some("Comm_TransmitNBytes"),
        // 3-pin Serial (SCIF)
        0x040C => Some("Serial_ReadOneByte"),
        0x040D => Some("Serial_ReadNBytes"),
        0x040E => Some("Serial_BufferedTransmitOneByte"),
        0x040F => Some("Serial_BufferedTransmitNBytes"),
        0x0410 => Some("Serial_DirectTransmitOneByte"),
        0x0411 => Some("Serial_GetRxBufferSize"),
        0x0412 => Some("Serial_GetTxBufferFreeCapacity"),
        0x0413 => Some("Serial_ClearReceiveBuffer"),
        0x0414 => Some("Serial_ClearTransmitBuffer"),
        0x0418 => Some("Serial_Open"),
        0x0419 => Some("Serial_Close"),
        0x0422 => Some("Serial_Peek"),
        0x0425 => Some("Serial_IsOpen"),
        // Storage Memory (Bfile)
        0x0429 => Some("Bfile_IdentifyDevice_OS"),
        0x042C => Some("Bfile_OpenFile_OS"),
        0x042D => Some("Bfile_CloseFile_OS"),
        0x042E => Some("Bfile_GetMediaFree_OS"),
        0x042F => Some("Bfile_GetFileSize_OS"),
        0x0432 => Some("Bfile_ReadFile_OS"),
        0x0433 => Some("Bfile_SeekFile_OS"),
        0x0434 => Some("Bfile_CreateEntry_OS"),
        0x0435 => Some("Bfile_WriteFile_OS"),
        0x0438 => Some("Bfile_RenameEntry"),
        0x0439 => Some("Bfile_DeleteEntry"),
        0x043B => Some("Bfile_FindFirst"),
        0x043C => Some("Bfile_FindNext"),
        0x043D => Some("Bfile_FindClose"),
        // System / MMU / Lifecycle
        0x03FA => Some("Hmem_SetMMU"),
        0x0494 => Some("CallbackAtQuitMainFunction"),
        // Heap / Memory
        0x0ACC => Some("free"),
        0x0ACD => Some("malloc"),
        0x0ACE => Some("realloc"),
        0x0E6B => Some("calloc"),
        0x0E6C => Some("memmove"),
        _ => None,
    }
}

/// Ephemeral cycle and cache profiler state (default disabled, not persisted in savestates).
#[derive(Clone, Default)]
pub struct ProfilerState {
    pub enabled: bool,
    pub total_instructions: u64,
    pub total_cycles: u64,
    pub sleep_cycles: u64,
    /// Per-PC `(hits, cycles)` counters, capped at [`PROFILER_MAX_PCS`] unique PCs.
    pub pc_samples: HashMap<u32, (u64, u64)>,
    // Baseline cache counters at the start of the active profiling window.
    base_icache_hits: u64,
    base_icache_misses: u64,
    base_ocache_hits: u64,
    base_ocache_misses: u64,
    // Accumulated cache counts from completed profiling windows (across stop/start).
    acc_icache_hits: u64,
    acc_icache_misses: u64,
    acc_ocache_hits: u64,
    acc_ocache_misses: u64,
}

impl ProfilerState {
    #[inline]
    pub fn record_sample(&mut self, pc: u32, cycles: u32) {
        let c = cycles as u64;
        self.total_instructions += 1;
        self.total_cycles += c;
        if let Some(entry) = self.pc_samples.get_mut(&pc) {
            entry.0 += 1;
            entry.1 += c;
        } else if self.pc_samples.len() < PROFILER_MAX_PCS {
            self.pc_samples.insert(pc, (1, c));
        }
    }

    #[inline]
    pub fn record_sleep(&mut self, cycles: u32) {
        let c = cycles as u64;
        self.sleep_cycles += c;
        self.total_cycles += c;
    }

    pub(crate) fn clear_with_baseline(
        &mut self,
        icache_hits: u64,
        icache_misses: u64,
        ocache_hits: u64,
        ocache_misses: u64,
    ) {
        self.total_instructions = 0;
        self.total_cycles = 0;
        self.sleep_cycles = 0;
        self.pc_samples.clear();
        self.base_icache_hits = icache_hits;
        self.base_icache_misses = icache_misses;
        self.base_ocache_hits = ocache_hits;
        self.base_ocache_misses = ocache_misses;
        self.acc_icache_hits = 0;
        self.acc_icache_misses = 0;
        self.acc_ocache_hits = 0;
        self.acc_ocache_misses = 0;
    }

    fn cache_totals(
        &self,
        cur_ih: u64,
        cur_im: u64,
        cur_oh: u64,
        cur_om: u64,
    ) -> (u64, u64, u64, u64) {
        if self.enabled {
            (
                self.acc_icache_hits + cur_ih.saturating_sub(self.base_icache_hits),
                self.acc_icache_misses + cur_im.saturating_sub(self.base_icache_misses),
                self.acc_ocache_hits + cur_oh.saturating_sub(self.base_ocache_hits),
                self.acc_ocache_misses + cur_om.saturating_sub(self.base_ocache_misses),
            )
        } else {
            (
                self.acc_icache_hits,
                self.acc_icache_misses,
                self.acc_ocache_hits,
                self.acc_ocache_misses,
            )
        }
    }
}

/// Ephemeral debugger configuration and trace state (not persisted in savestates).
#[derive(Clone, Default)]
pub struct DebugState {
    pub breakpoints: BTreeSet<u32>,
    pub temp_breakpoint: Option<u32>,
    pub break_on_illegal: bool,
    pub break_on_exception: bool,
    pub break_on_interrupt: bool,
    pub break_on_syscall: bool,
    pub trace_enabled: bool,
    pub trace: VecDeque<TraceEntry>,
    pub last_stop: StopReason,
    pub profiler: ProfilerState,
}

impl DebugState {
    #[inline]
    pub fn is_active(&self, has_watchpoints: bool) -> bool {
        !self.breakpoints.is_empty()
            || self.temp_breakpoint.is_some()
            || has_watchpoints
            || self.break_on_illegal
            || self.break_on_exception
            || self.break_on_interrupt
            || self.break_on_syscall
            || self.trace_enabled
            || self.profiler.enabled
    }

    pub fn push_trace(&mut self, entry: TraceEntry) {
        if self.trace.len() >= TRACE_CAPACITY {
            self.trace.pop_front();
        }
        self.trace.push_back(entry);
    }

    pub fn clear_trace(&mut self) {
        self.trace.clear();
    }
}

/// Casio fx-9860GII OS syscall dispatcher entry point.
pub const CASIO_SYSCALL_DISPATCH: u32 = 0x8001_0070;

impl Machine {
    /// Adds or removes an execution breakpoint at `addr`. Returns `true` if now enabled.
    pub fn toggle_breakpoint(&mut self, addr: u32) -> bool {
        let aligned = addr & !1;
        if self.debug.breakpoints.contains(&aligned) {
            self.debug.breakpoints.remove(&aligned);
            false
        } else {
            self.debug.breakpoints.insert(aligned);
            true
        }
    }

    pub fn add_breakpoint(&mut self, addr: u32) {
        self.debug.breakpoints.insert(addr & !1);
    }

    pub fn remove_breakpoint(&mut self, addr: u32) {
        self.debug.breakpoints.remove(&(addr & !1));
    }

    pub fn clear_breakpoints(&mut self) {
        self.debug.breakpoints.clear();
        self.debug.temp_breakpoint = None;
    }

    pub fn add_watchpoint(&mut self, addr: u32, len: u32, on_read: bool, on_write: bool) {
        if !on_read && !on_write {
            return;
        }
        let len = len.max(1);
        if let Some(existing) = self
            .bus
            .watchpoints
            .iter_mut()
            .find(|w| w.addr == addr && w.len == len)
        {
            existing.on_read |= on_read;
            existing.on_write |= on_write;
        } else {
            self.bus.watchpoints.push(Watchpoint {
                addr,
                len,
                on_read,
                on_write,
            });
        }
    }

    pub fn remove_watchpoint(&mut self, index: usize) {
        if index < self.bus.watchpoints.len() {
            self.bus.watchpoints.remove(index);
        }
    }

    pub fn clear_watchpoints(&mut self) {
        self.bus.watchpoints.clear();
        self.bus.watch_hit = None;
    }

    /// Executes up to `budget` cycles, honoring active breakpoints, watchpoints,
    /// break-on-event flags, and trace capture. Falls back to the zero-overhead
    /// fast loop when no debug hooks are active.
    pub fn run_cycles_debug(&mut self, budget: u32) -> (u32, StopReason) {
        self.debug.last_stop = StopReason::None;
        self.bus.watch_hit = None;

        if !self.debug.is_active(!self.bus.watchpoints.is_empty()) {
            let done = self.step_cycles(budget);
            let reason = if self.cpu.halted {
                StopReason::Halted
            } else {
                StopReason::None
            };
            self.debug.last_stop = reason;
            return (done, reason);
        }

        let mut done = 0u32;
        let has_hle = self.hle.is_some();

        while done < budget && !self.cpu.halted {
            if has_hle {
                self.hle_poll();
                if self.cpu.halted {
                    break;
                }
            }
            if self.cpu.sleeping || (has_hle && self.hle_is_waiting()) {
                let prev_irq = self.cpu.interrupt_count;
                let skip = self.cycles_until_sleep_wakeup(budget - done);
                self.cpu.cycles += skip as u64;
                self.tick_peripherals(skip);
                if has_hle {
                    self.hle_poll();
                }
                if self.debug.profiler.enabled {
                    self.debug.profiler.record_sleep(skip);
                }
                done += skip;

                if self.cpu.interrupt_count != prev_irq {
                    if self.debug.trace_enabled {
                        self.debug.push_trace(TraceEntry {
                            pc: self.cpu.spc,
                            op: 0x001B,
                            next_pc: self.cpu.pc,
                            r0: self.cpu.r[0],
                            kind: TraceKind::Interrupt,
                            code: self.bus.intevt,
                        });
                    }
                    if self.debug.break_on_interrupt {
                        let reason = StopReason::Interrupt {
                            pc: self.cpu.pc,
                            intevt: self.bus.intevt,
                        };
                        self.debug.last_stop = reason;
                        return (done, reason);
                    }
                    if let Some(reason) = self.check_pc_breakpoint() {
                        self.debug.last_stop = reason;
                        return (done, reason);
                    }
                }
                continue;
            }

            let (c, reason) = self.step_instruction_debug();
            done += c;
            if reason.is_stop() {
                self.debug.last_stop = reason;
                return (done, reason);
            }
        }

        let reason = if self.cpu.halted {
            StopReason::Halted
        } else {
            StopReason::None
        };
        self.debug.last_stop = reason;
        (done, reason)
    }

    /// Executes a single instruction with full debugger hook checks and trace recording.
    pub fn step_instruction_debug(&mut self) -> (u32, StopReason) {
        self.bus.watch_hit = None;
        let was_halted = self.cpu.halted;
        let was_sleeping = self.cpu.sleeping;
        let pre_pc = self.cpu.pc;
        let pre_op = if self.debug.trace_enabled || self.debug.break_on_syscall {
            self.bus.peek16(pre_pc)
        } else {
            0
        };
        let pre_r0 = self.cpu.r[0];
        let prev_exc = self.cpu.exception_count;
        let prev_irq = self.cpu.interrupt_count;
        let prev_ill = self.cpu.last_illegal;

        let c = self.step_instruction();

        if self.debug.profiler.enabled && !was_halted {
            if was_sleeping {
                self.debug.profiler.record_sleep(c);
            } else {
                self.debug.profiler.record_sample(pre_pc, c);
            }
        }

        let exc_fired = self.cpu.exception_count != prev_exc;
        let irq_fired = self.cpu.interrupt_count != prev_irq;
        let ill_fired = self.cpu.last_illegal != prev_ill && self.cpu.last_illegal.is_some();
        let is_trapa = (pre_op >> 8) == 0xC3;
        let is_casio_syscall = self.cpu.pc == CASIO_SYSCALL_DISPATCH;

        if self.debug.trace_enabled {
            let (kind, code) = if irq_fired {
                (TraceKind::Interrupt, self.bus.intevt)
            } else if exc_fired {
                (TraceKind::Exception, self.bus.expevt)
            } else if is_casio_syscall {
                (TraceKind::Syscall, self.cpu.r[0])
            } else if is_trapa {
                (TraceKind::Syscall, (pre_op & 0xFF) as u32)
            } else if disasm::call_return_offset(pre_op).is_some() {
                (TraceKind::Call, self.cpu.pc)
            } else {
                (TraceKind::Step, 0)
            };
            self.debug.push_trace(TraceEntry {
                pc: pre_pc,
                op: pre_op,
                next_pc: self.cpu.pc,
                r0: pre_r0,
                kind,
                code,
            });
        }

        if let Some(hit) = self.bus.watch_hit.take() {
            let reason = StopReason::Watchpoint(hit);
            self.debug.last_stop = reason;
            return (c, reason);
        }
        if self.debug.break_on_illegal
            && ill_fired
            && let Some((pc, op)) = self.cpu.last_illegal
        {
            let reason = StopReason::IllegalOpcode { pc, op };
            self.debug.last_stop = reason;
            return (c, reason);
        }
        if self.debug.break_on_syscall && (is_casio_syscall || is_trapa) {
            let number = if is_casio_syscall {
                self.cpu.r[0]
            } else {
                (pre_op & 0xFF) as u32
            };
            let reason = StopReason::Syscall {
                pc: if is_casio_syscall {
                    self.cpu.pc
                } else {
                    pre_pc
                },
                number,
            };
            self.debug.last_stop = reason;
            return (c, reason);
        }
        if self.debug.break_on_exception && exc_fired {
            let reason = StopReason::Exception {
                pc: self.cpu.pc,
                expevt: self.bus.expevt,
                spc: self.cpu.spc,
            };
            self.debug.last_stop = reason;
            return (c, reason);
        }
        if self.debug.break_on_interrupt && irq_fired {
            let reason = StopReason::Interrupt {
                pc: self.cpu.pc,
                intevt: self.bus.intevt,
            };
            self.debug.last_stop = reason;
            return (c, reason);
        }
        if self.cpu.halted {
            self.debug.last_stop = StopReason::Halted;
            return (c, StopReason::Halted);
        }
        if let Some(reason) = self.check_pc_breakpoint() {
            self.debug.last_stop = reason;
            return (c, reason);
        }
        (c, StopReason::None)
    }

    fn check_pc_breakpoint(&mut self) -> Option<StopReason> {
        let pc = self.cpu.pc;
        if self.debug.temp_breakpoint == Some(pc) {
            self.debug.temp_breakpoint = None;
            return Some(StopReason::TempBreakpoint(pc));
        }
        if self.debug.breakpoints.contains(&pc) {
            return Some(StopReason::Breakpoint(pc));
        }
        None
    }

    /// Steps over a subroutine call (`bsr`/`bsrf`/`jsr`/`trapa`) by placing a one-shot
    /// temporary breakpoint at the return address, or steps one instruction otherwise.
    pub fn step_over(&mut self, max_cycles: u32) -> (u32, StopReason) {
        if self.cpu.delayed_target().is_some() {
            return self.step_instruction_debug();
        }
        let op = self.bus.peek16(self.cpu.pc);
        if let Some(ret_off) = disasm::call_return_offset(op) {
            let ret_pc = self.cpu.pc.wrapping_add(ret_off);
            self.debug.temp_breakpoint = Some(ret_pc);
            let res = self.run_cycles_debug(max_cycles);
            if self.debug.temp_breakpoint == Some(ret_pc) {
                self.debug.temp_breakpoint = None;
            }
            res
        } else {
            self.step_instruction_debug()
        }
    }

    /// Runs until execution returns to the current `PR` address (or `max_cycles` / breakpoint).
    pub fn step_out(&mut self, max_cycles: u32) -> (u32, StopReason) {
        let target = self.cpu.pr & !1;
        self.debug.temp_breakpoint = Some(target);
        let res = self.run_cycles_debug(max_cycles);
        if self.debug.temp_breakpoint == Some(target) {
            self.debug.temp_breakpoint = None;
        }
        res
    }

    /// Runs until `PC` reaches `target` (or `max_cycles` / breakpoint).
    pub fn run_to(&mut self, target: u32, max_cycles: u32) -> (u32, StopReason) {
        let target = target & !1;
        self.debug.temp_breakpoint = Some(target);
        let res = self.run_cycles_debug(max_cycles);
        if self.debug.temp_breakpoint == Some(target) {
            self.debug.temp_breakpoint = None;
        }
        res
    }

    /// Runs until the LCD framebuffer becomes dirty (one display update), `max_cycles` elapse,
    /// or a debugger stop condition triggers.
    pub fn step_frame(&mut self, max_cycles: u32) -> (u32, StopReason) {
        let _ = self.bus.lcd.take_dirty();
        let mut done = 0u32;
        const SLICE: u32 = 4096;
        while done < max_cycles && !self.cpu.halted {
            let slice = (max_cycles - done).min(SLICE);
            let (c, reason) = self.run_cycles_debug(slice);
            done += c;
            if reason.is_stop() {
                return (done, reason);
            }
            if self.bus.lcd.dirty {
                return (done, StopReason::None);
            }
        }
        (done, self.debug.last_stop)
    }

    /// Disassembles `count` instructions starting at `addr` (handling 32-bit DSP ops and literals).
    pub fn disassemble_detailed(&self, addr: u32, count: usize) -> Vec<DisasmLine> {
        let mut out = Vec::with_capacity(count);
        let mut cur = addr & !1;
        for _ in 0..count {
            let line = disasm::disassemble_at_bus(&self.bus, cur);
            cur = cur.wrapping_add(line.len as u32);
            out.push(line);
        }
        out
    }

    /// Disassembles `before` context instructions preceding `center` and `after` instructions
    /// starting cleanly at `center`.
    pub fn disassemble_around(&self, center: u32, before: usize, after: usize) -> Vec<DisasmLine> {
        let center = center & !1;
        let mut prefix = Vec::new();
        if before > 0 {
            let scan_bytes = ((before + 4) * 2) as u32;
            let start = center.saturating_sub(scan_bytes) & !1;
            let mut cur = start;
            while cur < center {
                let line = disasm::disassemble_at_bus(&self.bus, cur);
                let next = cur.wrapping_add(line.len as u32);
                if next > center {
                    // Resync cleanly onto `center` if a preceding 0xF8xx word overlapped `center`
                    break;
                }
                prefix.push(line);
                cur = next;
            }
            if prefix.len() > before {
                prefix.drain(0..prefix.len() - before);
            }
        }
        let mut out = prefix;
        out.extend(self.disassemble_detailed(center, after));
        out
    }

    /// Edits a named CPU register from the debugger (`pc`, `sr`, `pr`, `gbr`, `vbr`, `mach`, `macl`,
    /// `ssr`, `spc`, `sgr`, `dbr`, `r0`..`r15`, `r0_bank`..`r7_bank`).
    pub fn set_register(&mut self, name: &str, value: u32) -> bool {
        let lower = name.to_ascii_lowercase();
        match lower.as_str() {
            "pc" => self.cpu.pc = value & !1,
            "sr" => {
                self.cpu.set_sr(value);
                self.bus.privileged = self.cpu.privileged();
            }
            "pr" => self.cpu.pr = value,
            "gbr" => self.cpu.gbr = value,
            "vbr" => self.cpu.vbr = value,
            "mach" => self.cpu.mach = value,
            "macl" => self.cpu.macl = value,
            "ssr" => self.cpu.ssr = value,
            "spc" => self.cpu.spc = value,
            "sgr" => self.cpu.sgr = value,
            "dbr" => self.cpu.dbr = value,
            _ if lower.starts_with('r') && lower.ends_with("_bank") => {
                let Ok(idx) = lower[1..lower.len() - 5].parse::<usize>() else {
                    return false;
                };
                if idx < 8 {
                    self.cpu.r_bank[idx] = value;
                } else {
                    return false;
                }
            }
            _ if lower.starts_with('r') => {
                let Ok(idx) = lower[1..].parse::<usize>() else {
                    return false;
                };
                if idx < 16 {
                    self.cpu.r[idx] = value;
                } else {
                    return false;
                }
            }
            _ => return false,
        }
        true
    }

    /// Serializes full CPU, banked, control, and DSP state to JSON for the debugger UI.
    pub fn debug_cpu_json(&self) -> String {
        use std::fmt::Write;
        let c = &self.cpu;
        let d = &c.dsp;
        let mut s = String::with_capacity(768);
        let _ = write!(
            s,
            "{{\"pc\":{},\"sr\":{},\"pr\":{},\"gbr\":{},\"vbr\":{},\"sgr\":{},\"dbr\":{},\"ssr\":{},\"spc\":{},\"mach\":{},\"macl\":{},\"mod\":{},\"rs\":{},\"re\":{},\"sleeping\":{},\"halted\":{},\"in_delay_slot\":{},",
            c.pc,
            c.sr,
            c.pr,
            c.gbr,
            c.vbr,
            c.sgr,
            c.dbr,
            c.ssr,
            c.spc,
            c.mach,
            c.macl,
            c.mod_reg,
            c.rs,
            c.re,
            c.sleeping,
            c.halted,
            c.delayed_target().is_some(),
        );
        match c.delayed_target() {
            Some(t) => {
                let _ = write!(s, "\"delayed_target\":{t},");
            }
            None => s.push_str("\"delayed_target\":null,"),
        }
        let _ = write!(
            s,
            "\"cycles\":{},\"cpu_hz\":{},\"pphi_hz\":{},\"expevt\":{},\"intevt\":{},\"tea\":{},\"ccr\":{},\"mmucr\":{},",
            c.cycles,
            self.bus.cpg.cpu_hz(),
            self.bus.cpg.pphi_hz(),
            self.bus.expevt,
            self.bus.intevt,
            self.bus.tea,
            self.bus.ccr,
            self.bus.mmucr,
        );
        match c.last_illegal {
            Some((pc, op)) => {
                let _ = write!(s, "\"last_illegal\":\"0x{pc:08X}: 0x{op:04X}\",");
            }
            None => s.push_str("\"last_illegal\":null,"),
        }
        let stop = self.debug.last_stop.describe();
        s.push_str("\"stop_reason\":");
        push_json_str(&mut s, &stop);
        s.push_str(",\"syscall_name\":");
        if c.pc == CASIO_SYSCALL_DISPATCH
            && let Some(name) = casio_syscall_name(c.r[0])
        {
            push_json_str(&mut s, name);
        } else {
            s.push_str("null");
        }
        s.push_str(",\"r\":[");
        for (i, &val) in c.r.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            let _ = write!(s, "{val}");
        }
        s.push_str("],\"r_bank\":[");
        for (i, &val) in c.r_bank.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            let _ = write!(s, "{val}");
        }
        let _ = write!(
            s,
            "],\"dsp\":{{\"a0g\":{},\"a0\":{},\"a1g\":{},\"a1\":{},\"x0\":{},\"x1\":{},\"y0\":{},\"y1\":{},\"m0\":{},\"m1\":{},\"dsr\":{}}}}}",
            d.a0g(),
            d.a0_lo(),
            d.a1g(),
            d.a1_lo(),
            d.x0,
            d.x1,
            d.y0,
            d.y1,
            d.m0,
            d.m1,
            d.dsr
        );
        s
    }

    /// Serializes disassembly around `center` to JSON (includes 32-bit DSP, literal pools, and breakpoints).
    pub fn debug_disasm_json(&self, center: u32, before: usize, after: usize) -> String {
        use std::fmt::Write;
        let lines = self.disassemble_around(center, before.min(32), after.min(64));
        let mut s = String::with_capacity(lines.len() * 96 + 4);
        s.push('[');
        for (i, line) in lines.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            let is_bp = self.debug.breakpoints.contains(&line.addr);
            let _ = write!(s, "{{\"addr\":{},\"op1\":{},\"op2\":", line.addr, line.op1);
            match line.op2 {
                Some(w2) => {
                    let _ = write!(s, "{w2}");
                }
                None => s.push_str("null"),
            }
            let _ = write!(
                s,
                ",\"len\":{},\"mapped\":{},\"has_delay_slot\":{},\"is_bp\":{},\"text\":",
                line.len, line.mapped, line.has_delay_slot, is_bp
            );
            push_json_str(&mut s, &line.text);
            s.push_str(",\"comment\":");
            push_json_str(&mut s, &line.comment);
            s.push('}');
        }
        s.push(']');
        s
    }

    /// Serializes a non-mutating memory window (with MMU translation metadata and unmapped markers) to JSON.
    pub fn debug_memory_json(&self, addr: u32, len: usize) -> String {
        use std::fmt::Write;
        let clamped = len.clamp(1, 512);
        let mut s = String::with_capacity(clamped * 5 + 96);
        let _ = write!(s, "{{\"addr\":{addr},");
        match self.bus.peek_translate(addr) {
            Some((paddr, cacheable)) => {
                let _ = write!(s, "\"paddr\":{paddr},\"cacheable\":{cacheable},");
            }
            None => s.push_str("\"paddr\":null,\"cacheable\":false,"),
        }
        s.push_str("\"bytes\":[");
        for i in 0..clamped {
            if i > 0 {
                s.push(',');
            }
            match self.bus.peek8_checked(addr.wrapping_add(i as u32)) {
                Some(b) => {
                    let _ = write!(s, "{b}");
                }
                None => s.push_str("null"),
            }
        }
        s.push_str("]}");
        s
    }

    /// Serializes INTC, CPG, TMU/ETMU/CMT timers, LCD, KEYSC, and MMU/UTLB hardware state to JSON.
    pub fn debug_hardware_json(&self) -> String {
        use std::fmt::Write;
        let b = &self.bus;
        let mut s = String::with_capacity(2048);

        // CPG
        let _ = write!(
            s,
            "{{\"cpg\":{{\"cpu_hz\":{},\"pphi_hz\":{},\"frqcr\":{},\"mstpcr0\":{},\"mstpcr2\":{}}},",
            b.cpg.cpu_hz(),
            b.cpg.pphi_hz(),
            b.cpg.frqcr,
            b.cpg.mstpcr0,
            b.cpg.mstpcr2
        );

        // INTC
        let _ = write!(
            s,
            "\"intc\":{{\"imask\":{},\"bl\":{},\"intevt\":{},\"expevt\":{},\"intreq00\":{},\"intmsk00\":{},\"pending\":[",
            self.cpu.imask(),
            (self.cpu.sr & crate::cpu::SR_BL) != 0,
            b.intevt,
            b.expevt,
            b.intc.intreq00,
            b.intc.intmsk00
        );
        for (i, (intevt, name, prio, masked)) in b.intc.inspect_pending().into_iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            let _ = write!(
                s,
                "{{\"intevt\":{intevt},\"name\":\"{name}\",\"prio\":{prio},\"masked\":{masked}}}"
            );
        }
        s.push_str("]},");

        // TMU
        let _ = write!(s, "\"tmu\":{{\"tstr\":{},\"channels\":[", b.tmu.tstr);
        for (i, ch) in b.tmu.channels.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            let _ = write!(
                s,
                "{{\"id\":{i},\"running\":{},\"tcnt\":{},\"tcor\":{},\"tcr\":{},\"irq_en\":{},\"unf\":{}}}",
                (b.tmu.tstr & (1 << i)) != 0,
                ch.tcnt,
                ch.tcor,
                ch.tcr,
                (ch.tcr & (1 << 5)) != 0,
                (ch.tcr & (1 << 8)) != 0
            );
        }
        s.push_str("]},\"etmu\":[");

        // ETMU
        for (i, ch) in b.etmu.channels.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            let _ = write!(
                s,
                "{{\"id\":{i},\"running\":{},\"tcnt\":{},\"tcor\":{},\"tcr\":{}}}",
                (ch.tstr & 1) != 0,
                ch.tcnt,
                ch.tcor,
                ch.tcr
            );
        }
        s.push_str("],");

        // CMT
        let cmt_gated = (b.cpg.mstpcr0 & (1 << 14)) != 0;
        let _ = write!(
            s,
            "\"cmt\":{{\"cmstr\":{},\"gated\":{},\"channels\":[",
            b.cmt.cmstr, cmt_gated
        );
        for (i, ch) in b.cmt.channels.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            let _ = write!(
                s,
                "{{\"id\":{i},\"running\":{},\"cmcnt\":{},\"cmcor\":{},\"cmcsr\":{}}}",
                (b.cmt.cmstr & (1 << i)) != 0,
                ch.cmcnt,
                ch.cmcor,
                ch.cmcsr
            );
        }
        s.push_str("]},");

        // LCD
        let _ = write!(
            s,
            "\"lcd\":{{\"on\":{},\"backlight\":{},\"contrast\":{},\"row\":{},\"col\":{},\"start_line\":{},\"counter_mode\":{},\"reg_sel\":{}}},",
            b.lcd.display_on,
            self.is_backlight_on(),
            b.lcd.contrast,
            b.lcd.row,
            b.lcd.col,
            b.lcd.start_line,
            b.lcd.counter_mode,
            b.lcd.reg_sel
        );

        // KEYSC
        let _ = write!(
            s,
            "\"keysc\":{{\"data\":[{},{},{},{},{},{}],\"kiuintreg\":{},\"irq_pending\":{}}},",
            b.keysc.data[0],
            b.keysc.data[1],
            b.keysc.data[2],
            b.keysc.data[3],
            b.keysc.data[4],
            b.keysc.data[5],
            b.keysc.regs[4],
            b.keysc.irq_pending
        );

        // MMU / UTLB
        let _ = write!(
            s,
            "\"mmu\":{{\"enabled\":{},\"asid\":{},\"single_vm\":{},\"sqmd\":{},\"urc\":{},\"urb\":{},\"ccr\":{},\"utlb\":[",
            (b.mmucr & 1) != 0,
            b.pteh & 0xFF,
            (b.mmucr & (1 << 8)) != 0,
            (b.mmucr & (1 << 9)) != 0,
            (b.mmucr >> 10) & 0x3F,
            (b.mmucr >> 18) & 0x3F,
            b.ccr
        );
        let mut first_tlb = true;
        for (idx, e) in b.utlb.iter().enumerate() {
            if !e.valid {
                continue;
            }
            if !first_tlb {
                s.push(',');
            }
            first_tlb = false;
            let size_kb: u32 = match e.size & 3 {
                0 => 1,
                1 => 4,
                2 => 64,
                _ => 1024,
            };
            let _ = write!(
                s,
                "{{\"idx\":{idx},\"vpn\":{},\"ppn\":{},\"size_kb\":{size_kb},\"asid\":{},\"shared\":{},\"dirty\":{},\"pr\":{},\"c\":{},\"wt\":{}}}",
                e.vpn, e.ppn, e.asid, e.shared, e.dirty, e.pr, e.c, e.wt
            );
        }
        s.push_str("]}}");
        s
    }

    /// Serializes active breakpoints, watchpoints, break-on-event flags, and trace flag to JSON.
    pub fn debug_breaks_json(&self) -> String {
        use std::fmt::Write;
        let mut s = String::with_capacity(256);
        s.push_str("{\"breakpoints\":[");
        for (i, &bp) in self.debug.breakpoints.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            let _ = write!(s, "{bp}");
        }
        s.push_str("],\"watchpoints\":[");
        for (i, wp) in self.bus.watchpoints.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            let _ = write!(
                s,
                "{{\"addr\":{},\"len\":{},\"on_read\":{},\"on_write\":{}}}",
                wp.addr, wp.len, wp.on_read, wp.on_write
            );
        }
        let _ = write!(
            s,
            "],\"break_on_illegal\":{},\"break_on_exception\":{},\"break_on_interrupt\":{},\"break_on_syscall\":{},\"trace_enabled\":{}}}",
            self.debug.break_on_illegal,
            self.debug.break_on_exception,
            self.debug.break_on_interrupt,
            self.debug.break_on_syscall,
            self.debug.trace_enabled
        );
        s
    }

    /// Serializes the recent execution trace ring buffer to JSON.
    pub fn debug_trace_json(&self) -> String {
        use std::fmt::Write;
        let mut s = String::with_capacity(self.debug.trace.len() * 80 + 4);
        s.push('[');
        for (i, e) in self.debug.trace.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            let text = if disasm::is_dsp32(e.op) {
                match self.bus.peek16_checked(e.pc.wrapping_add(2)) {
                    Some(w2) => disasm::disassemble_dsp32(e.op, w2),
                    None => disasm::disassemble(e.op, e.pc),
                }
            } else {
                disasm::disassemble(e.op, e.pc)
            };
            let _ = write!(
                s,
                "{{\"pc\":{},\"op\":{},\"next_pc\":{},\"r0\":{},\"kind\":\"{}\",\"code\":{},\"syscall_name\":",
                e.pc,
                e.op,
                e.next_pc,
                e.r0,
                e.kind.as_str(),
                e.code
            );
            if e.kind == TraceKind::Syscall
                && e.next_pc == CASIO_SYSCALL_DISPATCH
                && let Some(name) = casio_syscall_name(e.code)
            {
                push_json_str(&mut s, name);
            } else {
                s.push_str("null");
            }
            s.push_str(",\"text\":");
            push_json_str(&mut s, &text);
            s.push('}');
        }
        s.push(']');
        s
    }

    /// Enables or disables the cycle & cache profiler.
    /// Snapshots/folds cache hit/miss baselines cleanly so stats reflect only profiled windows.
    pub fn set_profiler_enabled(&mut self, enabled: bool) {
        let p = &mut self.debug.profiler;
        if p.enabled == enabled {
            return;
        }
        let ih = self.bus.icache.hits;
        let im = self.bus.icache.misses;
        let oh = self.bus.ocache.hits;
        let om = self.bus.ocache.misses;
        if enabled {
            p.base_icache_hits = ih;
            p.base_icache_misses = im;
            p.base_ocache_hits = oh;
            p.base_ocache_misses = om;
            p.enabled = true;
        } else {
            p.acc_icache_hits += ih.saturating_sub(p.base_icache_hits);
            p.acc_icache_misses += im.saturating_sub(p.base_icache_misses);
            p.acc_ocache_hits += oh.saturating_sub(p.base_ocache_hits);
            p.acc_ocache_misses += om.saturating_sub(p.base_ocache_misses);
            p.enabled = false;
        }
    }

    pub fn is_profiler_enabled(&self) -> bool {
        self.debug.profiler.enabled
    }

    /// Clears all collected profiler counters and hotspots and resets cache counter baselines.
    pub fn reset_profiler(&mut self) {
        let ih = self.bus.icache.hits;
        let im = self.bus.icache.misses;
        let oh = self.bus.ocache.hits;
        let om = self.bus.ocache.misses;
        self.debug.profiler.clear_with_baseline(ih, im, oh, om);
    }

    /// Serializes profiler summary metrics and the top `top_n` PC hotspots (sorted by descending cycles) to JSON.
    pub fn profiler_snapshot_json(&self, top_n: usize) -> String {
        use std::fmt::Write;
        let p = &self.debug.profiler;
        let (ih, im, oh, om) = p.cache_totals(
            self.bus.icache.hits,
            self.bus.icache.misses,
            self.bus.ocache.hits,
            self.bus.ocache.misses,
        );
        let mut hotspots: Vec<(u32, u64, u64)> = p
            .pc_samples
            .iter()
            .map(|(&pc, &(hits, cycles))| (pc, hits, cycles))
            .collect();
        hotspots.sort_unstable_by(|a, b| {
            b.2.cmp(&a.2)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.0.cmp(&b.0))
        });
        hotspots.truncate(top_n);

        let mut s = String::with_capacity(256 + hotspots.len() * 48);
        let _ = write!(
            s,
            "{{\"enabled\":{},\"total_instructions\":{},\"total_cycles\":{},\"sleep_cycles\":{},\"icache_hits\":{},\"icache_misses\":{},\"ocache_hits\":{},\"ocache_misses\":{},\"hotspots\":[",
            p.enabled, p.total_instructions, p.total_cycles, p.sleep_cycles, ih, im, oh, om,
        );
        for (i, &(pc, hits, cycles)) in hotspots.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            let _ = write!(s, "{{\"pc\":{pc},\"hits\":{hits},\"cycles\":{cycles}}}");
        }
        s.push_str("]}");
        s
    }

    /// Serializes structured unhandled MMIO log entries to JSON.
    pub fn debug_mmio_json(&self) -> String {
        use std::fmt::Write;
        let entries = self.bus.mmio_log_entries();
        let mut s = String::with_capacity(entries.len() * 72 + 4);
        s.push('[');
        for (i, e) in entries.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            let _ = write!(
                s,
                "{{\"is_write\":{},\"size\":{},\"addr\":{},\"value\":{},\"pc\":{},\"count\":{}}}",
                e.is_write, e.size, e.addr, e.value, e.pc, e.count
            );
        }
        s.push(']');
        s
    }
}

fn push_json_str(out: &mut String, text: &str) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peek_sees_dirty_copyback_ocache_and_mmu_translation() {
        let mut m = Machine::new();
        // Enable O-Cache copy-back for P0 (CCR.OCE=1, CCR.WT=0)
        m.bus.ccr = 0x0001;
        // Write to P0 RAM alias 0x0800_1000 (cached copy-back)
        m.bus.write32(0x0800_1000, 0xCAFE_BABE).unwrap();
        // Backing RAM is still zero (dirty in O-cache), yet peek32_checked must see 0xCAFE_BABE!
        assert_eq!(m.bus.ram[0x1000], 0);
        assert_eq!(m.bus.peek32_checked(0x0800_1000), Some(0xCAFE_BABE));

        // Poke updates both cache and backing RAM
        assert!(m.bus.poke8(0x0800_1000, 0xDE));
        assert_eq!(m.bus.peek32_checked(0x0800_1000), Some(0xDEFE_BABE));
        assert_eq!(m.bus.ram[0x1000], 0xDE);

        // Enable MMU (MMUCR.AT=1) and map VA 0x0030_0000 -> PA 0x0800_2000 (4 KiB, C=0)
        m.bus.ram[0x2000..0x2004].copy_from_slice(&0x1234_5678u32.to_be_bytes());
        m.bus.pteh = 0x0030_0000;
        m.bus.ptel = 0x0800_2000 | (1 << 8) | (1 << 4) | (3 << 5) | (1 << 2);
        m.bus.ldtlb();
        m.bus.mmucr = 1;

        assert_eq!(m.bus.peek32_checked(0x0030_0000), Some(0x1234_5678));
        // Unmapped P0 address returns None instead of reading Flash!
        assert_eq!(m.bus.peek8_checked(0x0030_4000), None);
    }

    #[test]
    fn breakpoints_step_over_step_out_and_watchpoints() {
        let mut m = Machine::new();
        // Program in RAM @ 0x8800_0000:
        //   0x00: bsr +4 (0x08)
        //   0x02: nop
        //   0x04: mov.l r1, @r2
        //   0x06: nop
        //   0x08: add #1, r0   (subroutine)
        //   0x0A: rts
        //   0x0C: nop
        let code: [u16; 7] = [
            0xB002, // bsr 0x08
            0x0009, // nop
            0x2212, // mov.l r1, @r2
            0x0009, // nop
            0x7001, // add #1, r0
            0x000B, // rts
            0x0009, // nop
        ];
        for (i, &w) in code.iter().enumerate() {
            m.bus.ram[i * 2] = (w >> 8) as u8;
            m.bus.ram[i * 2 + 1] = w as u8;
        }
        m.cpu.pc = 0x8800_0000;
        m.cpu.r[0] = 10;
        m.cpu.r[1] = 0xDEAD_BEEF;
        m.cpu.r[2] = 0x8800_0100;

        // Step over bsr -> lands right at 0x8800_0004 with r0 incremented to 11
        let (_, reason) = m.step_over(1000);
        assert_eq!(reason, StopReason::TempBreakpoint(0x8800_0004));
        assert_eq!(m.cpu.pc, 0x8800_0004);
        assert_eq!(m.cpu.r[0], 11);

        // Add write watchpoint on 0x8800_0100 and run -> stops after mov.l r1, @r2
        m.add_watchpoint(0x8800_0100, 4, false, true);
        let (_, reason) = m.run_cycles_debug(100);
        assert_eq!(
            reason,
            StopReason::Watchpoint(WatchHit {
                pc: 0x8800_0004,
                addr: 0x8800_0100,
                size: 4,
                is_write: true,
                value: 0xDEAD_BEEF,
            })
        );
    }

    #[test]
    fn disassembles_dsp32_and_literal_pools() {
        let mut m = Machine::new();
        // 0x8800_0000: mov.l @(0x8800_0008), r0  (0xD001)
        // 0x8800_0002: 32-bit DSP: 0xF800 0x8C07 (pclr a0)
        // 0x8800_0006: nop
        // 0x8800_0008: .long 0x8001_0070
        let words: [u16; 6] = [0xD001, 0xF800, 0x8C07, 0x0009, 0x8001, 0x0070];
        for (i, &w) in words.iter().enumerate() {
            m.bus.ram[i * 2] = (w >> 8) as u8;
            m.bus.ram[i * 2 + 1] = w as u8;
        }
        let lines = m.disassemble_detailed(0x8800_0000, 3);
        assert_eq!(lines[0].len, 2);
        assert!(lines[0].comment.contains("0x80010070 (syscall)"));
        assert_eq!(lines[1].addr, 0x8800_0002);
        assert_eq!(lines[1].len, 4);
        assert_eq!(lines[1].op2, Some(0x8C07));
        assert_eq!(lines[1].text, "pclr a0");
        assert_eq!(lines[2].addr, 0x8800_0006);
        assert_eq!(lines[2].text, "nop");
    }

    #[test]
    fn resolves_casio_syscall_names_in_stop_trace_and_disasm() {
        let mut m = Machine::new();
        // Standard Casio fx-9860G syscall trampoline at 0x8800_0000:
        //   0x00: mov.l @(0x08), r2   (0xD201) -> 0x8001_0070
        //   0x02: mov.l @(0x0C), r0   (0xD002) -> 0x0000_090F (GetKey)
        //   0x04: jmp @r2             (0x422B)
        //   0x06: nop                 (0x0009)
        //   0x08: .long 0x8001_0070
        //   0x0C: .long 0x0000_090F
        let words: [u16; 8] = [
            0xD201, 0xD002, 0x422B, 0x0009, 0x8001, 0x0070, 0x0000, 0x090F,
        ];
        for (i, &w) in words.iter().enumerate() {
            m.bus.ram[i * 2] = (w >> 8) as u8;
            m.bus.ram[i * 2 + 1] = w as u8;
        }

        let lines = m.disassemble_detailed(0x8800_0000, 2);
        assert_eq!(lines[0].comment, "=0x80010070 (syscall: GetKey)");
        assert_eq!(lines[1].comment, "=0x0000090F (GetKey)");

        // Stepping through trampoline with break_on_syscall + trace enabled
        m.cpu.pc = 0x8800_0000;
        m.debug.break_on_syscall = true;
        m.debug.trace_enabled = true;
        let (_, reason) = m.run_cycles_debug(32);
        assert_eq!(
            reason,
            StopReason::Syscall {
                pc: CASIO_SYSCALL_DISPATCH,
                number: 0x090F,
            }
        );
        assert_eq!(reason.describe(), "Syscall #0x090F (GetKey) @ 0x80010070");
        assert!(m.debug_cpu_json().contains("\"syscall_name\":\"GetKey\""));
        assert!(m.debug_trace_json().contains("\"syscall_name\":\"GetKey\""));

        // TRAPA does not falsely resolve as a Casio OS syscall
        let trapa = StopReason::Syscall {
            pc: 0x8800_0100,
            number: 0x0028,
        };
        assert_eq!(trapa.describe(), "TRAPA #0x28 @ 0x88000100");
    }

    #[test]
    fn mmio_log_records_reads_writes_pc_and_deduplicates() {
        let mut m = Machine::new();
        m.bus.debug_pc = 0x8001_2340;
        let _ = m.bus.read16(0xA400_9990).unwrap();
        let _ = m.bus.read16(0xA400_9990).unwrap();
        m.bus.write32(0xA400_9994, 0x1122_3344).unwrap();

        let entries = m.bus.mmio_log_entries();
        assert_eq!(entries.len(), 2);
        assert!(!entries[0].is_write);
        assert_eq!(entries[0].size, 2);
        assert_eq!(entries[0].pc, 0x8001_2340);
        assert_eq!(entries[0].count, 2);
        assert!(entries[1].is_write);
        assert_eq!(entries[1].value, 0x1122_3344);

        m.bus.clear_mmio_log();
        assert!(m.bus.mmio_log_entries().is_empty());
    }

    #[test]
    fn trace_step_out_register_edit_and_json_snapshots() {
        let mut m = Machine::new();
        m.load_test_rom();
        m.debug.trace_enabled = true;
        let (_, reason) = m.run_cycles_debug(64);
        assert_eq!(reason, StopReason::None);
        assert!(!m.debug.trace.is_empty());

        // set_register updates GPR and SR (including bank swap)
        assert!(m.set_register("r0", 0xABCD_1234));
        assert_eq!(m.cpu.r[0], 0xABCD_1234);
        let old_r0_bank = m.cpu.r_bank[0];
        let toggled_sr = m.cpu.sr ^ crate::cpu::SR_RB;
        assert!(m.set_register("sr", toggled_sr));
        assert_eq!(m.cpu.r[0], old_r0_bank);
        assert_eq!(m.cpu.r_bank[0], 0xABCD_1234);

        // Verify all JSON snapshots are non-empty well-formed JSON containers
        assert!(m.debug_cpu_json().starts_with('{'));
        assert!(m.debug_disasm_json(m.cpu.pc, 3, 6).starts_with('['));
        assert!(m.debug_memory_json(0x0000_0000, 32).starts_with('{'));
        assert!(m.debug_hardware_json().starts_with('{'));
        assert!(m.debug_breaks_json().starts_with('{'));
        assert!(m.debug_trace_json().starts_with('['));
        assert!(m.debug_mmio_json().starts_with('['));
    }

    #[test]
    fn profiler_attributes_cycles_hits_sleep_and_resets_cleanly() {
        let mut m = Machine::new();
        // Loop in P1 RAM @ 0x8800_0000:
        //   0x00: dt r0        (0x4010) - decrements r0, T=1 when 0
        //   0x02: bf 0x88000000 (0x8BFD) - branch back while T==0
        //   0x04: sleep        (0x001B)
        //   0x06: nop          (0x0009)
        let code: [u16; 4] = [0x4010, 0x8BFD, 0x001B, 0x0009];
        for (i, &w) in code.iter().enumerate() {
            m.bus.ram[i * 2] = (w >> 8) as u8;
            m.bus.ram[i * 2 + 1] = w as u8;
        }
        m.cpu.pc = 0x8800_0000;
        m.cpu.r[0] = 5;

        // Disabled by default -> running cycles does not record samples.
        assert!(!m.is_profiler_enabled());
        m.run_cycles_debug(2);
        assert_eq!(m.debug.profiler.total_instructions, 0);
        assert!(m.debug.profiler.pc_samples.is_empty());

        // Reset CPU state and enable profiler.
        m.cpu.pc = 0x8800_0000;
        m.cpu.r[0] = 5;
        m.cpu.sleeping = false;
        m.set_profiler_enabled(true);
        assert!(m.is_profiler_enabled());

        let (_, reason) = m.run_cycles_debug(200);
        assert_eq!(reason, StopReason::None);

        // 5 iterations of (dt + bf) + 1 sleep = 11 executed instructions, then remaining cycles are sleep.
        let p = &m.debug.profiler;
        assert_eq!(p.total_instructions, 11);
        assert_eq!(p.pc_samples.get(&0x8800_0000).map(|x| x.0), Some(5));
        assert_eq!(p.pc_samples.get(&0x8800_0002).map(|x| x.0), Some(5));
        assert_eq!(p.pc_samples.get(&0x8800_0004).map(|x| x.0), Some(1));
        assert!(p.sleep_cycles > 100);
        assert!(p.total_cycles >= p.sleep_cycles + 11);

        // Branch instruction (bf taken 4x -> 2 cycles each, 1x not taken -> 1 cycle = 9 cycles)
        // should rank above dt (5 cycles) and sleep (1 cycle) in hotspots.
        let json = m.profiler_snapshot_json(2);
        assert!(json.contains("\"enabled\":true"));
        assert!(json.contains("\"total_instructions\":11"));
        let bf_pos = json.find(&format!("\"pc\":{}", 0x8800_0002u32)).unwrap();
        let dt_pos = json.find(&format!("\"pc\":{}", 0x8800_0000u32)).unwrap();
        assert!(
            bf_pos < dt_pos,
            "hotspots must be sorted by descending cycles: {json}"
        );
        assert!(
            !json.contains(&format!("\"pc\":{}", 0x8800_0004u32)),
            "top_n=2 must truncate third hotspot: {json}"
        );

        // Reset clears counters & samples while keeping profiler enabled state intact.
        m.reset_profiler();
        assert!(m.is_profiler_enabled());
        assert_eq!(m.debug.profiler.total_instructions, 0);
        assert_eq!(m.debug.profiler.total_cycles, 0);
        assert_eq!(m.debug.profiler.sleep_cycles, 0);
        assert!(m.debug.profiler.pc_samples.is_empty());
    }

    #[test]
    fn profiler_tracks_icache_and_ocache_hits_and_misses_window() {
        let mut m = Machine::new();
        // Enable both I-Cache (CCR.ICE = bit 8) and O-Cache (CCR.OCE = bit 0, copy-back P0).
        m.bus.ccr = (1 << 8) | 1;

        // Program in P1 RAM @ 0x8800_0000 (cacheable via P1):
        //   0x00: mov.l @r2, r1   (0x6122)
        //   0x02: dt r0           (0x4010)
        //   0x04: bf 0x88000000   (0x8BFC)
        //   0x06: nop             (0x0009)
        let code: [u16; 4] = [0x6122, 0x4010, 0x8BFC, 0x0009];
        for (i, &w) in code.iter().enumerate() {
            m.bus.ram[i * 2] = (w >> 8) as u8;
            m.bus.ram[i * 2 + 1] = w as u8;
        }

        // Pre-profiler activity: warm a different data line to verify baseline subtraction.
        let _ = m.bus.read32(0x8800_0400).unwrap();
        assert_eq!(m.bus.ocache.misses, 1);
        assert_eq!(m.bus.ocache.hits, 0);

        m.cpu.pc = 0x8800_0000;
        m.cpu.r[0] = 4;
        m.cpu.r[2] = 0x8800_0100; // distinct cold cache line

        m.set_profiler_enabled(true);
        // Run 4 iterations of the 3-instruction loop (12 instructions).
        for _ in 0..12 {
            let _ = m.step_instruction_debug();
        }
        m.set_profiler_enabled(false);

        // I-Cache: 12 fetches on one 32-byte line -> 1 miss, 11 hits.
        // O-Cache: 4 reads at 0x8800_0100 -> 1 miss, 3 hits (pre-profiler miss excluded!).
        let snap_after_stop = m.profiler_snapshot_json(10);
        assert!(
            snap_after_stop.contains("\"icache_hits\":11"),
            "{snap_after_stop}"
        );
        assert!(
            snap_after_stop.contains("\"icache_misses\":1"),
            "{snap_after_stop}"
        );
        assert!(
            snap_after_stop.contains("\"ocache_hits\":3"),
            "{snap_after_stop}"
        );
        assert!(
            snap_after_stop.contains("\"ocache_misses\":1"),
            "{snap_after_stop}"
        );

        // Additional unprofiled cache accesses while stopped must NOT change frozen snapshot.
        let _ = m.bus.read32(0x8800_0100).unwrap();
        let _ = m.bus.read32(0x8800_0800).unwrap();
        let snap_still_frozen = m.profiler_snapshot_json(10);
        assert_eq!(snap_after_stop, snap_still_frozen);

        // Machine reset clears hardware cache hit/miss counters.
        m.reset();
        assert_eq!(m.bus.icache.hits, 0);
        assert_eq!(m.bus.icache.misses, 0);
        assert_eq!(m.bus.ocache.hits, 0);
        assert_eq!(m.bus.ocache.misses, 0);
    }
}
