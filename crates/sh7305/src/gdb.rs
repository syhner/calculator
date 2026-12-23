//! Native GDB Remote Serial Protocol (RSP) stub for the SH7305 (SH-4A big-endian) emulator.
//!
//! Zero external crate dependencies — built purely on `std::net::{TcpListener, TcpStream}`.
//!
//! ## Register Layout (Standard GDB `sh4` / `sh` Big-Endian, 59 × 32-bit registers)
//!
//! Matches GNU GDB's `gdb/sh-tdep.c` raw register numbering (`NUM_REGS = 59`, 236 bytes / 472 hex
//! characters in the `g`/`G` packets):
//!
//! | Index   | Register             | Notes                                                     |
//! |---------|----------------------|-----------------------------------------------------------|
//! | 0..=15  | `r0` .. `r15`        | General-purpose registers (`r15` = SP)                    |
//! | 16      | `pc`                 | Program counter                                           |
//! | 17      | `pr`                 | Procedure register                                        |
//! | 18      | `gbr`                | Global base register                                      |
//! | 19      | `vbr`                | Vector base register                                      |
//! | 20      | `mach`               | Multiply-and-accumulate high                              |
//! | 21      | `macl`               | Multiply-and-accumulate low                               |
//! | 22      | `sr`                 | Status register                                           |
//! | 23      | `fpul`               | Placeholder `0` (SH7305 / SH4AL-DSP has no hardware FPU)  |
//! | 24      | `fpscr`              | Placeholder `0` (SH7305 / SH4AL-DSP has no hardware FPU)  |
//! | 25..=40 | `fr0` .. `fr15`      | Placeholders `0` (16 FPU regs, absent on SH7305)          |
//! | 41      | `ssr`                | Saved status register                                     |
//! | 42      | `spc`                | Saved program counter                                     |
//! | 43..=50 | `r0_bank0`..`r7_bank0` | Bank 0 `R0..R7` (active when `SR.MD==0 || SR.RB==0`)    |
//! | 51..=58 | `r0_bank1`..`r7_bank1` | Bank 1 `R0..R7` (active when `SR.MD==1 && SR.RB==1`)    |

use std::collections::{BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

use crate::Machine;
use crate::cpu::{SR_MD, SR_RB};
use crate::debug::StopReason;
use crate::lcd::{LCD_HEIGHT, LCD_VISIBLE_COLS};

/// Total number of 32-bit registers in GDB's standard `sh4` `g`/`G` register packet.
pub const NUM_REGS: usize = 59;

/// Advertised maximum RSP packet size in bytes.
pub const MAX_PACKET_SIZE: usize = 4096;

/// Target description XML returned by `qXfer:features:read:target.xml`.
///
/// Declares `<architecture>sh4</architecture>` so `gdb-multiarch` and `sh3eb-elf-gdb` select
/// GDB's built-in 59-register SuperH `sh4` register layout automatically.
pub const TARGET_XML: &str = concat!(
    "<?xml version=\"1.0\"?>\n",
    "<!DOCTYPE target SYSTEM \"gdb-target.dtd\">\n",
    "<target version=\"1.0\">\n",
    "  <architecture>sh4</architecture>\n",
    "</target>\n",
);

const SIGINT: u8 = 2;
const SIGILL: u8 = 4;
const SIGTRAP: u8 = 5;
const SIGSEGV: u8 = 11;

const CONTINUE_SLICE_CYCLES: u32 = 4096;
const IDLE_RUN_SLICE_CYCLES: u32 = 16_384;

/// Reason a GDB TCP session ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionOutcome {
    /// Client sent `D` (detach).
    Detached,
    /// Client sent `k` (kill).
    Killed,
    /// Client closed the TCP connection unexpectedly.
    Disconnected,
}

/// Action returned by [`GdbStub::handle_packet`] to the transport loop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PacketAction {
    /// Send the given raw payload as an RSP packet.
    Reply(Vec<u8>),
    /// Resume execution (optionally jumping to `addr` first) until a stop condition or Ctrl-C.
    Continue { addr: Option<u32> },
    /// Reply `OK` and end the session cleanly.
    Detach,
    /// Terminate the session immediately (no reply required by RSP).
    Kill,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WatchKind {
    Write,  // Z2
    Read,   // Z3
    Access, // Z4
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GdbWatchpoint {
    kind: WatchKind,
    addr: u32,
    len: u32,
}

/// Computes the 8-bit modulo-256 RSP packet checksum.
#[inline]
pub fn checksum(data: &[u8]) -> u8 {
    data.iter().fold(0u8, |acc, &b| acc.wrapping_add(b))
}

/// Frames a payload as `$<payload>#<xx>`.
pub fn frame_packet(payload: &[u8]) -> Vec<u8> {
    let ck = checksum(payload);
    let mut out = Vec::with_capacity(payload.len() + 4);
    out.push(b'$');
    out.extend_from_slice(payload);
    out.push(b'#');
    out.push(hex_nibble(ck >> 4));
    out.push(hex_nibble(ck & 0xF));
    out
}

/// Escapes RSP binary data (`$`, `#`, `}`, `*` prefixed with `}` and XORed with `0x20`).
pub fn escape_binary(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    for &b in data {
        if matches!(b, b'$' | b'#' | b'}' | b'*') {
            out.push(b'}');
            out.push(b ^ 0x20);
        } else {
            out.push(b);
        }
    }
    out
}

/// Unescapes RSP binary data (`}` followed by `b` becomes `b ^ 0x20`).
pub fn unescape_binary(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        if data[i] == b'}' {
            i += 1;
            if i >= data.len() {
                return None;
            }
            out.push(data[i] ^ 0x20);
        } else {
            out.push(data[i]);
        }
        i += 1;
    }
    Some(out)
}

#[inline]
fn hex_nibble(n: u8) -> u8 {
    match n & 0xF {
        0..=9 => b'0' + (n & 0xF),
        v => b'a' + (v - 10),
    }
}

#[inline]
fn decode_hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn encode_hex(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(hex_nibble(b >> 4));
        out.push(hex_nibble(b & 0xF));
    }
    out
}

fn decode_hex(hex: &[u8]) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    for pair in hex.as_chunks::<2>().0 {
        let hi = decode_hex_nibble(pair[0])?;
        let lo = decode_hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn parse_hex_u32(s: &str) -> Option<u32> {
    if s.is_empty() || s.len() > 8 {
        return None;
    }
    u32::from_str_radix(s, 16).ok()
}

fn parse_hex_usize(s: &str) -> Option<usize> {
    if s.is_empty() {
        return None;
    }
    usize::from_str_radix(s, 16).ok()
}

#[inline]
fn is_bank1_active(sr: u32) -> bool {
    (sr & SR_MD) != 0 && (sr & SR_RB) != 0
}

/// Stateful GDB Remote Serial Protocol stub attached to a [`Machine`].
#[derive(Clone, Debug)]
pub struct GdbStub {
    no_ack_mode: bool,
    last_signal: u8,
    sw_breakpoints: BTreeSet<u32>,
    hw_breakpoints: BTreeSet<u32>,
    watchpoints: Vec<GdbWatchpoint>,
}

impl Default for GdbStub {
    fn default() -> Self {
        Self::new()
    }
}

impl GdbStub {
    pub fn new() -> Self {
        Self {
            no_ack_mode: false,
            last_signal: SIGTRAP,
            sw_breakpoints: BTreeSet::new(),
            hw_breakpoints: BTreeSet::new(),
            watchpoints: Vec::new(),
        }
    }

    /// Returns whether `QStartNoAckMode` has been negotiated on the active session.
    pub fn no_ack_mode(&self) -> bool {
        self.no_ack_mode
    }

    /// Resets per-connection protocol state (called when a new TCP client connects).
    pub fn reset_session(&mut self) {
        self.no_ack_mode = false;
        self.last_signal = SIGTRAP;
    }

    /// Accepts a single GDB client on `listener` and serves RSP commands until detach/kill/EOF.
    pub fn serve_listener(
        &mut self,
        machine: &mut Machine,
        listener: &TcpListener,
    ) -> io::Result<SessionOutcome> {
        listener.set_nonblocking(false)?;
        let (stream, _) = listener.accept()?;
        self.serve_stream(machine, stream)
    }

    /// Runs `machine` continuously while waiting for a GDB client to connect on `listener`,
    /// then halts the emulator and serves the GDB session.
    pub fn serve_listener_while_running(
        &mut self,
        machine: &mut Machine,
        listener: &TcpListener,
    ) -> io::Result<SessionOutcome> {
        listener.set_nonblocking(true)?;
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    if !machine.cpu.halted {
                        let (_, stop) = machine.run_cycles_debug(IDLE_RUN_SLICE_CYCLES);
                        if stop.is_stop() {
                            self.last_signal = self.signal_for_stop(stop);
                        }
                    } else {
                        thread::sleep(Duration::from_millis(5));
                    }
                }
                Err(e) => return Err(e),
            }
        };
        let _ = listener.set_nonblocking(false);
        self.serve_stream(machine, stream)
    }

    /// Serves a GDB RSP session over an already-connected `TcpStream`.
    pub fn serve_stream(
        &mut self,
        machine: &mut Machine,
        stream: TcpStream,
    ) -> io::Result<SessionOutcome> {
        self.reset_session();
        let _ = stream.set_nodelay(true);
        let _ = stream.set_nonblocking(false);
        let mut conn = RspConnection::new(stream);

        loop {
            match conn.read_packet(self.no_ack_mode)? {
                Incoming::Eof => return Ok(SessionOutcome::Disconnected),
                Incoming::Interrupt => {
                    self.last_signal = SIGINT;
                    let reply = format!("S{:02x}", self.last_signal);
                    if !conn.send_packet(reply.as_bytes(), self.no_ack_mode)? {
                        return Ok(SessionOutcome::Disconnected);
                    }
                }
                Incoming::Packet(pkt) => {
                    let was_no_ack = self.no_ack_mode;
                    match self.handle_packet(machine, &pkt) {
                        PacketAction::Reply(reply) => {
                            // Note: QStartNoAckMode switches no_ack_mode on *after* its own OK reply,
                            // and we do not block for a trailing '+' after QStartNoAckMode's OK
                            // (read_packet safely ignores any leading '+' from GDB).
                            let send_no_ack = was_no_ack || self.no_ack_mode;
                            if !conn.send_packet(&reply, send_no_ack)? {
                                return Ok(SessionOutcome::Disconnected);
                            }
                        }
                        PacketAction::Continue { addr } => {
                            conn.set_nonblocking(true)?;
                            let mut disconnected = false;
                            let reply = self.continue_with_interrupt(machine, addr, None, || {
                                match conn.poll_interrupt() {
                                    Ok(PollInterrupt::Break) => true,
                                    Ok(PollInterrupt::None) => false,
                                    Ok(PollInterrupt::Eof) | Err(_) => {
                                        disconnected = true;
                                        true
                                    }
                                }
                            });
                            conn.set_nonblocking(false)?;
                            if disconnected {
                                return Ok(SessionOutcome::Disconnected);
                            }
                            if !conn.send_packet(reply.as_bytes(), self.no_ack_mode)? {
                                return Ok(SessionOutcome::Disconnected);
                            }
                        }
                        PacketAction::Detach => {
                            let _ = conn.send_packet(b"OK", self.no_ack_mode);
                            return Ok(SessionOutcome::Detached);
                        }
                        PacketAction::Kill => {
                            return Ok(SessionOutcome::Killed);
                        }
                    }
                }
            }
        }
    }

    /// Processes a single unframed RSP packet payload against `machine`.
    pub fn handle_packet(&mut self, machine: &mut Machine, packet: &[u8]) -> PacketAction {
        if packet.is_empty() {
            return PacketAction::Reply(Vec::new());
        }

        // Binary memory write `X<addr>,<len>:<bin>` must be parsed on raw bytes before UTF-8.
        if packet[0] == b'X' {
            return PacketAction::Reply(self.cmd_write_mem_binary(machine, &packet[1..]));
        }

        let Ok(text) = std::str::from_utf8(packet) else {
            return PacketAction::Reply(b"E01".to_vec());
        };

        if text == "?" {
            return PacketAction::Reply(format!("S{:02x}", self.last_signal).into_bytes());
        }
        if text == "g" {
            return PacketAction::Reply(self.cmd_read_regs(machine));
        }
        if let Some(rest) = text.strip_prefix('G') {
            return PacketAction::Reply(self.cmd_write_regs(machine, rest));
        }
        if let Some(rest) = text.strip_prefix('p') {
            return PacketAction::Reply(self.cmd_read_reg(machine, rest));
        }
        if let Some(rest) = text.strip_prefix('P') {
            return PacketAction::Reply(self.cmd_write_reg(machine, rest));
        }
        if let Some(rest) = text.strip_prefix('m') {
            return PacketAction::Reply(self.cmd_read_mem(machine, rest));
        }
        if let Some(rest) = text.strip_prefix('M') {
            return PacketAction::Reply(self.cmd_write_mem_hex(machine, rest));
        }
        if let Some(rest) = text.strip_prefix('s') {
            let addr = if rest.is_empty() {
                None
            } else {
                match parse_hex_u32(rest) {
                    Some(a) => Some(a),
                    None => return PacketAction::Reply(b"E01".to_vec()),
                }
            };
            return PacketAction::Reply(self.step_once(machine, addr).into_bytes());
        }
        if let Some(rest) = text.strip_prefix('c') {
            let addr = if rest.is_empty() {
                None
            } else {
                match parse_hex_u32(rest) {
                    Some(a) => Some(a),
                    None => return PacketAction::Reply(b"E01".to_vec()),
                }
            };
            return PacketAction::Continue { addr };
        }
        if let Some(rest) = text.strip_prefix('Z') {
            return PacketAction::Reply(self.cmd_insert_bp_wp(machine, rest));
        }
        if let Some(rest) = text.strip_prefix('z') {
            return PacketAction::Reply(self.cmd_remove_bp_wp(machine, rest));
        }
        if text == "D" || text.starts_with("D;") {
            return PacketAction::Detach;
        }
        if text == "k" {
            return PacketAction::Kill;
        }
        if text == "QStartNoAckMode" {
            self.no_ack_mode = true;
            return PacketAction::Reply(b"OK".to_vec());
        }
        if text.starts_with("qSupported") {
            let reply = format!(
                "PacketSize={MAX_PACKET_SIZE:x};QStartNoAckMode+;qXfer:features:read+;vContSupported+"
            );
            return PacketAction::Reply(reply.into_bytes());
        }
        if text == "qAttached" || text.starts_with("qAttached:") {
            return PacketAction::Reply(b"1".to_vec());
        }
        if text == "qC" {
            return PacketAction::Reply(b"QC1".to_vec());
        }
        if text == "qfThreadInfo" {
            return PacketAction::Reply(b"m1".to_vec());
        }
        if text == "qsThreadInfo" {
            return PacketAction::Reply(b"l".to_vec());
        }
        if text.starts_with("Hg") || text.starts_with("Hc") || text.starts_with('T') {
            return PacketAction::Reply(b"OK".to_vec());
        }
        if let Some(rest) = text.strip_prefix("qXfer:features:read:") {
            return PacketAction::Reply(self.cmd_xfer_features(rest));
        }
        if let Some(rest) = text.strip_prefix("qRcmd,") {
            return PacketAction::Reply(self.cmd_monitor(machine, rest));
        }
        if text == "vCont?" {
            return PacketAction::Reply(b"vCont;c;C;s;S".to_vec());
        }
        if let Some(rest) = text.strip_prefix("vCont;") {
            return self.cmd_vcont(machine, rest);
        }

        // Unsupported packet -> empty reply per RSP spec.
        PacketAction::Reply(Vec::new())
    }

    /// Runs `machine` in small cycle slices until a stop condition occurs, `poll_interrupt`
    /// returns `true`, or `max_cycles` (if set) is exhausted. Returns the RSP stop reply string.
    pub fn continue_with_interrupt<F>(
        &mut self,
        machine: &mut Machine,
        addr: Option<u32>,
        max_cycles: Option<u64>,
        mut poll_interrupt: F,
    ) -> String
    where
        F: FnMut() -> bool,
    {
        if let Some(pc) = addr {
            self.jump_pc(machine, pc);
        }

        let mut total_cycles = 0u64;
        loop {
            if poll_interrupt() {
                self.last_signal = SIGINT;
                return format!("S{:02x}", SIGINT);
            }

            let slice = match max_cycles {
                Some(limit) => {
                    let rem = limit.saturating_sub(total_cycles);
                    if rem == 0 {
                        self.last_signal = SIGINT;
                        return format!("S{:02x}", SIGINT);
                    }
                    rem.min(CONTINUE_SLICE_CYCLES as u64) as u32
                }
                None => CONTINUE_SLICE_CYCLES,
            };

            let (done, reason) = machine.run_cycles_debug(slice);
            total_cycles = total_cycles.saturating_add(done as u64);

            if reason.is_stop() {
                return self.format_stop_reply(reason);
            }
        }
    }

    /// Executes a single instruction via `machine.step_instruction_debug()` and returns
    /// the formatted RSP stop reply.
    pub fn step_once(&mut self, machine: &mut Machine, addr: Option<u32>) -> String {
        if let Some(pc) = addr {
            self.jump_pc(machine, pc);
        }
        let (_, reason) = machine.step_instruction_debug();
        if reason.is_stop() {
            self.format_stop_reply(reason)
        } else {
            self.last_signal = SIGTRAP;
            "T05".to_string()
        }
    }

    fn jump_pc(&self, machine: &mut Machine, pc: u32) {
        machine.cpu.pc = pc & !1;
        machine.cpu.delayed_target = None;
        machine.cpu.sleeping = false;
    }

    fn signal_for_stop(&self, reason: StopReason) -> u8 {
        match reason {
            StopReason::None
            | StopReason::Breakpoint(_)
            | StopReason::TempBreakpoint(_)
            | StopReason::Watchpoint(_)
            | StopReason::Syscall { .. }
            | StopReason::Halted => SIGTRAP,
            StopReason::IllegalOpcode { .. } => SIGILL,
            StopReason::Exception { expevt, .. } => {
                if expevt == 0x160 {
                    SIGTRAP
                } else {
                    SIGSEGV
                }
            }
            StopReason::Interrupt { .. } => SIGINT,
        }
    }

    fn format_stop_reply(&mut self, reason: StopReason) -> String {
        let sig = self.signal_for_stop(reason);
        self.last_signal = sig;
        match reason {
            StopReason::Watchpoint(hit) => {
                let kind = self.classify_watch_hit(hit.addr, hit.size, hit.is_write);
                let tag = match kind {
                    WatchKind::Write => "watch",
                    WatchKind::Read => "rwatch",
                    WatchKind::Access => "awatch",
                };
                format!("T{:02x}{tag}:{:x};", SIGTRAP, hit.addr)
            }
            StopReason::Breakpoint(_)
            | StopReason::TempBreakpoint(_)
            | StopReason::Syscall { .. } => format!("T{:02x}", sig),
            _ => format!("S{:02x}", sig),
        }
    }

    fn classify_watch_hit(&self, addr: u32, size: u8, is_write: bool) -> WatchKind {
        let start = addr as u64;
        let end = start + (size.max(1) as u64);
        for wp in &self.watchpoints {
            let wp_start = wp.addr as u64;
            let wp_end = wp_start + (wp.len.max(1) as u64);
            if start < wp_end && wp_start < end {
                match wp.kind {
                    WatchKind::Access => return WatchKind::Access,
                    WatchKind::Write if is_write => return WatchKind::Write,
                    WatchKind::Read if !is_write => return WatchKind::Read,
                    _ => {}
                }
            }
        }
        if is_write {
            WatchKind::Write
        } else {
            WatchKind::Read
        }
    }

    // ---- Register access (`g`, `G`, `p`, `P`) ----

    /// Reads register `idx` according to standard GDB `sh4` big-endian numbering (`0..NUM_REGS`).
    pub fn read_reg(machine: &Machine, idx: usize) -> Option<u32> {
        let c = &machine.cpu;
        let bank1 = is_bank1_active(c.sr);
        let val = match idx {
            0..=15 => c.r[idx],
            16 => c.pc,
            17 => c.pr,
            18 => c.gbr,
            19 => c.vbr,
            20 => c.mach,
            21 => c.macl,
            22 => c.sr,
            23..=40 => 0, // fpul, fpscr, fr0..fr15 (no FPU on SH7305)
            41 => c.ssr,
            42 => c.spc,
            43..=50 => {
                let b = idx - 43;
                if bank1 { c.r_bank[b] } else { c.r[b] }
            }
            51..=58 => {
                let b = idx - 51;
                if bank1 { c.r[b] } else { c.r_bank[b] }
            }
            _ => return None,
        };
        Some(val)
    }

    /// Writes register `idx` according to standard GDB `sh4` big-endian numbering (`0..NUM_REGS`).
    pub fn write_reg(machine: &mut Machine, idx: usize, val: u32) -> bool {
        let bank1 = is_bank1_active(machine.cpu.sr);
        match idx {
            0..=15 => machine.cpu.r[idx] = val,
            16 => {
                machine.cpu.pc = val & !1;
                machine.cpu.delayed_target = None;
            }
            17 => machine.cpu.pr = val,
            18 => machine.cpu.gbr = val,
            19 => machine.cpu.vbr = val,
            20 => machine.cpu.mach = val,
            21 => machine.cpu.macl = val,
            22 => {
                machine.cpu.set_sr(val);
                machine.bus.privileged = machine.cpu.privileged();
            }
            23..=40 => {} // fpul, fpscr, fr0..fr15 ignored (no FPU on SH7305)
            41 => machine.cpu.ssr = val,
            42 => machine.cpu.spc = val,
            43..=50 => {
                let b = idx - 43;
                if bank1 {
                    machine.cpu.r_bank[b] = val;
                } else {
                    machine.cpu.r[b] = val;
                }
            }
            51..=58 => {
                let b = idx - 51;
                if bank1 {
                    machine.cpu.r[b] = val;
                } else {
                    machine.cpu.r_bank[b] = val;
                }
            }
            _ => return false,
        }
        true
    }

    fn cmd_read_regs(&self, machine: &Machine) -> Vec<u8> {
        let mut out = Vec::with_capacity(NUM_REGS * 8);
        for idx in 0..NUM_REGS {
            let val = Self::read_reg(machine, idx).unwrap_or(0);
            out.extend_from_slice(&encode_hex(&val.to_be_bytes()));
        }
        out
    }

    fn cmd_write_regs(&self, machine: &mut Machine, hex: &str) -> Vec<u8> {
        let Some(bytes) = decode_hex(hex.as_bytes()) else {
            return b"E01".to_vec();
        };
        if !bytes.len().is_multiple_of(4) || bytes.len() > NUM_REGS * 4 {
            return b"E01".to_vec();
        }
        let regs: Vec<u32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&c| u32::from_be_bytes(c))
            .collect();

        // Apply SR first so active bank selection is settled before loading banked registers.
        if let Some(&sr) = regs.get(22) {
            machine.cpu.set_sr(sr);
            machine.bus.privileged = machine.cpu.privileged();
        }
        let bank1 = is_bank1_active(machine.cpu.sr);

        // Apply inactive bank slots first so r0..r7 (0..8) remain authoritative for the active bank.
        let inactive_base = if bank1 { 43 } else { 51 };
        for (b, slot) in machine.cpu.r_bank.iter_mut().enumerate() {
            if let Some(&val) = regs.get(inactive_base + b) {
                *slot = val;
            }
        }

        // Apply r0..r15 and control/system registers.
        for (idx, &val) in regs.iter().enumerate() {
            match idx {
                0..=15 => machine.cpu.r[idx] = val,
                16 => {
                    machine.cpu.pc = val & !1;
                    machine.cpu.delayed_target = None;
                }
                17 => machine.cpu.pr = val,
                18 => machine.cpu.gbr = val,
                19 => machine.cpu.vbr = val,
                20 => machine.cpu.mach = val,
                21 => machine.cpu.macl = val,
                22 => {} // already applied above
                23..=40 => {}
                41 => machine.cpu.ssr = val,
                42 => machine.cpu.spc = val,
                43..=58 => {} // inactive bank applied above; active bank driven by 0..=7
                _ => {}
            }
        }
        b"OK".to_vec()
    }

    fn cmd_read_reg(&self, machine: &Machine, rest: &str) -> Vec<u8> {
        let Some(idx) = parse_hex_usize(rest) else {
            return b"E01".to_vec();
        };
        let Some(val) = Self::read_reg(machine, idx) else {
            return b"E01".to_vec();
        };
        encode_hex(&val.to_be_bytes())
    }

    fn cmd_write_reg(&self, machine: &mut Machine, rest: &str) -> Vec<u8> {
        let Some((reg_str, val_str)) = rest.split_once('=') else {
            return b"E01".to_vec();
        };
        let Some(idx) = parse_hex_usize(reg_str) else {
            return b"E01".to_vec();
        };
        let Some(val_bytes) = decode_hex(val_str.as_bytes()) else {
            return b"E01".to_vec();
        };
        if val_bytes.len() != 4 {
            return b"E01".to_vec();
        }
        let val = u32::from_be_bytes([val_bytes[0], val_bytes[1], val_bytes[2], val_bytes[3]]);
        if Self::write_reg(machine, idx, val) {
            b"OK".to_vec()
        } else {
            b"E01".to_vec()
        }
    }

    // ---- Memory access (`m`, `M`, `X`) ----

    fn cmd_read_mem(&self, machine: &Machine, rest: &str) -> Vec<u8> {
        let Some((addr_str, len_str)) = rest.split_once(',') else {
            return b"E01".to_vec();
        };
        let (Some(addr), Some(len)) = (parse_hex_u32(addr_str), parse_hex_usize(len_str)) else {
            return b"E01".to_vec();
        };
        let max_bytes = MAX_PACKET_SIZE / 2;
        if len > max_bytes {
            return b"E01".to_vec();
        }
        let mut raw = Vec::with_capacity(len);
        for i in 0..len {
            raw.push(machine.bus.peek8(addr.wrapping_add(i as u32)));
        }
        encode_hex(&raw)
    }

    fn cmd_write_mem_hex(&self, machine: &mut Machine, rest: &str) -> Vec<u8> {
        let Some((header, hex_data)) = rest.split_once(':') else {
            return b"E01".to_vec();
        };
        let Some((addr_str, len_str)) = header.split_once(',') else {
            return b"E01".to_vec();
        };
        let (Some(addr), Some(len)) = (parse_hex_u32(addr_str), parse_hex_usize(len_str)) else {
            return b"E01".to_vec();
        };
        let Some(data) = decode_hex(hex_data.as_bytes()) else {
            return b"E01".to_vec();
        };
        if data.len() != len {
            return b"E01".to_vec();
        }
        for (i, &b) in data.iter().enumerate() {
            if !machine.bus.poke8(addr.wrapping_add(i as u32), b) {
                return b"E03".to_vec();
            }
        }
        b"OK".to_vec()
    }

    fn cmd_write_mem_binary(&self, machine: &mut Machine, rest: &[u8]) -> Vec<u8> {
        let Some(colon_pos) = rest.iter().position(|&b| b == b':') else {
            return b"E01".to_vec();
        };
        let Ok(header) = std::str::from_utf8(&rest[..colon_pos]) else {
            return b"E01".to_vec();
        };
        let Some((addr_str, len_str)) = header.split_once(',') else {
            return b"E01".to_vec();
        };
        let (Some(addr), Some(len)) = (parse_hex_u32(addr_str), parse_hex_usize(len_str)) else {
            return b"E01".to_vec();
        };
        let Some(data) = unescape_binary(&rest[colon_pos + 1..]) else {
            return b"E01".to_vec();
        };
        if data.len() != len {
            return b"E01".to_vec();
        }
        // Note: GDB probes `X` support with `X<addr>,0:` (zero-length write) — reply `OK`.
        for (i, &b) in data.iter().enumerate() {
            if !machine.bus.poke8(addr.wrapping_add(i as u32), b) {
                return b"E03".to_vec();
            }
        }
        b"OK".to_vec()
    }

    // ---- Breakpoints & Watchpoints (`Z`/`z`) ----

    fn parse_z_packet(rest: &str) -> Option<(u8, u32, u32)> {
        // Strip optional GDB condition/command suffix (`;...`).
        let core = rest.split(';').next()?;
        let mut parts = core.split(',');
        let ty = parts.next()?.parse::<u8>().ok()?;
        let addr = parse_hex_u32(parts.next()?)?;
        let kind = parse_hex_u32(parts.next()?)?;
        Some((ty, addr, kind))
    }

    fn cmd_insert_bp_wp(&mut self, machine: &mut Machine, rest: &str) -> Vec<u8> {
        let Some((ty, addr, kind)) = Self::parse_z_packet(rest) else {
            return b"E01".to_vec();
        };
        match ty {
            0 => {
                let aligned = addr & !1;
                self.sw_breakpoints.insert(aligned);
                machine.add_breakpoint(aligned);
                b"OK".to_vec()
            }
            1 => {
                let aligned = addr & !1;
                self.hw_breakpoints.insert(aligned);
                machine.add_breakpoint(aligned);
                b"OK".to_vec()
            }
            2..=4 => {
                let wp_kind = match ty {
                    2 => WatchKind::Write,
                    3 => WatchKind::Read,
                    _ => WatchKind::Access,
                };
                let len = kind.max(1);
                let entry = GdbWatchpoint {
                    kind: wp_kind,
                    addr,
                    len,
                };
                if !self.watchpoints.contains(&entry) {
                    self.watchpoints.push(entry);
                }
                let on_read = matches!(wp_kind, WatchKind::Read | WatchKind::Access);
                let on_write = matches!(wp_kind, WatchKind::Write | WatchKind::Access);
                machine.add_watchpoint(addr, len, on_read, on_write);
                b"OK".to_vec()
            }
            _ => Vec::new(),
        }
    }

    fn cmd_remove_bp_wp(&mut self, machine: &mut Machine, rest: &str) -> Vec<u8> {
        let Some((ty, addr, kind)) = Self::parse_z_packet(rest) else {
            return b"E01".to_vec();
        };
        match ty {
            0 => {
                let aligned = addr & !1;
                self.sw_breakpoints.remove(&aligned);
                if !self.hw_breakpoints.contains(&aligned) {
                    machine.remove_breakpoint(aligned);
                }
                b"OK".to_vec()
            }
            1 => {
                let aligned = addr & !1;
                self.hw_breakpoints.remove(&aligned);
                if !self.sw_breakpoints.contains(&aligned) {
                    machine.remove_breakpoint(aligned);
                }
                b"OK".to_vec()
            }
            2..=4 => {
                let wp_kind = match ty {
                    2 => WatchKind::Write,
                    3 => WatchKind::Read,
                    _ => WatchKind::Access,
                };
                let len = kind.max(1);
                if let Some(pos) = self
                    .watchpoints
                    .iter()
                    .position(|w| w.kind == wp_kind && w.addr == addr && w.len == len)
                {
                    self.watchpoints.remove(pos);
                }
                self.sync_machine_watchpoint(machine, addr, len);
                b"OK".to_vec()
            }
            _ => Vec::new(),
        }
    }

    /// Recomputes `machine.bus.watchpoints` for `(addr, len)` after a GDB `z2`/`z3`/`z4` removal.
    fn sync_machine_watchpoint(&self, machine: &mut Machine, addr: u32, len: u32) {
        let mut on_read = false;
        let mut on_write = false;
        for w in &self.watchpoints {
            if w.addr == addr && w.len == len {
                on_read |= matches!(w.kind, WatchKind::Read | WatchKind::Access);
                on_write |= matches!(w.kind, WatchKind::Write | WatchKind::Access);
            }
        }
        if let Some(idx) = machine
            .bus
            .watchpoints
            .iter()
            .position(|w| w.addr == addr && w.len == len)
        {
            if on_read || on_write {
                machine.bus.watchpoints[idx].on_read = on_read;
                machine.bus.watchpoints[idx].on_write = on_write;
            } else {
                machine.remove_watchpoint(idx);
            }
        }
    }

    // ---- `vCont` ----

    fn cmd_vcont(&mut self, machine: &mut Machine, rest: &str) -> PacketAction {
        // Pick the first action in `vCont;action[:thread-id][;...]`.
        let Some(first) = rest.split(';').next() else {
            return PacketAction::Reply(b"E01".to_vec());
        };
        let action = first.split(':').next().unwrap_or("");
        if action == "c" || action.starts_with('C') {
            PacketAction::Continue { addr: None }
        } else if action == "s" || action.starts_with('S') {
            PacketAction::Reply(self.step_once(machine, None).into_bytes())
        } else {
            PacketAction::Reply(Vec::new())
        }
    }

    // ---- `qXfer:features:read` ----

    fn cmd_xfer_features(&self, rest: &str) -> Vec<u8> {
        let Some((annex, range)) = rest.split_once(':') else {
            return b"E00".to_vec();
        };
        if annex != "target.xml" {
            return b"E00".to_vec();
        }
        let Some((off_str, len_str)) = range.split_once(',') else {
            return b"E00".to_vec();
        };
        let (Some(offset), Some(length)) = (parse_hex_usize(off_str), parse_hex_usize(len_str))
        else {
            return b"E00".to_vec();
        };

        let bytes = TARGET_XML.as_bytes();
        if offset >= bytes.len() {
            return b"l".to_vec();
        }
        let end = offset.saturating_add(length).min(bytes.len());
        let prefix = if end >= bytes.len() { b'l' } else { b'm' };
        let escaped = escape_binary(&bytes[offset..end]);
        let mut out = Vec::with_capacity(1 + escaped.len());
        out.push(prefix);
        out.extend_from_slice(&escaped);
        out
    }

    // ---- Monitor commands (`qRcmd,<hex>`) ----

    fn cmd_monitor(&mut self, machine: &mut Machine, hex_cmd: &str) -> Vec<u8> {
        let Some(cmd_bytes) = decode_hex(hex_cmd.as_bytes()) else {
            return b"E01".to_vec();
        };
        let cmd = String::from_utf8_lossy(&cmd_bytes);
        let trimmed = cmd.trim();
        let output = match trimmed {
            "reset" => {
                machine.reset();
                self.last_signal = SIGTRAP;
                format!("Machine reset (PC=0x{:08X})\n", machine.cpu.pc)
            }
            "info" => self.format_monitor_info(machine),
            "regs" => self.format_monitor_regs(machine),
            "help" | "" => {
                "SH7305 GDB monitor commands:\n  info  - CPU frequency, cycles, PC, SR, LCD status\n  regs  - Dump CPU and banked registers\n  reset - Reset the emulated machine\n  help  - Show this help\n"
                    .to_string()
            }
            other => format!(
                "Unknown monitor command '{other}'. Available: info, regs, reset, help\n"
            ),
        };
        encode_hex(output.as_bytes())
    }

    fn format_monitor_info(&self, machine: &Machine) -> String {
        let mut fb = [0u8; LCD_HEIGHT * LCD_VISIBLE_COLS];
        machine.copy_framebuffer(&mut fb);
        let lit_pixels: u32 = fb.iter().map(|b| b.count_ones()).sum();
        let cpu_mhz = machine.cpu_hz() as f64 / 1_000_000.0;
        let pphi_mhz = machine.bus.cpg.pphi_hz() as f64 / 1_000_000.0;
        let rom_mode = if !machine.rom_loaded {
            "none"
        } else if machine.using_test_rom {
            "test-rom"
        } else {
            "loaded-rom"
        };
        format!(
            concat!(
                "SH7305 Emulator Status\n",
                "  ROM:         {rom}\n",
                "  CPU Clock:   {cpu_hz} Hz ({cpu_mhz:.2} MHz, Pphi={pphi_mhz:.2} MHz)\n",
                "  Cycles:      {cycles}\n",
                "  PC:          0x{pc:08X}  SR: 0x{sr:08X}  PR: 0x{pr:08X}\n",
                "  State:       sleeping={sleeping} halted={halted}\n",
                "  LCD:         on={lcd_on} backlight={backlight} lit_pixels={lit}/8192\n",
                "  Debug:       breakpoints={bps} watchpoints={wps}\n",
            ),
            rom = rom_mode,
            cpu_hz = machine.cpu_hz(),
            cpu_mhz = cpu_mhz,
            pphi_mhz = pphi_mhz,
            cycles = machine.cpu.cycles,
            pc = machine.cpu.pc,
            sr = machine.cpu.sr,
            pr = machine.cpu.pr,
            sleeping = machine.cpu.sleeping,
            halted = machine.cpu.halted,
            lcd_on = machine.bus.lcd.is_on(),
            backlight = machine.is_backlight_on(),
            lit = lit_pixels,
            bps = machine.debug.breakpoints.len(),
            wps = machine.bus.watchpoints.len(),
        )
    }

    fn format_monitor_regs(&self, machine: &Machine) -> String {
        let c = &machine.cpu;
        let mut out = String::with_capacity(512);
        let _ = writeln!(
            out,
            "PC={:08X}  PR={:08X}  SR={:08X}  GBR={:08X}  VBR={:08X}",
            c.pc, c.pr, c.sr, c.gbr, c.vbr
        );
        let _ = writeln!(
            out,
            "MACH={:08X} MACL={:08X} SSR={:08X} SPC={:08X}",
            c.mach, c.macl, c.ssr, c.spc
        );
        for row in 0..4 {
            let i = row * 4;
            let _ = writeln!(
                out,
                "R{:02}={:08X}  R{:02}={:08X}  R{:02}={:08X}  R{:02}={:08X}",
                i,
                c.r[i],
                i + 1,
                c.r[i + 1],
                i + 2,
                c.r[i + 2],
                i + 3,
                c.r[i + 3],
            );
        }
        let _ = writeln!(
            out,
            "BANK0..3={:08X} {:08X} {:08X} {:08X}  BANK4..7={:08X} {:08X} {:08X} {:08X}",
            c.r_bank[0],
            c.r_bank[1],
            c.r_bank[2],
            c.r_bank[3],
            c.r_bank[4],
            c.r_bank[5],
            c.r_bank[6],
            c.r_bank[7],
        );
        out
    }
}

// ---- Low-level RSP TCP framing & interrupt polling ----

enum Incoming {
    Packet(Vec<u8>),
    Interrupt,
    Eof,
}

enum PollInterrupt {
    None,
    Break,
    Eof,
}

struct RspConnection {
    stream: TcpStream,
    buf: VecDeque<u8>,
}

impl RspConnection {
    fn new(stream: TcpStream) -> Self {
        Self {
            stream,
            buf: VecDeque::with_capacity(512),
        }
    }

    fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        self.stream.set_nonblocking(nonblocking)
    }

    fn read_byte(&mut self) -> io::Result<Option<u8>> {
        if let Some(b) = self.buf.pop_front() {
            return Ok(Some(b));
        }
        let mut tmp = [0u8; 4096];
        loop {
            match self.stream.read(&mut tmp) {
                Ok(0) => return Ok(None),
                Ok(n) => {
                    self.buf.extend(&tmp[1..n]);
                    return Ok(Some(tmp[0]));
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
    }

    /// Non-blocking poll for Ctrl-C (`0x03`) while the target is executing.
    fn poll_interrupt(&mut self) -> io::Result<PollInterrupt> {
        if self.buf.front() == Some(&0x03) {
            self.buf.pop_front();
            return Ok(PollInterrupt::Break);
        }

        let mut tmp = [0u8; 256];
        match self.stream.read(&mut tmp) {
            Ok(0) => Ok(PollInterrupt::Eof),
            Ok(n) => {
                if let Some(pos) = tmp[..n].iter().position(|&b| b == 0x03) {
                    for &b in &tmp[..pos] {
                        self.buf.push_back(b);
                    }
                    for &b in &tmp[pos + 1..n] {
                        self.buf.push_back(b);
                    }
                    Ok(PollInterrupt::Break)
                } else {
                    self.buf.extend(&tmp[..n]);
                    Ok(PollInterrupt::None)
                }
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::Interrupted => {
                Ok(PollInterrupt::None)
            }
            Err(e) => Err(e),
        }
    }

    /// Reads one checksum-verified `$packet#XX` frame (or `0x03` interrupt / EOF).
    fn read_packet(&mut self, no_ack: bool) -> io::Result<Incoming> {
        loop {
            // Scan until `$`, `0x03`, or EOF.
            loop {
                match self.read_byte()? {
                    None => return Ok(Incoming::Eof),
                    Some(0x03) => return Ok(Incoming::Interrupt),
                    Some(b'$') => break,
                    Some(_) => {} // ignore stray `+`, `-`, whitespace
                }
            }

            let mut payload = Vec::with_capacity(128);
            let mut restarted = false;
            loop {
                match self.read_byte()? {
                    None => return Ok(Incoming::Eof),
                    Some(b'#') => break,
                    Some(b'$') => {
                        payload.clear();
                        restarted = true;
                        break;
                    }
                    Some(b) => payload.push(b),
                }
            }
            if restarted {
                // Collect payload starting immediately after the nested `$`.
                loop {
                    match self.read_byte()? {
                        None => return Ok(Incoming::Eof),
                        Some(b'#') => break,
                        Some(b'$') => payload.clear(),
                        Some(b) => payload.push(b),
                    }
                }
            }

            let Some(h1) = self.read_byte()? else {
                return Ok(Incoming::Eof);
            };
            let Some(h2) = self.read_byte()? else {
                return Ok(Incoming::Eof);
            };

            let valid = match (decode_hex_nibble(h1), decode_hex_nibble(h2)) {
                (Some(hi), Some(lo)) => ((hi << 4) | lo) == checksum(&payload),
                _ => false,
            };

            if valid {
                if !no_ack {
                    self.stream.write_all(b"+")?;
                    self.stream.flush()?;
                }
                return Ok(Incoming::Packet(payload));
            } else if !no_ack {
                self.stream.write_all(b"-")?;
                self.stream.flush()?;
            }
        }
    }

    /// Sends a framed RSP packet and waits for `+` (retrying on `-`) unless `no_ack` is enabled.
    fn send_packet(&mut self, payload: &[u8], no_ack: bool) -> io::Result<bool> {
        let framed = frame_packet(payload);
        for _ in 0..8 {
            self.stream.write_all(&framed)?;
            self.stream.flush()?;
            if no_ack {
                return Ok(true);
            }
            loop {
                match self.read_byte()? {
                    None => return Ok(false),
                    Some(b'+') => return Ok(true),
                    Some(b'-') => break, // retransmit
                    Some(b @ (b'$' | 0x03)) => {
                        self.buf.push_front(b);
                        return Ok(true);
                    }
                    Some(_) => {}
                }
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// Builds a minimal SH-4A ROM from big-endian 16-bit opcodes starting at `0xA000_0000`.
    fn machine_with_code(words: &[u16]) -> Machine {
        let mut rom = Vec::with_capacity(words.len() * 2);
        for &w in words {
            rom.extend_from_slice(&w.to_be_bytes());
        }
        let mut m = Machine::new();
        m.load_rom(&rom);
        m
    }

    #[test]
    fn rsp_checksum_framing_and_binary_escaping() {
        assert_eq!(checksum(b"OK"), 0x9A);
        assert_eq!(frame_packet(b"OK"), b"$OK#9a");
        assert_eq!(frame_packet(b""), b"$#00");
        assert_eq!(frame_packet(b"QStartNoAckMode"), b"$QStartNoAckMode#b0");

        let raw = [0x00, b'$', b'#', b'}', b'*', 0x41, 0xFF];
        let esc = escape_binary(&raw);
        assert!(!esc.contains(&b'$'));
        assert!(!esc.contains(&b'#'));
        assert!(!esc.contains(&b'*'));
        assert_eq!(unescape_binary(&esc).unwrap(), raw);
        // Trailing lone escape marker is malformed.
        assert!(unescape_binary(b"abc}").is_none());
    }

    #[test]
    fn register_g_g_upper_p_p_upper_round_trip() {
        let mut m = Machine::new();
        m.load_test_rom();
        let mut stub = GdbStub::new();

        // Populate distinct values across r0..r15, control regs, and banked regs.
        for (i, slot) in m.cpu.r.iter_mut().enumerate() {
            *slot = 0x1000_0000 + i as u32;
        }
        for (i, slot) in m.cpu.r_bank.iter_mut().enumerate() {
            *slot = 0xB000_0000 + i as u32;
        }
        m.cpu.pc = 0xA000_0040;
        m.cpu.pr = 0x8001_2344;
        m.cpu.gbr = 0x8800_1000;
        m.cpu.vbr = 0x8000_0400;
        m.cpu.mach = 0xDEAD_BEEF;
        m.cpu.macl = 0xCAFE_BABE;
        m.cpu.ssr = 0x4000_0010;
        m.cpu.spc = 0x8800_2004;

        // `g` returns 59 * 8 = 472 hex chars in big-endian order.
        let PacketAction::Reply(g_reply) = stub.handle_packet(&mut m, b"g") else {
            panic!("expected reply for g");
        };
        assert_eq!(g_reply.len(), NUM_REGS * 8);
        assert_eq!(&g_reply[0..8], b"10000000"); // r0
        assert_eq!(&g_reply[16 * 8..17 * 8], b"a0000040"); // pc
        assert_eq!(&g_reply[17 * 8..18 * 8], b"80012344"); // pr
        assert_eq!(&g_reply[20 * 8..21 * 8], b"deadbeef"); // mach
        assert_eq!(&g_reply[21 * 8..22 * 8], b"cafebabe"); // macl
        assert_eq!(&g_reply[23 * 8..24 * 8], b"00000000"); // fpul placeholder
        assert_eq!(&g_reply[41 * 8..42 * 8], b"40000010"); // ssr
        assert_eq!(&g_reply[42 * 8..43 * 8], b"88002004"); // spc
        // At reset SR has MD=1 & RB=1 (bank 1 active), so bank0=r_bank and bank1=r[0..8].
        assert_eq!(&g_reply[43 * 8..44 * 8], b"b0000000"); // r0_bank0
        assert_eq!(&g_reply[51 * 8..52 * 8], b"10000000"); // r0_bank1

        // `p` reads single register (PC = 0x10 = 16, MACH = 0x14 = 20).
        assert_eq!(
            stub.handle_packet(&mut m, b"p10"),
            PacketAction::Reply(b"a0000040".to_vec())
        );
        assert_eq!(
            stub.handle_packet(&mut m, b"p14"),
            PacketAction::Reply(b"deadbeef".to_vec())
        );

        // `P` writes single register (r3 = 0x12345678, pc = 0x88001234).
        assert_eq!(
            stub.handle_packet(&mut m, b"P3=12345678"),
            PacketAction::Reply(b"OK".to_vec())
        );
        assert_eq!(m.cpu.r[3], 0x1234_5678);
        assert_eq!(
            stub.handle_packet(&mut m, b"P10=88001234"),
            PacketAction::Reply(b"OK".to_vec())
        );
        assert_eq!(m.cpu.pc, 0x8800_1234);

        // `G` round-trips the full snapshot back into a fresh Machine.
        let mut m2 = Machine::new();
        m2.load_test_rom();
        let mut g_write = vec![b'G'];
        g_write.extend_from_slice(&g_reply);
        assert_eq!(
            stub.handle_packet(&mut m2, &g_write),
            PacketAction::Reply(b"OK".to_vec())
        );
        assert_eq!(m2.cpu.r, m.cpu.r_snapshot_after_g(&g_reply));
        assert_eq!(m2.cpu.pc, 0xA000_0040);
        assert_eq!(m2.cpu.pr, 0x8001_2344);
        assert_eq!(m2.cpu.mach, 0xDEAD_BEEF);
        assert_eq!(m2.cpu.macl, 0xCAFE_BABE);
        assert_eq!(m2.cpu.ssr, 0x4000_0010);
        assert_eq!(m2.cpu.spc, 0x8800_2004);
        assert_eq!(m2.cpu.r_bank[0], 0xB000_0000);
    }

    trait CpuTestExt {
        fn r_snapshot_after_g(&self, g_hex: &[u8]) -> [u32; 16];
    }

    impl CpuTestExt for crate::cpu::Cpu {
        fn r_snapshot_after_g(&self, g_hex: &[u8]) -> [u32; 16] {
            let mut out = [0u32; 16];
            for (i, slot) in out.iter_mut().enumerate() {
                let s = std::str::from_utf8(&g_hex[i * 8..(i + 1) * 8]).unwrap();
                *slot = u32::from_str_radix(s, 16).unwrap();
            }
            out
        }
    }

    #[test]
    fn memory_read_write_hex_and_binary() {
        let mut m = Machine::new();
        m.load_test_rom();
        let mut stub = GdbStub::new();

        // `M` hex write to RAM at 0x8800_0100.
        assert_eq!(
            stub.handle_packet(&mut m, b"M88000100,4:deadbeef"),
            PacketAction::Reply(b"OK".to_vec())
        );
        assert_eq!(
            stub.handle_packet(&mut m, b"m88000100,4"),
            PacketAction::Reply(b"deadbeef".to_vec())
        );

        // `X` zero-length probe succeeds.
        assert_eq!(
            stub.handle_packet(&mut m, b"X88000100,0:"),
            PacketAction::Reply(b"OK".to_vec())
        );

        // `X` binary write containing escaped special bytes `$`, `#`, `}`, `*`.
        let payload_bytes = [0x11, b'$', b'#', b'}', b'*', 0x99];
        let mut pkt = b"X88000200,6:".to_vec();
        pkt.extend_from_slice(&escape_binary(&payload_bytes));
        assert_eq!(
            stub.handle_packet(&mut m, &pkt),
            PacketAction::Reply(b"OK".to_vec())
        );
        assert_eq!(
            stub.handle_packet(&mut m, b"m88000200,6"),
            PacketAction::Reply(encode_hex(&payload_bytes))
        );

        // Writing to ROM (flash) is rejected cleanly by `poke8` -> E03.
        assert_eq!(
            stub.handle_packet(&mut m, b"Ma0000000,1:ff"),
            PacketAction::Reply(b"E03".to_vec())
        );
    }

    #[test]
    fn single_step_and_breakpoint_hit_on_continue() {
        // 0xA0000000: MOV #1, R0  (0xE001)
        // 0xA0000002: MOV #2, R1  (0xE102)
        // 0xA0000004: ADD R1, R0  (0x301C)
        // 0xA0000006: NOP         (0x0009)
        // 0xA0000008: BRA -2      (0xAFFE)
        // 0xA000000A: NOP         (0x0009)
        let mut m = machine_with_code(&[0xE001, 0xE102, 0x301C, 0x0009, 0xAFFE, 0x0009]);
        let mut stub = GdbStub::new();

        // Single-step `s` advances PC by 2 and executes MOV #1, R0.
        assert_eq!(
            stub.handle_packet(&mut m, b"s"),
            PacketAction::Reply(b"T05".to_vec())
        );
        assert_eq!(m.cpu.pc, 0xA000_0002);
        assert_eq!(m.cpu.r[0], 1);

        // Insert software breakpoint at 0xA0000006 (`Z0,a0000006,2`).
        assert_eq!(
            stub.handle_packet(&mut m, b"Z0,a0000006,2"),
            PacketAction::Reply(b"OK".to_vec())
        );

        // `c` yields Continue action; running stops right at 0xA0000006.
        assert_eq!(
            stub.handle_packet(&mut m, b"c"),
            PacketAction::Continue { addr: None }
        );
        let reply = stub.continue_with_interrupt(&mut m, None, Some(1000), || false);
        assert_eq!(reply, "T05");
        assert_eq!(m.cpu.pc, 0xA000_0006);
        assert_eq!(m.cpu.r[0], 3); // 1 + 2

        // Remove breakpoint (`z0,a0000006,2`) and verify it is cleared from Machine.
        assert_eq!(
            stub.handle_packet(&mut m, b"z0,a0000006,2"),
            PacketAction::Reply(b"OK".to_vec())
        );
        assert!(!m.debug.breakpoints.contains(&0xA000_0006));
    }

    #[test]
    fn watchpoint_write_read_and_access_hits() {
        // 0xA0000000: MOV.L @(disp, PC), R1 -> 0x8800_0400  (0xD103 -> literal @ 0xA0000010)
        // 0xA0000002: MOV #0x55, R0                         (0xE055)
        // 0xA0000004: MOV.L R0, @R1                         (0x2102) -> write watchpoint
        // 0xA0000006: MOV.L @R1, R2                         (0x6212) -> read watchpoint
        // 0xA0000008: NOP                                   (0x0009)
        // 0xA000000A: BRA -2                                (0xAFFE)
        // 0xA000000C: NOP                                   (0x0009)
        // 0xA000000E: NOP                                   (0x0009)
        // 0xA0000010: .long 0x8800_0400
        let mut m = machine_with_code(&[
            0xD103, 0xE055, 0x2102, 0x6212, 0x0009, 0xAFFE, 0x0009, 0x0009, 0x8800, 0x0400,
        ]);
        let mut stub = GdbStub::new();

        // Set write watchpoint (`Z2`) and read watchpoint (`Z3`) at 0x8800_0400.
        assert_eq!(
            stub.handle_packet(&mut m, b"Z2,88000400,4"),
            PacketAction::Reply(b"OK".to_vec())
        );
        assert_eq!(
            stub.handle_packet(&mut m, b"Z3,88000400,4"),
            PacketAction::Reply(b"OK".to_vec())
        );

        // First continue hits write watchpoint (`T05watch:88000400;`).
        let r1 = stub.continue_with_interrupt(&mut m, None, Some(1000), || false);
        assert_eq!(r1, "T05watch:88000400;");
        assert_eq!(m.cpu.pc, 0xA000_0006);

        // Next continue hits read watchpoint (`T05rwatch:88000400;`).
        let r2 = stub.continue_with_interrupt(&mut m, None, Some(1000), || false);
        assert_eq!(r2, "T05rwatch:88000400;");
        assert_eq!(m.cpu.r[2], 0x55);

        // Removing Z2 leaves Z3 active; removing Z3 clears watchpoints completely.
        assert_eq!(
            stub.handle_packet(&mut m, b"z2,88000400,4"),
            PacketAction::Reply(b"OK".to_vec())
        );
        assert_eq!(m.bus.watchpoints.len(), 1);
        assert!(m.bus.watchpoints[0].on_read && !m.bus.watchpoints[0].on_write);

        assert_eq!(
            stub.handle_packet(&mut m, b"z3,88000400,4"),
            PacketAction::Reply(b"OK".to_vec())
        );
        assert!(m.bus.watchpoints.is_empty());

        // Access watchpoint (`Z4`) reports `T05awatch:<addr>;`.
        m.reset();
        assert_eq!(
            stub.handle_packet(&mut m, b"Z4,88000400,4"),
            PacketAction::Reply(b"OK".to_vec())
        );
        let r3 = stub.continue_with_interrupt(&mut m, None, Some(1000), || false);
        assert_eq!(r3, "T05awatch:88000400;");
    }

    #[test]
    fn monitor_commands_and_target_xml() {
        let mut m = Machine::new();
        m.load_test_rom();
        let mut stub = GdbStub::new();

        // qSupported, qAttached, vCont?, qXfer:features:read:target.xml
        let PacketAction::Reply(sup) = stub.handle_packet(&mut m, b"qSupported:swbreak+") else {
            panic!("expected reply");
        };
        let sup_str = std::str::from_utf8(&sup).unwrap();
        assert!(sup_str.contains("QStartNoAckMode+"));
        assert!(sup_str.contains("qXfer:features:read+"));

        assert_eq!(
            stub.handle_packet(&mut m, b"qAttached"),
            PacketAction::Reply(b"1".to_vec())
        );
        assert_eq!(
            stub.handle_packet(&mut m, b"vCont?"),
            PacketAction::Reply(b"vCont;c;C;s;S".to_vec())
        );

        let PacketAction::Reply(xml_pkt) =
            stub.handle_packet(&mut m, b"qXfer:features:read:target.xml:0,1000")
        else {
            panic!("expected xml reply");
        };
        assert_eq!(xml_pkt[0], b'l');
        assert!(
            std::str::from_utf8(&xml_pkt[1..])
                .unwrap()
                .contains("<architecture>sh4</architecture>")
        );

        // `qRcmd` monitor commands: `info`, `regs`, `reset`.
        m.step_cycles(200);
        assert!(m.cpu.cycles > 0);

        let info_cmd = format!("qRcmd,{}", String::from_utf8(encode_hex(b"info")).unwrap());
        let PacketAction::Reply(info_hex) = stub.handle_packet(&mut m, info_cmd.as_bytes()) else {
            panic!("expected reply");
        };
        let info_text = String::from_utf8(decode_hex(&info_hex).unwrap()).unwrap();
        assert!(info_text.contains("CPU Clock:"));
        assert!(info_text.contains("LCD:"));

        let regs_cmd = format!("qRcmd,{}", String::from_utf8(encode_hex(b"regs")).unwrap());
        let PacketAction::Reply(regs_hex) = stub.handle_packet(&mut m, regs_cmd.as_bytes()) else {
            panic!("expected reply");
        };
        let regs_text = String::from_utf8(decode_hex(&regs_hex).unwrap()).unwrap();
        assert!(regs_text.contains("PC="));
        assert!(regs_text.contains("R00="));

        let reset_cmd = format!("qRcmd,{}", String::from_utf8(encode_hex(b"reset")).unwrap());
        let PacketAction::Reply(reset_hex) = stub.handle_packet(&mut m, reset_cmd.as_bytes())
        else {
            panic!("expected reply");
        };
        let reset_text = String::from_utf8(decode_hex(&reset_hex).unwrap()).unwrap();
        assert!(reset_text.contains("Machine reset"));
        assert_eq!(m.cpu.cycles, 0);
        assert_eq!(m.cpu.pc, 0xA000_0000);
    }

    #[test]
    fn tcp_loopback_ack_noack_and_ctrl_c_interrupt() {
        // Infinite tight loop: BRA -2; NOP
        let mut m = machine_with_code(&[0xAFFE, 0x0009]);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server_thread = thread::spawn(move || {
            let mut stub = GdbStub::new();
            stub.serve_listener(&mut m, &listener).unwrap()
        });

        let mut client = TcpStream::connect(addr).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();

        // Send `?` with bad checksum first -> expect `-` nack.
        client.write_all(b"$?#00").unwrap();
        let mut b = [0u8; 1];
        client.read_exact(&mut b).unwrap();
        assert_eq!(b[0], b'-');

        // Resend `?` with valid checksum -> expect `+$S05#b8`, then send `+`.
        client.write_all(&frame_packet(b"?")).unwrap();
        let mut resp = [0u8; 8];
        client.read_exact(&mut resp).unwrap();
        assert_eq!(&resp, b"+$S05#b8");
        client.write_all(b"+").unwrap();

        // Negotiate QStartNoAckMode -> expect `+$OK#9a`.
        client.write_all(&frame_packet(b"QStartNoAckMode")).unwrap();
        let mut ok_resp = [0u8; 7];
        client.read_exact(&mut ok_resp).unwrap();
        assert_eq!(&ok_resp, b"+$OK#9a");
        client.write_all(b"+").unwrap();

        // Continue (`vCont;c`) in no-ack mode, then interrupt with Ctrl-C (`0x03`) -> expect `$S02#b5`.
        client.write_all(&frame_packet(b"vCont;c")).unwrap();
        thread::sleep(Duration::from_millis(20));
        client.write_all(&[0x03]).unwrap();
        let mut int_resp = [0u8; 7];
        client.read_exact(&mut int_resp).unwrap();
        assert_eq!(&int_resp, b"$S02#b5");

        // Detach (`D`) -> expect `$OK#9a`.
        client.write_all(&frame_packet(b"D")).unwrap();
        let mut detach_resp = [0u8; 6];
        client.read_exact(&mut detach_resp).unwrap();
        assert_eq!(&detach_resp, b"$OK#9a");

        assert_eq!(server_thread.join().unwrap(), SessionOutcome::Detached);
    }
}
