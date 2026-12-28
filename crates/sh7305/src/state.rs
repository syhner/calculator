//! Versioned binary savestate serialization for instant browser resume.
//!
//! Captures full volatile machine state (CPU/DSP, RAM/on-chip RAMs, MMU/UTLB/ITLB,
//! CCN registers, LCD VRAM/registers, KEYSC config, TMU, ETMU, CMT, INTC, RTC,
//! BCD unit, CPG/WDT, GPIO, SCIF0, USB, PMU, SDHI, DMAC, and MMIO fallback state).
//! NOR Flash is persisted separately so savestates stay compact (~580 KiB).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::Machine;
use crate::bus::{FlashState, TlbEntry};
use crate::cpg::MAX_CPU_HZ;
use crate::cpu::{SR_RF_MASK, SR_VALID_MASK};
use crate::dsp::Dsp;
use crate::fls0;
use crate::hle::{
    FindHandle, HLE_G1A_FLASH_PHYS, HLE_HEAP_END, HLE_HEAP_START, HLE_MAX_FIND_HANDLES,
    HLE_MAX_G1A_BYTES, HLE_MAX_KEY_QUEUE, HLE_MAX_OPEN_FILE_BYTES, HLE_MAX_OPEN_FILES,
    HLE_MAX_TIMERS, HeapBlock, HleRuntime, HleTimer, HleWait, OpenFile, SavedCallbackFrame,
};
use crate::intc::{IMR_VALID_MASK, INTMSK00_VALID_MASK};
use crate::lcd::{LCD_HEIGHT, LCD_RAM_COLS};
use crate::rom_dumper::crc32_ieee;

const MAGIC: &[u8; 8] = b"SH7305ST";
const VERSION: u32 = 9;
const MAX_WDT_ACC: u64 = MAX_CPU_HZ * 8192;
const MAX_KEYSC_MANUAL_SCAN_REM: u32 = 512;
const MAX_FLASH_WRITE_BUFFER: usize = 32;
const MAX_HLE_NAME_BYTES: usize = 64;
const MAX_HLE_FIND_ENTRIES: usize = 512;
const MAX_HLE_EMPTY_FILES: usize = 256;
const MAX_HLE_HEAP_BLOCKS: usize = 4096;
const MAX_HLE_UNHANDLED_SYSCALLS: usize = 1024;

fn validate_header(r: &mut Reader<'_>) -> Result<(), &'static str> {
    if r.take(8)? != MAGIC {
        return Err("invalid savestate magic");
    }
    if r.u32()? != VERSION {
        return Err("unsupported savestate version");
    }
    Ok(())
}

fn validate_cpu_dsp(sr: u32, a0: i64, a1: i64) -> Result<(), &'static str> {
    if (sr & !(SR_VALID_MASK | SR_RF_MASK)) != 0 {
        return Err("invalid cpu sr");
    }
    if a0 != Dsp::sext40(a0) || a1 != Dsp::sext40(a1) {
        return Err("invalid dsp accumulator");
    }
    Ok(())
}

fn validate_tlb_entry(e: &TlbEntry) -> Result<(), &'static str> {
    if e.size > 3 || e.pr > 3 || (e.vpn & 0x3FF) != 0 || (e.ppn & !0x1FFF_FC00) != 0 {
        return Err("invalid tlb entry");
    }
    Ok(())
}

fn validate_lcd(
    reg_sel: u8,
    row: u8,
    col: u8,
    start_line: u8,
    contrast: u8,
) -> Result<(), &'static str> {
    if reg_sel >= 16
        || (row as usize) >= LCD_HEIGHT
        || (col as usize) >= LCD_RAM_COLS
        || (start_line as usize) >= LCD_HEIGHT
        || contrast >= 64
    {
        return Err("invalid lcd state");
    }
    Ok(())
}

fn validate_intc_masks(imr: &[u8; 13], intmsk00: u8) -> Result<(), &'static str> {
    for i in 0..13 {
        if (imr[i] & !IMR_VALID_MASK[i]) != 0 {
            return Err("invalid intc imr");
        }
    }
    if (intmsk00 & !INTMSK00_VALID_MASK) != 0 {
        return Err("invalid intc intmsk00");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn validate_rtc(
    r64cnt: u8,
    sub256: u8,
    sec: u8,
    min: u8,
    hour: u8,
    weekday: u8,
    day: u8,
    month: u8,
    year: u16,
    rcr3: u8,
    cycle_acc: u64,
) -> Result<(), &'static str> {
    if r64cnt > 127
        || r64cnt != (sub256 >> 1)
        || sec >= 60
        || min >= 60
        || hour >= 24
        || weekday >= 7
        || !(1..=31).contains(&day)
        || !(1..=12).contains(&month)
        || !(1900..=9999).contains(&year)
        || (rcr3 & !0x80) != 0
        || cycle_acc >= MAX_CPU_HZ
    {
        return Err("invalid rtc state");
    }
    Ok(())
}

fn validate_timer_accs(
    pphi_acc: u64,
    etmu_acc: u64,
    wdt_acc: u64,
    tmu_tstr: u8,
    tmu_accs: [u32; 3],
    etmu_tstrs: [u8; 6],
    cmt_accs: [u32; 6],
) -> Result<(), &'static str> {
    if pphi_acc >= MAX_CPU_HZ || etmu_acc >= MAX_CPU_HZ || wdt_acc >= MAX_WDT_ACC {
        return Err("invalid cycle accumulator");
    }
    if tmu_tstr > 0x07 || tmu_accs.iter().any(|&a| a >= 1024) {
        return Err("invalid tmu state");
    }
    if etmu_tstrs.iter().any(|&t| t > 1) {
        return Err("invalid etmu state");
    }
    if cmt_accs.iter().any(|&a| a >= 128) {
        return Err("invalid cmt state");
    }
    Ok(())
}

fn validate_bcd_carry(carry: i32) -> Result<(), &'static str> {
    if carry != 0 && carry != 1 {
        return Err("invalid bcd carry");
    }
    Ok(())
}

fn validate_hle_scalars(
    cursor_col: u8,
    cursor_row: u8,
    next_file_handle: i32,
    next_find_handle: i32,
    callback_sr_t: u32,
) -> Result<(), &'static str> {
    if cursor_col > 20 || cursor_row > 7 {
        return Err("invalid hle cursor position");
    }
    if next_file_handle < 1 || next_find_handle < 1 {
        return Err("invalid hle handle counter");
    }
    if callback_sr_t > 1 {
        return Err("invalid hle callback sr.t");
    }
    Ok(())
}

fn validate_hle_timer(timer: &HleTimer) -> Result<(), &'static str> {
    if timer.running && !timer.installed {
        return Err("invalid hle timer state");
    }
    if timer.installed && timer.period_ms == 0 {
        return Err("invalid hle timer period");
    }
    Ok(())
}

fn validate_hle_heap(blocks: &[HeapBlock]) -> Result<(), &'static str> {
    if blocks.is_empty() || blocks.len() > MAX_HLE_HEAP_BLOCKS {
        return Err("invalid hle heap block count");
    }
    let mut expected = HLE_HEAP_START;
    for b in blocks {
        if b.addr != expected || b.size < 8 || (b.addr & 7) != 0 || (b.size & 7) != 0 {
            return Err("invalid hle heap layout");
        }
        expected = b
            .addr
            .checked_add(b.size)
            .ok_or("invalid hle heap layout")?;
        if expected > HLE_HEAP_END {
            return Err("invalid hle heap layout");
        }
    }
    if expected != HLE_HEAP_END {
        return Err("invalid hle heap layout");
    }
    Ok(())
}

fn write_hle_string(w: &mut Writer, s: &str) {
    let bytes = s.as_bytes();
    w.u16(bytes.len() as u16);
    w.bytes(bytes);
}

fn read_hle_string(r: &mut Reader<'_>) -> Result<String, &'static str> {
    let len = r.u16()? as usize;
    if len == 0 || len > MAX_HLE_NAME_BYTES {
        return Err("invalid hle string length");
    }
    let bytes = r.take(len)?;
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|_| "invalid hle string utf8")
}

fn write_hle_runtime(w: &mut Writer, hle: &HleRuntime) {
    w.u32(hle.g1a_image.len() as u32);
    w.u32(crc32_ieee(&hle.g1a_image));

    match &hle.wait {
        HleWait::None => w.u8(0),
        HleWait::GetKey { out_ptr, return_pc } => {
            w.u8(1);
            w.u32(*out_ptr);
            w.u32(*return_pc);
        }
        HleWait::GetKeyWait {
            code1_ptr,
            code2_ptr,
            wait_type,
            deadline_cycle,
            return_pc,
        } => {
            w.u8(2);
            w.u32(*code1_ptr);
            w.u32(*code2_ptr);
            w.i32(*wait_type);
            match deadline_cycle {
                Some(d) => {
                    w.bool(true);
                    w.u64(*d);
                }
                None => {
                    w.bool(false);
                    w.u64(0);
                }
            }
            w.u32(*return_pc);
        }
        HleWait::Sleep {
            deadline_cycle,
            return_pc,
        } => {
            w.u8(3);
            w.u64(*deadline_cycle);
            w.u32(*return_pc);
        }
    }

    w.u8(hle.key_queue.len() as u8);
    for &(row, col) in &hle.key_queue {
        w.u8(row);
        w.u8(col);
    }
    w.bool(hle.shift_active);
    w.bool(hle.alpha_active);
    w.bool(hle.serial_open);
    w.u8(hle.cursor_col);
    w.u8(hle.cursor_row);
    match hle.quit_callback {
        Some(addr) => {
            w.bool(true);
            w.u32(addr);
        }
        None => {
            w.bool(false);
            w.u32(0);
        }
    }

    for t in &hle.timers {
        w.bool(t.installed);
        w.bool(t.running);
        w.u32(t.handler_pc);
        w.u32(t.period_ms);
        w.u64(t.next_fire_cycle);
    }

    match &hle.active_callback {
        Some(frame) => {
            w.bool(true);
            for &reg in &frame.regs {
                w.u32(reg);
            }
            w.u32(frame.pc);
            w.u32(frame.pr);
            w.u32(frame.gbr);
            w.u32(frame.mach);
            w.u32(frame.macl);
            w.u32(frame.sr_t);
            w.bool(frame.was_sleeping);
        }
        None => w.bool(false),
    }

    w.i32(hle.next_file_handle);
    w.u8(hle.open_files.len() as u8);
    for (&handle, f) in &hle.open_files {
        w.i32(handle);
        write_hle_string(w, &f.name);
        w.u32(f.data.len() as u32);
        w.bytes(&f.data);
        w.u32(f.pos as u32);
        w.bool(f.writable);
        w.bool(f.dirty);
    }

    w.i32(hle.next_find_handle);
    w.u8(hle.find_handles.len() as u8);
    for (&handle, fh) in &hle.find_handles {
        w.i32(handle);
        w.u16(fh.entries.len() as u16);
        for (name, size) in &fh.entries {
            write_hle_string(w, name);
            w.u32(*size as u32);
        }
        w.u16(fh.index as u16);
    }

    w.u16(hle.empty_files.len() as u16);
    for name in &hle.empty_files {
        write_hle_string(w, name);
    }

    w.u16(hle.heap.len() as u16);
    for b in &hle.heap {
        w.u32(b.addr);
        w.u32(b.size);
        w.bool(b.used);
    }

    w.u16(hle.unhandled_syscalls.len() as u16);
    for (&id, &count) in &hle.unhandled_syscalls {
        w.u32(id);
        w.u32(count);
    }
    w.u64(hle.syscall_count);
    w.bool(hle.exited);
}

fn read_hle_runtime(r: &mut Reader<'_>, flash: &[u8]) -> Result<HleRuntime, &'static str> {
    let g1a_len = r.u32()? as usize;
    let g1a_crc = r.u32()?;
    if !(0x200..=HLE_MAX_G1A_BYTES).contains(&g1a_len) {
        return Err("invalid hle g1a length");
    }
    let end = HLE_G1A_FLASH_PHYS
        .checked_add(g1a_len)
        .ok_or("invalid hle g1a length")?;
    if end > flash.len() {
        return Err("hle savestate does not match loaded .g1a");
    }
    let slice = &flash[HLE_G1A_FLASH_PHYS..end];
    if crc32_ieee(slice) != g1a_crc {
        return Err("hle savestate does not match loaded .g1a");
    }
    let metadata =
        fls0::parse_g1a_metadata(slice).ok_or("hle savestate does not match loaded .g1a")?;
    let g1a_image = slice.to_vec();

    let wait = match r.u8()? {
        0 => HleWait::None,
        1 => HleWait::GetKey {
            out_ptr: r.u32()?,
            return_pc: r.u32()?,
        },
        2 => {
            let code1_ptr = r.u32()?;
            let code2_ptr = r.u32()?;
            let wait_type = r.i32()?;
            let has_deadline = r.bool()?;
            let deadline_val = r.u64()?;
            let return_pc = r.u32()?;
            let deadline_cycle = if has_deadline {
                Some(deadline_val)
            } else {
                if deadline_val != 0 {
                    return Err("invalid hle option padding");
                }
                None
            };
            HleWait::GetKeyWait {
                code1_ptr,
                code2_ptr,
                wait_type,
                deadline_cycle,
                return_pc,
            }
        }
        3 => HleWait::Sleep {
            deadline_cycle: r.u64()?,
            return_pc: r.u32()?,
        },
        _ => return Err("invalid hle wait tag"),
    };

    let key_len = r.u8()? as usize;
    if key_len > HLE_MAX_KEY_QUEUE {
        return Err("invalid hle key queue length");
    }
    let mut key_queue = VecDeque::with_capacity(key_len);
    for _ in 0..key_len {
        let row = r.u8()?;
        let col = r.u8()?;
        if row >= 10 || col >= 7 {
            return Err("invalid hle queued key coordinate");
        }
        key_queue.push_back((row, col));
    }
    let shift_active = r.bool()?;
    let alpha_active = r.bool()?;
    let serial_open = r.bool()?;
    let cursor_col = r.u8()?;
    let cursor_row = r.u8()?;
    let has_quit_cb = r.bool()?;
    let quit_cb_addr = r.u32()?;
    let quit_callback = if has_quit_cb {
        if quit_cb_addr == 0 {
            return Err("invalid hle quit callback");
        }
        Some(quit_cb_addr)
    } else {
        if quit_cb_addr != 0 {
            return Err("invalid hle option padding");
        }
        None
    };

    let mut timers = [HleTimer::default(); HLE_MAX_TIMERS];
    for t in &mut timers {
        t.installed = r.bool()?;
        t.running = r.bool()?;
        t.handler_pc = r.u32()?;
        t.period_ms = r.u32()?;
        t.next_fire_cycle = r.u64()?;
        validate_hle_timer(t)?;
    }

    let active_callback = if r.bool()? {
        let mut regs = [0u32; 8];
        for reg in &mut regs {
            *reg = r.u32()?;
        }
        let pc = r.u32()?;
        let pr = r.u32()?;
        let gbr = r.u32()?;
        let mach = r.u32()?;
        let macl = r.u32()?;
        let sr_t = r.u32()?;
        let was_sleeping = r.bool()?;
        Some(SavedCallbackFrame {
            regs,
            pc,
            pr,
            gbr,
            mach,
            macl,
            sr_t,
            was_sleeping,
        })
    } else {
        None
    };

    let next_file_handle = r.i32()?;
    let open_files_len = r.u8()? as usize;
    if open_files_len > HLE_MAX_OPEN_FILES {
        return Err("invalid hle open files count");
    }
    let mut open_files = BTreeMap::new();
    let mut prev_file_handle: Option<i32> = None;
    for _ in 0..open_files_len {
        let handle = r.i32()?;
        if handle < 1 || handle >= next_file_handle {
            return Err("invalid hle file handle");
        }
        if prev_file_handle.is_some_and(|p| handle <= p) {
            return Err("unsorted or duplicate hle file handle");
        }
        prev_file_handle = Some(handle);
        let name = read_hle_string(r)?;
        let data_len = r.u32()? as usize;
        if data_len > HLE_MAX_OPEN_FILE_BYTES {
            return Err("invalid hle open file size");
        }
        let data = r.take(data_len)?.to_vec();
        let pos = r.u32()? as usize;
        if pos > data_len {
            return Err("invalid hle open file position");
        }
        let writable = r.bool()?;
        let dirty = r.bool()?;
        if open_files
            .insert(
                handle,
                OpenFile {
                    name,
                    data,
                    pos,
                    writable,
                    dirty,
                },
            )
            .is_some()
        {
            return Err("duplicate hle file handle");
        }
    }

    let next_find_handle = r.i32()?;
    let find_handles_len = r.u8()? as usize;
    if find_handles_len > HLE_MAX_FIND_HANDLES {
        return Err("invalid hle find handles count");
    }
    let mut find_handles = BTreeMap::new();
    let mut prev_find_handle: Option<i32> = None;
    for _ in 0..find_handles_len {
        let handle = r.i32()?;
        if handle < 1 || handle >= next_find_handle {
            return Err("invalid hle find handle");
        }
        if prev_find_handle.is_some_and(|p| handle <= p) {
            return Err("unsorted or duplicate hle find handle");
        }
        prev_find_handle = Some(handle);
        let entry_count = r.u16()? as usize;
        if entry_count > MAX_HLE_FIND_ENTRIES {
            return Err("invalid hle find entries count");
        }
        let mut entries = Vec::with_capacity(entry_count);
        for _ in 0..entry_count {
            let name = read_hle_string(r)?;
            let size = r.u32()? as usize;
            entries.push((name, size));
        }
        let index = r.u16()? as usize;
        if index > entry_count {
            return Err("invalid hle find index");
        }
        if find_handles
            .insert(handle, FindHandle { entries, index })
            .is_some()
        {
            return Err("duplicate hle find handle");
        }
    }

    validate_hle_scalars(
        cursor_col,
        cursor_row,
        next_file_handle,
        next_find_handle,
        active_callback.as_ref().map_or(0, |f| f.sr_t),
    )?;

    let empty_len = r.u16()? as usize;
    if empty_len > MAX_HLE_EMPTY_FILES {
        return Err("invalid hle empty files count");
    }
    let mut empty_files = BTreeSet::new();
    let mut prev_empty: Option<String> = None;
    for _ in 0..empty_len {
        let name = read_hle_string(r)?;
        if prev_empty.as_ref().is_some_and(|p| name <= *p) {
            return Err("unsorted or duplicate hle empty file");
        }
        prev_empty = Some(name.clone());
        empty_files.insert(name);
    }

    let heap_len = r.u16()? as usize;
    if heap_len == 0 || heap_len > MAX_HLE_HEAP_BLOCKS {
        return Err("invalid hle heap block count");
    }
    let mut heap = Vec::with_capacity(heap_len);
    for _ in 0..heap_len {
        heap.push(HeapBlock {
            addr: r.u32()?,
            size: r.u32()?,
            used: r.bool()?,
        });
    }
    validate_hle_heap(&heap)?;

    let unhandled_len = r.u16()? as usize;
    if unhandled_len > MAX_HLE_UNHANDLED_SYSCALLS {
        return Err("invalid hle unhandled syscalls count");
    }
    let mut unhandled_syscalls = BTreeMap::new();
    let mut prev_unhandled: Option<u32> = None;
    for _ in 0..unhandled_len {
        let id = r.u32()?;
        let count = r.u32()?;
        if prev_unhandled.is_some_and(|p| id <= p) {
            return Err("unsorted or duplicate hle unhandled syscall");
        }
        prev_unhandled = Some(id);
        unhandled_syscalls.insert(id, count);
    }
    let syscall_count = r.u64()?;
    let exited = r.bool()?;

    Ok(HleRuntime {
        g1a_image,
        metadata,
        wait,
        key_queue,
        shift_active,
        alpha_active,
        serial_open,
        cursor_col,
        cursor_row,
        quit_callback,
        timers,
        active_callback,
        open_files,
        next_file_handle,
        find_handles,
        next_find_handle,
        empty_files,
        heap,
        unhandled_syscalls,
        syscall_count,
        exited,
    })
}

fn write_flash_state(w: &mut Writer, state: &FlashState) {
    let write_entries = |w: &mut Writer, entries: &[(u32, u16, usize)]| {
        w.u8(entries.len() as u8);
        for &(addr, val, width) in entries {
            w.u32(addr);
            w.u16(val);
            w.u8(width as u8);
        }
    };
    match state {
        FlashState::ReadArray => w.u8(0),
        FlashState::Unlock1 => w.u8(1),
        FlashState::Unlock2 => w.u8(2),
        FlashState::Autoselect => w.u8(3),
        FlashState::CfiQuery => w.u8(4),
        FlashState::Program => w.u8(5),
        FlashState::ProgramError { status } => {
            w.u8(6);
            w.u16(*status);
        }
        FlashState::UnlockBypass => w.u8(7),
        FlashState::UnlockBypassProgram => w.u8(8),
        FlashState::UnlockBypassErase => w.u8(9),
        FlashState::UnlockBypassReset => w.u8(10),
        FlashState::WriteBufferCount { bypass } => {
            w.u8(11);
            w.bool(*bypass);
        }
        FlashState::WriteBufferData {
            bypass,
            remaining,
            entries,
        } => {
            w.u8(12);
            w.bool(*bypass);
            w.u8(*remaining as u8);
            write_entries(w, entries);
        }
        FlashState::WriteBufferConfirm { bypass, entries } => {
            w.u8(13);
            w.bool(*bypass);
            write_entries(w, entries);
        }
        FlashState::EraseSetup => w.u8(14),
        FlashState::EraseUnlock1 => w.u8(15),
        FlashState::EraseUnlock2 => w.u8(16),
    }
}

fn read_flash_state(r: &mut Reader<'_>) -> Result<FlashState, &'static str> {
    let read_entries = |r: &mut Reader<'_>| -> Result<Vec<(u32, u16, usize)>, &'static str> {
        let len = r.u8()? as usize;
        if len > MAX_FLASH_WRITE_BUFFER {
            return Err("invalid flash write buffer length");
        }
        let mut entries = Vec::with_capacity(len);
        for _ in 0..len {
            let addr = r.u32()?;
            let val = r.u16()?;
            let width = r.u8()? as usize;
            if width != 1 && width != 2 {
                return Err("invalid flash write width");
            }
            entries.push((addr, val, width));
        }
        Ok(entries)
    };
    match r.u8()? {
        0 => Ok(FlashState::ReadArray),
        1 => Ok(FlashState::Unlock1),
        2 => Ok(FlashState::Unlock2),
        3 => Ok(FlashState::Autoselect),
        4 => Ok(FlashState::CfiQuery),
        5 => Ok(FlashState::Program),
        6 => Ok(FlashState::ProgramError { status: r.u16()? }),
        7 => Ok(FlashState::UnlockBypass),
        8 => Ok(FlashState::UnlockBypassProgram),
        9 => Ok(FlashState::UnlockBypassErase),
        10 => Ok(FlashState::UnlockBypassReset),
        11 => Ok(FlashState::WriteBufferCount { bypass: r.bool()? }),
        12 => {
            let bypass = r.bool()?;
            let remaining = r.u8()? as usize;
            let entries = read_entries(r)?;
            if remaining == 0 || remaining + entries.len() > MAX_FLASH_WRITE_BUFFER {
                return Err("invalid flash write buffer remaining");
            }
            Ok(FlashState::WriteBufferData {
                bypass,
                remaining,
                entries,
            })
        }
        13 => {
            let bypass = r.bool()?;
            let entries = read_entries(r)?;
            Ok(FlashState::WriteBufferConfirm { bypass, entries })
        }
        14 => Ok(FlashState::EraseSetup),
        15 => Ok(FlashState::EraseUnlock1),
        16 => Ok(FlashState::EraseUnlock2),
        _ => Err("invalid flash state tag"),
    }
}

struct Writer(Vec<u8>);

impl Writer {
    fn new() -> Self {
        Self(Vec::with_capacity(600 * 1024))
    }
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn bool(&mut self, v: bool) {
        self.0.push(if v { 1 } else { 0 });
    }
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i32(&mut self, v: i32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn bytes(&mut self, data: &[u8]) {
        self.0.extend_from_slice(data);
    }
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], &'static str> {
        let end = self.pos.checked_add(n).ok_or("savestate overflow")?;
        if end > self.buf.len() {
            return Err("savestate truncated");
        }
        let slice = &self.buf[self.pos..end];
        self.pos = end;
        Ok(slice)
    }
    fn u8(&mut self) -> Result<u8, &'static str> {
        Ok(self.take(1)?[0])
    }
    fn bool(&mut self) -> Result<bool, &'static str> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err("invalid boolean byte"),
        }
    }
    fn u16(&mut self) -> Result<u16, &'static str> {
        let b: [u8; 2] = self.take(2)?.try_into().unwrap();
        Ok(u16::from_le_bytes(b))
    }
    fn u32(&mut self) -> Result<u32, &'static str> {
        let b: [u8; 4] = self.take(4)?.try_into().unwrap();
        Ok(u32::from_le_bytes(b))
    }
    fn i32(&mut self) -> Result<i32, &'static str> {
        let b: [u8; 4] = self.take(4)?.try_into().unwrap();
        Ok(i32::from_le_bytes(b))
    }
    fn u64(&mut self) -> Result<u64, &'static str> {
        let b: [u8; 8] = self.take(8)?.try_into().unwrap();
        Ok(u64::from_le_bytes(b))
    }
}

impl Machine {
    /// Serializes full volatile emulator state into a compact versioned binary blob.
    pub fn export_state(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.bytes(MAGIC);
        w.u32(VERSION);
        w.u64(self.bus.pphi_acc);

        // CPU
        for &r in &self.cpu.r {
            w.u32(r);
        }
        for &rb in &self.cpu.r_bank {
            w.u32(rb);
        }
        w.u32(self.cpu.pc);
        w.u32(self.cpu.pr);
        w.u32(self.cpu.gbr);
        w.u32(self.cpu.vbr);
        w.u32(self.cpu.sgr);
        w.u32(self.cpu.dbr);
        w.u32(self.cpu.tbr);
        w.u32(self.cpu.mod_reg);
        w.u32(self.cpu.rs);
        w.u32(self.cpu.re);
        w.u32(self.cpu.ssr);
        w.u32(self.cpu.spc);
        w.u32(self.cpu.sr);
        w.u32(self.cpu.mach);
        w.u32(self.cpu.macl);
        w.u64(self.cpu.dsp.a0 as u64);
        w.u64(self.cpu.dsp.a1 as u64);
        w.u32(self.cpu.dsp.x0);
        w.u32(self.cpu.dsp.x1);
        w.u32(self.cpu.dsp.y0);
        w.u32(self.cpu.dsp.y1);
        w.u32(self.cpu.dsp.m0);
        w.u32(self.cpu.dsp.m1);
        w.u32(self.cpu.dsp.dsr);
        w.bool(self.cpu.sleeping);
        w.bool(self.cpu.halted);
        w.u64(self.cpu.cycles);
        w.bool(self.cpu.ll_active);
        w.u8((self.cpu.repeat_arm_delay & 0x7F)
            | if self.cpu.repeat_rc_clear_pending {
                0x80
            } else {
                0
            });
        match self.cpu.delayed_target {
            Some(t) => {
                w.bool(true);
                w.u32(t);
            }
            None => {
                w.bool(false);
                w.u32(0);
            }
        }
        match self.cpu.pending_rte_sr {
            Some(sr) => {
                w.bool(true);
                w.u32(sr);
            }
            None => {
                w.bool(false);
                w.u32(0);
            }
        }
        w.u32(self.cpu.branch_pc);

        // Volatile memories (flush dirty O-Cache copy-back lines into RAM view so savestate is 100% coherent)
        let mut ram_snapshot = self.bus.ram.clone();
        self.bus.ocache.writeback_all(|line_paddr, line| {
            if (0x0800_0000..0x0810_0000).contains(&line_paddr) {
                let off = ((line_paddr - 0x0800_0000) as usize) % ram_snapshot.len();
                if off + line.len() <= ram_snapshot.len() {
                    ram_snapshot[off..off + line.len()].copy_from_slice(line);
                }
            }
        });
        w.bytes(&ram_snapshot);
        w.bytes(&self.bus.xram);
        w.bytes(&self.bus.yram);
        w.bytes(&self.bus.ilram);
        w.bytes(&self.bus.rsram);
        w.bytes(&self.bus.sq);

        // CCN & MMU/UTLB
        w.u32(self.bus.pteh);
        w.u32(self.bus.ptel);
        w.u32(self.bus.ttb);
        w.u32(self.bus.tea);
        w.u32(self.bus.mmucr);
        w.u32(self.bus.ccr);
        w.u32(self.bus.tra);
        w.u32(self.bus.expevt);
        w.u32(self.bus.intevt);
        w.u32(self.bus.ptea);
        w.u32(self.bus.qacr0);
        w.u32(self.bus.qacr1);
        w.u32(self.bus.pascr);
        w.u32(self.bus.irmcr);
        w.bool(self.bus.privileged);
        for e in &self.bus.utlb {
            w.u32(e.vpn);
            w.u8(e.asid);
            w.bool(e.valid);
            w.bool(e.shared);
            w.u32(e.ppn);
            w.u8(e.size);
            w.bool(e.dirty);
            w.u8(e.pr);
            w.bool(e.c);
            w.bool(e.wt);
        }
        for e in &self.bus.itlb {
            w.u32(e.vpn);
            w.u8(e.asid);
            w.bool(e.valid);
            w.bool(e.shared);
            w.u32(e.ppn);
            w.u8(e.size);
            w.bool(e.dirty);
            w.u8(e.pr);
            w.bool(e.c);
            w.bool(e.wt);
        }

        // GPIO/PFC
        w.u32(self.bus.gpio.ctrl16.len() as u32);
        for (&k, &v) in &self.bus.gpio.ctrl16 {
            w.u32(k);
            w.u16(v);
        }
        w.u32(self.bus.gpio.out8.len() as u32);
        for (&k, &v) in &self.bus.gpio.out8 {
            w.u32(k);
            w.u8(v);
        }
        w.u32(self.bus.gpio.ext_in8.len() as u32);
        for (&k, &v) in &self.bus.gpio.ext_in8 {
            w.u32(k);
            w.u8(v);
        }

        // MMIO fallback map
        w.u32(self.bus.mmio_fallback.len() as u32);
        for (&k, &v) in &self.bus.mmio_fallback {
            w.u32(k);
            w.u32(v);
        }

        // LCD
        w.bytes(&self.bus.lcd.ram);
        w.u8(self.bus.lcd.reg_sel);
        w.u8(self.bus.lcd.row);
        w.u8(self.bus.lcd.col);
        w.u8(self.bus.lcd.counter_mode);
        w.bool(self.bus.lcd.display_on);
        w.u8(self.bus.lcd.start_line);
        w.bytes(&self.bus.lcd.regs);
        w.u8(0); // reserved
        w.u8(self.bus.lcd.contrast);

        // KEYSC (save control regs + pending forced scan timer; release live pressed keys on restore)
        for &r in &self.bus.keysc.regs {
            w.u16(r);
        }
        w.u32(self.bus.keysc.manual_scan_rem);

        // TMU
        w.u8(self.bus.tmu.tstr);
        for ch in &self.bus.tmu.channels {
            w.u32(ch.tcor);
            w.u32(ch.tcnt);
            w.u16(ch.tcr);
            w.u32(ch.prescale_acc);
        }

        // ETMU
        w.u64(self.bus.etmu.cycle_acc);
        for ch in &self.bus.etmu.channels {
            w.u8(ch.tstr);
            w.u32(ch.tcor);
            w.u32(ch.tcnt);
            w.u8(ch.tcr);
        }

        // CMT
        w.u16(self.bus.cmt.cmstr);
        for ch in &self.bus.cmt.channels {
            w.u16(ch.cmcsr);
            w.u32(ch.cmcnt);
            w.u32(ch.cmcor);
            w.u32(ch.prescale_acc);
        }

        // INTC
        w.u32(self.bus.intc.ipr.len() as u32);
        for (&k, &v) in &self.bus.intc.ipr {
            w.u32(k);
            w.u16(v);
        }
        w.bytes(&self.bus.intc.imr);
        w.u8(self.bus.intc.intreq00);
        w.u8(self.bus.intc.intmsk00);
        w.u32(self.bus.intc.ctrl.len() as u32);
        for (&k, &v) in &self.bus.intc.ctrl {
            w.u32(k);
            w.u32(v);
        }
        w.u32(self.bus.intc.pending.len() as u32);
        for (&k, &v) in &self.bus.intc.pending {
            w.u32(k);
            w.u8(v);
        }

        // RTC
        w.u8(self.bus.rtc.r64cnt);
        w.u8(self.bus.rtc.sub256);
        w.u8(self.bus.rtc.sec);
        w.u8(self.bus.rtc.min);
        w.u8(self.bus.rtc.hour);
        w.u8(self.bus.rtc.weekday);
        w.u8(self.bus.rtc.day);
        w.u8(self.bus.rtc.month);
        w.u16(self.bus.rtc.year);
        w.u8(self.bus.rtc.alarm_sec);
        w.u8(self.bus.rtc.alarm_min);
        w.u8(self.bus.rtc.alarm_hour);
        w.u8(self.bus.rtc.alarm_weekday);
        w.u8(self.bus.rtc.alarm_day);
        w.u8(self.bus.rtc.alarm_month);
        w.u16(self.bus.rtc.alarm_year);
        w.u8(self.bus.rtc.rcr1);
        w.u8(self.bus.rtc.rcr2);
        w.u8(self.bus.rtc.rcr3);
        w.u64(self.bus.rtc.cycle_acc);

        // BCD
        w.u16(self.bus.bcd.fascr);
        w.u32(self.bus.bcd.fassra);
        w.u32(self.bus.bcd.fassrb);
        w.u32(self.bus.bcd.fasdr);
        w.i32(self.bus.bcd.carry);

        // CPG & WDT
        w.u32(self.bus.cpg.frqcr);
        w.u32(self.bus.cpg.pllcr);
        w.u32(self.bus.cpg.fllfrq);
        w.u32(self.bus.cpg.stbcr);
        w.u32(self.bus.cpg.mstpcr0);
        w.u32(self.bus.cpg.mstpcr2);
        w.u32(self.bus.cpg.extra.len() as u32);
        for (&k, &v) in &self.bus.cpg.extra {
            w.u32(k);
            w.u32(v);
        }
        w.u8(self.bus.wdt_cnt);
        w.u8(self.bus.wdt_csr);
        w.u64(self.bus.wdt_acc);

        // SCIF0
        w.u16(self.bus.scif.scsmr);
        w.u8(self.bus.scif.scbrr);
        w.u16(self.bus.scif.scscr);
        w.u16(self.bus.scif.scfsr);
        w.u16(self.bus.scif.scfcr);
        w.u16(self.bus.scif.scsptr);
        w.u16(self.bus.scif.sclsr);
        w.u8(self.bus.scif.tx_fifo.len() as u8);
        for &b in &self.bus.scif.tx_fifo {
            w.u8(b);
        }
        w.u8(self.bus.scif.rx_fifo.len() as u8);
        for &b in &self.bus.scif.rx_fifo {
            w.u8(b);
        }

        // USB 2.0 Function Controller
        for &reg in &self.bus.usb.regs {
            w.u16(reg);
        }
        w.bool(self.bus.usb.vbus_connected);

        // PMU, SDHI, DMAC TE-read tracking, and NOR flash command FSM
        w.u16(self.bus.pmu_ctrl0);
        w.u16(self.bus.pmu_ctrl4);
        w.u8(self.bus.pmu_ctrl6);
        w.u8(self.bus.pmu_mode);
        for &reg in &self.bus.sdhi_regs {
            w.u16(reg);
        }
        w.u8(self.bus.dmac_te_read);
        write_flash_state(&mut w, &self.bus.flash_state);

        // Optional clean-room HLE Casio OS runtime state (v7+) or OS ROM CRC32 (v9+)
        match self.hle.as_ref() {
            Some(hle) => {
                w.bool(true);
                write_hle_runtime(&mut w, hle);
            }
            None => {
                w.bool(false);
                w.u32(self.bus.os_rom_crc());
            }
        }

        w.0
    }

    /// Restores full volatile emulator state from a blob created by `export_state`.
    /// On error, the existing machine state is left untouched.
    pub fn import_state(&mut self, data: &[u8]) -> Result<(), &'static str> {
        let mut r = Reader::new(data);
        validate_header(&mut r)?;

        let mut next = self.clone();
        next.bus.pphi_acc = r.u64()?;
        next.bus.pending_periph_cycles = 0;
        next.bus.periph_sync_needed = false;

        // CPU
        for reg in &mut next.cpu.r {
            *reg = r.u32()?;
        }
        for reg in &mut next.cpu.r_bank {
            *reg = r.u32()?;
        }
        next.cpu.pc = r.u32()?;
        next.cpu.pr = r.u32()?;
        next.cpu.gbr = r.u32()?;
        next.cpu.vbr = r.u32()?;
        next.cpu.sgr = r.u32()?;
        next.cpu.dbr = r.u32()?;
        next.cpu.tbr = r.u32()?;
        next.cpu.mod_reg = r.u32()?;
        next.cpu.rs = r.u32()?;
        next.cpu.re = r.u32()?;
        next.cpu.ssr = r.u32()?;
        next.cpu.spc = r.u32()?;
        next.cpu.sr = r.u32()?;
        next.cpu.mach = r.u32()?;
        next.cpu.macl = r.u32()?;
        next.cpu.dsp.a0 = r.u64()? as i64;
        next.cpu.dsp.a1 = r.u64()? as i64;
        validate_cpu_dsp(next.cpu.sr, next.cpu.dsp.a0, next.cpu.dsp.a1)?;
        next.cpu.dsp.x0 = r.u32()?;
        next.cpu.dsp.x1 = r.u32()?;
        next.cpu.dsp.y0 = r.u32()?;
        next.cpu.dsp.y1 = r.u32()?;
        next.cpu.dsp.m0 = r.u32()?;
        next.cpu.dsp.m1 = r.u32()?;
        next.cpu.dsp.dsr = r.u32()?;
        next.cpu.sleeping = r.bool()?;
        next.cpu.halted = r.bool()?;
        next.cpu.cycles = r.u64()?;
        next.cpu.ll_active = r.bool()?;
        let repeat_meta = r.u8()?;
        let repeat_arm_delay = repeat_meta & 0x7F;
        if repeat_arm_delay > 3 {
            return Err("invalid cpu repeat arm delay");
        }
        next.cpu.repeat_arm_delay = repeat_arm_delay;
        next.cpu.repeat_rc_clear_pending = (repeat_meta & 0x80) != 0;
        let has_delay = r.bool()?;
        let delay_val = r.u32()?;
        if !has_delay && delay_val != 0 {
            return Err("invalid option padding");
        }
        next.cpu.delayed_target = if has_delay { Some(delay_val) } else { None };
        let has_rte_sr = r.bool()?;
        let rte_sr_val = r.u32()?;
        if !has_rte_sr && rte_sr_val != 0 {
            return Err("invalid option padding");
        }
        next.cpu.pending_rte_sr = if has_rte_sr { Some(rte_sr_val) } else { None };
        next.cpu.branch_pc = r.u32()?;
        next.cpu.last_illegal = None;

        // Volatile memories
        let ram_len = next.bus.ram.len();
        next.bus.ram.copy_from_slice(r.take(ram_len)?);
        let xram_len = next.bus.xram.len();
        next.bus.xram.copy_from_slice(r.take(xram_len)?);
        let yram_len = next.bus.yram.len();
        next.bus.yram.copy_from_slice(r.take(yram_len)?);
        let ilram_len = next.bus.ilram.len();
        next.bus.ilram.copy_from_slice(r.take(ilram_len)?);
        let rsram_len = next.bus.rsram.len();
        next.bus.rsram.copy_from_slice(r.take(rsram_len)?);
        next.bus.sq.copy_from_slice(r.take(64)?);

        // CCN & MMU/UTLB
        next.bus.pteh = r.u32()?;
        next.bus.ptel = r.u32()?;
        next.bus.ttb = r.u32()?;
        next.bus.tea = r.u32()?;
        next.bus.mmucr = r.u32()?;
        next.bus.ccr = r.u32()?;
        next.bus.tra = r.u32()?;
        next.bus.expevt = r.u32()?;
        next.bus.intevt = r.u32()?;
        next.bus.ptea = r.u32()?;
        next.bus.qacr0 = r.u32()?;
        next.bus.qacr1 = r.u32()?;
        next.bus.pascr = r.u32()?;
        next.bus.irmcr = r.u32()?;
        next.bus.privileged = r.bool()?;
        for e in &mut next.bus.utlb {
            e.vpn = r.u32()?;
            e.asid = r.u8()?;
            e.valid = r.bool()?;
            e.shared = r.bool()?;
            e.ppn = r.u32()?;
            e.size = r.u8()?;
            e.dirty = r.bool()?;
            e.pr = r.u8()?;
            e.c = r.bool()?;
            e.wt = r.bool()?;
            validate_tlb_entry(e)?;
        }
        for e in &mut next.bus.itlb {
            e.vpn = r.u32()?;
            e.asid = r.u8()?;
            e.valid = r.bool()?;
            e.shared = r.bool()?;
            e.ppn = r.u32()?;
            e.size = r.u8()?;
            e.dirty = r.bool()?;
            e.pr = r.u8()?;
            e.c = r.bool()?;
            e.wt = r.bool()?;
            validate_tlb_entry(e)?;
        }

        // GPIO/PFC
        let ctrl_len = r.u32()? as usize;
        if ctrl_len > 1024 {
            return Err("invalid gpio ctrl length");
        }
        let mut g_ctrl = BTreeMap::new();
        let mut prev_k: Option<u32> = None;
        for _ in 0..ctrl_len {
            let k = r.u32()?;
            let v = r.u16()?;
            if prev_k.is_some_and(|p| k <= p) {
                return Err("unsorted or duplicate map key");
            }
            prev_k = Some(k);
            g_ctrl.insert(k, v);
        }
        next.bus.gpio.ctrl16 = g_ctrl;
        let out_len = r.u32()? as usize;
        if out_len > 1024 {
            return Err("invalid gpio out length");
        }
        let mut g_out = BTreeMap::new();
        prev_k = None;
        for _ in 0..out_len {
            let k = r.u32()?;
            let v = r.u8()?;
            if prev_k.is_some_and(|p| k <= p) {
                return Err("unsorted or duplicate map key");
            }
            prev_k = Some(k);
            g_out.insert(k, v);
        }
        next.bus.gpio.out8 = g_out;
        let ext_len = r.u32()? as usize;
        if ext_len > 1024 {
            return Err("invalid gpio ext length");
        }
        let mut g_ext = BTreeMap::new();
        prev_k = None;
        for _ in 0..ext_len {
            let k = r.u32()?;
            let v = r.u8()?;
            if prev_k.is_some_and(|p| k <= p) {
                return Err("unsorted or duplicate map key");
            }
            prev_k = Some(k);
            g_ext.insert(k, v);
        }
        next.bus.gpio.ext_in8 = g_ext;

        // MMIO fallback
        let mmio_len = r.u32()? as usize;
        if mmio_len > 65_536 {
            return Err("invalid mmio map length");
        }
        let mut mmio = BTreeMap::new();
        prev_k = None;
        for _ in 0..mmio_len {
            let k = r.u32()?;
            let v = r.u32()?;
            if prev_k.is_some_and(|p| k <= p) {
                return Err("unsorted or duplicate map key");
            }
            prev_k = Some(k);
            mmio.insert(k, v);
        }
        next.bus.mmio_fallback = mmio;

        // LCD
        let lcd_ram_len = next.bus.lcd.ram.len();
        next.bus.lcd.ram.copy_from_slice(r.take(lcd_ram_len)?);
        next.bus.lcd.reg_sel = r.u8()?;
        next.bus.lcd.row = r.u8()?;
        next.bus.lcd.col = r.u8()?;
        next.bus.lcd.counter_mode = r.u8()?;
        next.bus.lcd.display_on = r.bool()?;
        next.bus.lcd.start_line = r.u8()?;
        next.bus.lcd.regs.copy_from_slice(r.take(16)?);
        if r.u8()? != 0 {
            return Err("invalid lcd reserved byte");
        }
        next.bus.lcd.contrast = r.u8()?;
        validate_lcd(
            next.bus.lcd.reg_sel,
            next.bus.lcd.row,
            next.bus.lcd.col,
            next.bus.lcd.start_line,
            next.bus.lcd.contrast,
        )?;
        next.bus.lcd.dirty = true;

        // KEYSC (release any previously pressed keys so nothing sticks)
        next.bus.keysc.data.fill(0);
        next.bus.keysc.irq_pending = false;
        next.bus.keysc.scan_acc = 0;
        for reg in &mut next.bus.keysc.regs {
            *reg = r.u16()?;
        }
        let manual_scan_rem = r.u32()?;
        if manual_scan_rem > MAX_KEYSC_MANUAL_SCAN_REM {
            return Err("invalid keysc manual scan timer");
        }
        next.bus.keysc.manual_scan_rem = manual_scan_rem;
        next.bus.keysc.update_irq();

        // TMU
        next.bus.tmu.tstr = r.u8()?;
        for ch in &mut next.bus.tmu.channels {
            ch.tcor = r.u32()?;
            ch.tcnt = r.u32()?;
            ch.tcr = r.u16()?;
            ch.prescale_acc = r.u32()?;
        }

        // ETMU
        next.bus.etmu.cycle_acc = r.u64()?;
        for ch in &mut next.bus.etmu.channels {
            ch.tstr = r.u8()?;
            ch.tcor = r.u32()?;
            ch.tcnt = r.u32()?;
            ch.tcr = r.u8()?;
        }

        // CMT
        next.bus.cmt.cmstr = r.u16()?;
        for ch in &mut next.bus.cmt.channels {
            ch.cmcsr = r.u16()?;
            ch.cmcnt = r.u32()?;
            ch.cmcor = r.u32()?;
            ch.prescale_acc = r.u32()?;
        }

        // INTC
        let ipr_len = r.u32()? as usize;
        if ipr_len > 1024 {
            return Err("invalid intc ipr length");
        }
        let mut ipr = BTreeMap::new();
        prev_k = None;
        for _ in 0..ipr_len {
            let k = r.u32()?;
            let v = r.u16()?;
            if prev_k.is_some_and(|p| k <= p) {
                return Err("unsorted or duplicate map key");
            }
            prev_k = Some(k);
            ipr.insert(k, v);
        }
        next.bus.intc.ipr = ipr;
        next.bus.intc.imr.copy_from_slice(r.take(13)?);
        next.bus.intc.intreq00 = r.u8()?;
        next.bus.intc.intmsk00 = r.u8()?;
        validate_intc_masks(&next.bus.intc.imr, next.bus.intc.intmsk00)?;
        let ctrl_len = r.u32()? as usize;
        if ctrl_len > 1024 {
            return Err("invalid intc ctrl length");
        }
        let mut ctrl = BTreeMap::new();
        prev_k = None;
        for _ in 0..ctrl_len {
            let k = r.u32()?;
            let v = r.u32()?;
            if prev_k.is_some_and(|p| k <= p) {
                return Err("unsorted or duplicate map key");
            }
            prev_k = Some(k);
            ctrl.insert(k, v);
        }
        next.bus.intc.ctrl = ctrl;
        let pend_len = r.u32()? as usize;
        if pend_len > 1024 {
            return Err("invalid intc pending length");
        }
        let mut pending = BTreeMap::new();
        prev_k = None;
        for _ in 0..pend_len {
            let k = r.u32()?;
            let v = r.u8()?;
            if prev_k.is_some_and(|p| k <= p) {
                return Err("unsorted or duplicate map key");
            }
            prev_k = Some(k);
            pending.insert(k, v);
        }
        next.bus.intc.pending = pending;

        // RTC
        next.bus.rtc.r64cnt = r.u8()?;
        next.bus.rtc.sub256 = r.u8()?;
        next.bus.rtc.sec = r.u8()?;
        next.bus.rtc.min = r.u8()?;
        next.bus.rtc.hour = r.u8()?;
        next.bus.rtc.weekday = r.u8()?;
        next.bus.rtc.day = r.u8()?;
        next.bus.rtc.month = r.u8()?;
        next.bus.rtc.year = r.u16()?;
        next.bus.rtc.alarm_sec = r.u8()?;
        next.bus.rtc.alarm_min = r.u8()?;
        next.bus.rtc.alarm_hour = r.u8()?;
        next.bus.rtc.alarm_weekday = r.u8()?;
        next.bus.rtc.alarm_day = r.u8()?;
        next.bus.rtc.alarm_month = r.u8()?;
        next.bus.rtc.alarm_year = r.u16()?;
        next.bus.rtc.rcr1 = r.u8()?;
        next.bus.rtc.rcr2 = r.u8()?;
        next.bus.rtc.rcr3 = r.u8()?;
        next.bus.rtc.cycle_acc = r.u64()?;
        validate_rtc(
            next.bus.rtc.r64cnt,
            next.bus.rtc.sub256,
            next.bus.rtc.sec,
            next.bus.rtc.min,
            next.bus.rtc.hour,
            next.bus.rtc.weekday,
            next.bus.rtc.day,
            next.bus.rtc.month,
            next.bus.rtc.year,
            next.bus.rtc.rcr3,
            next.bus.rtc.cycle_acc,
        )?;

        // BCD
        next.bus.bcd.fascr = r.u16()?;
        next.bus.bcd.fassra = r.u32()?;
        next.bus.bcd.fassrb = r.u32()?;
        next.bus.bcd.fasdr = r.u32()?;
        next.bus.bcd.carry = r.i32()?;
        validate_bcd_carry(next.bus.bcd.carry)?;

        // CPG & WDT
        next.bus.cpg.frqcr = r.u32()?;
        next.bus.cpg.pllcr = r.u32()?;
        next.bus.cpg.fllfrq = r.u32()?;
        next.bus.cpg.stbcr = r.u32()?;
        next.bus.cpg.mstpcr0 = r.u32()?;
        next.bus.cpg.mstpcr2 = r.u32()?;
        let cpg_extra_len = r.u32()? as usize;
        if cpg_extra_len > 1024 {
            return Err("invalid cpg map length");
        }
        let mut cpg_extra = BTreeMap::new();
        prev_k = None;
        for _ in 0..cpg_extra_len {
            let k = r.u32()?;
            let v = r.u32()?;
            if prev_k.is_some_and(|p| k <= p) {
                return Err("unsorted or duplicate map key");
            }
            prev_k = Some(k);
            cpg_extra.insert(k, v);
        }
        next.bus.cpg.extra = cpg_extra;
        next.bus.wdt_cnt = r.u8()?;
        next.bus.wdt_csr = r.u8()?;
        next.bus.wdt_acc = r.u64()?;
        validate_timer_accs(
            next.bus.pphi_acc,
            next.bus.etmu.cycle_acc,
            next.bus.wdt_acc,
            next.bus.tmu.tstr,
            [
                next.bus.tmu.channels[0].prescale_acc,
                next.bus.tmu.channels[1].prescale_acc,
                next.bus.tmu.channels[2].prescale_acc,
            ],
            [
                next.bus.etmu.channels[0].tstr,
                next.bus.etmu.channels[1].tstr,
                next.bus.etmu.channels[2].tstr,
                next.bus.etmu.channels[3].tstr,
                next.bus.etmu.channels[4].tstr,
                next.bus.etmu.channels[5].tstr,
            ],
            [
                next.bus.cmt.channels[0].prescale_acc,
                next.bus.cmt.channels[1].prescale_acc,
                next.bus.cmt.channels[2].prescale_acc,
                next.bus.cmt.channels[3].prescale_acc,
                next.bus.cmt.channels[4].prescale_acc,
                next.bus.cmt.channels[5].prescale_acc,
            ],
        )?;

        // SCIF0
        next.bus.scif.scsmr = r.u16()?;
        next.bus.scif.scbrr = r.u8()?;
        next.bus.scif.scscr = r.u16()?;
        next.bus.scif.scfsr = r.u16()?;
        next.bus.scif.scfcr = r.u16()?;
        next.bus.scif.scsptr = r.u16()?;
        next.bus.scif.sclsr = r.u16()?;
        let tx_len = r.u8()? as usize;
        if tx_len > 16 {
            return Err("invalid scif tx fifo length");
        }
        next.bus.scif.tx_fifo.clear();
        for _ in 0..tx_len {
            next.bus.scif.tx_fifo.push_back(r.u8()?);
        }
        let rx_len = r.u8()? as usize;
        if rx_len > 16 {
            return Err("invalid scif rx fifo length");
        }
        next.bus.scif.rx_fifo.clear();
        for _ in 0..rx_len {
            next.bus.scif.rx_fifo.push_back(r.u8()?);
        }

        // USB 2.0 Function Controller
        for reg in &mut next.bus.usb.regs {
            *reg = r.u16()?;
        }
        next.bus.usb.vbus_connected = r.bool()?;

        // PMU, SDHI, DMAC TE-read tracking, and NOR flash command FSM
        next.bus.pmu_ctrl0 = r.u16()?;
        next.bus.pmu_ctrl4 = r.u16()?;
        next.bus.pmu_ctrl6 = r.u8()?;
        next.bus.pmu_mode = r.u8()?;
        for reg in &mut next.bus.sdhi_regs {
            *reg = r.u16()?;
        }
        next.bus.dmac_te_read = r.u8()?;
        next.bus.flash_state = read_flash_state(&mut r)?;

        // Optional clean-room HLE Casio OS runtime state (v7+) or OS ROM CRC32 (v9+)
        if r.bool()? {
            next.hle = Some(read_hle_runtime(&mut r, &next.bus.flash)?);
            next.rom_loaded = true;
            next.using_test_rom = false;
        } else {
            let rom_crc = r.u32()?;
            if rom_crc != next.bus.os_rom_crc() {
                return Err("savestate does not match loaded ROM");
            }
            next.hle = None;
        }

        if r.pos != data.len() {
            return Err("trailing savestate bytes");
        }

        // Invalidate caches so restored RAM is coherent
        next.bus.ocache.invalidate_all();
        next.bus.icache.invalidate_all();

        *self = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn savestate_roundtrip_preserves_cpu_ram_and_lcd() {
        let mut m1 = Machine::new();
        m1.load_test_rom();
        m1.step_cycles(10_000);
        m1.bus.ram[0x1234] = 0x7A;
        m1.set_rtc_datetime(2026, 12, 21, 1, 19, 45, 30);

        let blob = m1.export_state();
        let mut fb1 = [0u8; 1024];
        m1.copy_framebuffer(&mut fb1);

        let mut m2 = Machine::new();
        m2.load_test_rom();
        m2.import_state(&blob).unwrap();

        let mut fb2 = [0u8; 1024];
        m2.copy_framebuffer(&mut fb2);
        assert_eq!(fb1, fb2);
        assert_eq!(m2.cpu.pc, m1.cpu.pc);
        assert_eq!(m2.cpu.r, m1.cpu.r);
        assert_eq!(m2.bus.ram[0x1234], 0x7A);
        assert_eq!(
            (m2.bus.rtc.year, m2.bus.rtc.month, m2.bus.rtc.day),
            (2026, 12, 21)
        );
        assert!(m2.import_state(b"bad").is_err());
    }

    #[test]
    fn savestate_v5_roundtrip_preserves_usb_pmu_sdhi_dmac_and_cpu_slot_state() {
        let mut m1 = Machine::new();
        m1.load_test_rom();
        m1.cpu.repeat_arm_delay = 2;
        m1.cpu.repeat_rc_clear_pending = true;
        m1.cpu.pending_rte_sr = Some(0x0000_00F0);
        m1.bus.usb.write16(0x00, 0x0411);
        m1.bus.usb.write16(0x30, 0x8000);
        m1.bus.usb.set_vbus(true);
        m1.bus.pmu_ctrl0 = 0x1234;
        m1.bus.pmu_ctrl4 = 0xC000;
        m1.bus.pmu_ctrl6 = 0x20;
        m1.bus.pmu_mode = 0x05;
        m1.bus.sdhi_regs[0x10] = 0x031D;
        m1.bus.dmac_te_read = 0x15;

        let blob = m1.export_state();

        let mut m2 = Machine::new();
        m2.load_test_rom();
        m2.import_state(&blob).unwrap();

        assert_eq!(m2.cpu.repeat_arm_delay, 2);
        assert!(m2.cpu.repeat_rc_clear_pending);
        assert_eq!(m2.cpu.pending_rte_sr, Some(0x0000_00F0));
        assert!(m2.bus.usb.vbus_connected);
        assert_eq!(m2.bus.usb.read16(0x00), 0x0411);
        assert_eq!(m2.bus.usb.read16(0x30), 0x8000);
        assert!(m2.bus.usb.is_irq_pending());
        assert_eq!(m2.bus.pmu_ctrl0, 0x1234);
        assert_eq!(m2.bus.pmu_ctrl4, 0xC000);
        assert_eq!(m2.bus.pmu_ctrl6, 0x20);
        assert_eq!(m2.bus.pmu_mode, 0x05);
        assert_eq!(m2.bus.sdhi_regs[0x10], 0x031D);
        assert_eq!(m2.bus.dmac_te_read, 0x15);
    }

    #[test]
    fn savestate_v6_preserves_mid_flash_command_and_keysc_manual_scan() {
        let mut m1 = Machine::new();
        m1.load_test_rom();
        // Start a NOR flash program unlock sequence (Unlock1) and a forced KEYSC scan
        m1.bus.write16(0xA000_0AAA, 0x00AA).unwrap();
        m1.bus.write16(0xA44B_000C, 0x8000).unwrap(); // KIUCNTREG.EN
        m1.bus.write16(0xA44B_0010, 0x0800).unwrap(); // KIUMODEREG forced scan

        let blob = m1.export_state();

        let mut m2 = Machine::new();
        m2.load_test_rom();
        m2.import_state(&blob).unwrap();

        // Complete the NOR flash program sequence on restored machine and verify it commits
        m2.bus.write16(0xA000_0554, 0x0055).unwrap();
        m2.bus.write16(0xA000_0AAA, 0x00A0).unwrap();
        m2.bus.write16(0xA028_0000, 0x1234).unwrap();
        assert_eq!(m2.bus.read16(0xA028_0000).unwrap(), 0x1234);

        // Forced KEYSC scan must complete after stepping 512 cycles (setting KIUINTREG bit 1)
        m2.bus.keysc.tick(512, 29_491_200);
        assert_eq!(m2.bus.read16(0xA44B_0014).unwrap() & 0x0002, 0x0002);
    }

    #[test]
    fn import_state_rejects_corrupted_fields_and_leaves_machine_untouched() {
        let mut src = Machine::new();
        src.load_test_rom();
        let valid_blob = src.export_state();

        let mut dst = Machine::new();
        dst.load_test_rom();
        dst.cpu.pc = 0x1234_5678;

        // 1. Trailing garbage byte is rejected
        let mut trailing = valid_blob.clone();
        trailing.push(0x00);
        assert_eq!(dst.import_state(&trailing), Err("trailing savestate bytes"));
        assert_eq!(dst.cpu.pc, 0x1234_5678);

        // 2. Non-canonical 40-bit DSP accumulator (i64::MIN) is rejected
        // Offset: 8 (magic) + 4 (ver) + 8 (pphi_acc) + 16*4 (r) + 8*4 (r_bank) + 15*4 (sys regs) = 176
        let mut bad_dsp = valid_blob.clone();
        bad_dsp[176..184].copy_from_slice(&(i64::MIN as u64).to_le_bytes());
        assert_eq!(dst.import_state(&bad_dsp), Err("invalid dsp accumulator"));
        assert_eq!(dst.cpu.pc, 0x1234_5678);

        // 3. Out-of-bounds pphi_acc is rejected
        let mut bad_acc = valid_blob.clone();
        bad_acc[12..20].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(dst.import_state(&bad_acc), Err("invalid cycle accumulator"));
        assert_eq!(dst.cpu.pc, 0x1234_5678);

        // 4. Truncated blob is rejected
        assert!(
            dst.import_state(&valid_blob[..valid_blob.len() - 1])
                .is_err()
        );
        assert_eq!(dst.cpu.pc, 0x1234_5678);

        // 5. Non-0/1 boolean byte is rejected (sleeping sits right after DSP regs at offset 220)
        let mut bad_bool = valid_blob.clone();
        bad_bool[220] = 2;
        assert_eq!(dst.import_state(&bad_bool), Err("invalid boolean byte"));
        assert_eq!(dst.cpu.pc, 0x1234_5678);

        // 6. Mismatched ROM rejects savestate atomically
        let mut other_rom = Machine::new();
        other_rom.load_rom(&[0x00, 0x09, 0x00, 0x09]);
        let before_pc = other_rom.cpu.pc;
        assert_eq!(
            other_rom.import_state(&valid_blob),
            Err("savestate does not match loaded ROM")
        );
        assert_eq!(other_rom.cpu.pc, before_pc);

        // 7. Valid savestate round-trips byte-for-byte
        let mut rt = Machine::new();
        rt.load_test_rom();
        rt.import_state(&valid_blob).unwrap();
        assert_eq!(rt.export_state(), valid_blob);
    }

    #[test]
    fn savestate_v7_preserves_full_hle_runtime_and_rejects_mismatched_g1a() {
        use crate::asm::Asm;
        use crate::debug::CASIO_SYSCALL_DISPATCH;
        use crate::hle::{G1A_ENTRY_VADDR, pack_minimal_g1a};

        let emit_sc = |a: &mut Asm, id: u32| {
            a.mov_l_lit(2, CASIO_SYSCALL_DISPATCH);
            a.mov_l_lit(0, id);
            a.jsr(2);
            a.nop();
        };

        // Build an HLE add-in that allocates heap, installs/starts a 10ms timer, opens Serial,
        // creates an empty file, registers a quit callback, then blocks in GetKey, and finally
        // writes a marker + halts once a key arrives.
        let mut a = Asm::new_auto_flush();
        a.sts_l_pr_push(15);
        a.mov_l_lit(10, 0x0810_0800);
        a.mov_imm(0, 0);
        a.mov_l_store_disp(0, 10, 0); // timer counter = 0

        // malloc(32) -> store ptr at +0x04
        a.mov_imm(4, 32);
        emit_sc(&mut a, 0x0ACD);
        a.mov_l_store_disp(0, 10, 1);

        // Serial_Open
        a.mov_imm(4, 0);
        emit_sc(&mut a, 0x0418);

        // Register quit callback
        a.mov_l_label(4, "timer_cb");
        emit_sc(&mut a, 0x0494);

        // Install & start 10ms timer
        a.mov_imm(4, 0);
        a.mov_l_label(5, "timer_cb");
        a.mov_imm(6, 10);
        emit_sc(&mut a, 0x0118); // Timer_Install
        a.mov_reg(0, 4);
        emit_sc(&mut a, 0x011A); // Timer_Start

        // Create 0-byte file \\fls0\SAV.DAT
        a.mov_l_lit(6, 0x0810_0840);
        a.mov_imm(0, 0);
        a.mov_l_store(0, 6);
        a.mov_l_label(4, "sav_path");
        a.mov_imm(5, 1);
        emit_sc(&mut a, 0x0434);

        // Block in GetKey(&out[2])
        a.mov_reg(10, 4);
        a.add_imm(4, 0x08);
        emit_sc(&mut a, 0x090F);

        // After GetKey wakes, allocate another 32 bytes -> store at +0x0C
        a.mov_imm(4, 32);
        emit_sc(&mut a, 0x0ACD);
        a.mov_l_store_disp(0, 10, 3);

        a.lds_l_pr_pop(15);
        a.rts();
        a.nop();
        a.flush_lits_raw();

        a.label("timer_cb");
        a.mov_l_lit(1, 0x0810_0800);
        a.mov_l_load(1, 0);
        a.add_imm(0, 1);
        a.mov_l_store(0, 1);
        a.rts();
        a.nop();
        a.flush_lits_raw();

        a.label("sav_path");
        let path_u16: Vec<u8> = "\\\\fls0\\SAV.DAT\0\0"
            .encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect();
        a.emit_bytes_aligned(&path_u16);

        let g1a = pack_minimal_g1a(b"@HLESAV", &a.finish(G1A_ENTRY_VADDR));
        let mut m1 = Machine::new();
        m1.load_g1a(&g1a).unwrap();

        // Advance ~15ms so timer fires once and add-in is blocked in GetKey
        let budget = m1.cpu_hz() / 66;
        m1.step_cycles(budget);
        assert!(matches!(
            m1.hle.as_ref().unwrap().wait,
            HleWait::GetKey { .. }
        ));
        assert!(m1.hle.as_ref().unwrap().serial_open);
        assert!(m1.hle.as_ref().unwrap().empty_files.contains("SAV.DAT"));

        let snap = m1.export_state();
        let flash_snap = m1.bus.flash.clone();

        // 1. Mismatched target (Test ROM) must reject the HLE savestate atomically
        let mut wrong = Machine::new();
        wrong.load_test_rom();
        let before_pc = wrong.cpu.pc;
        assert_eq!(
            wrong.import_state(&snap),
            Err("hle savestate does not match loaded .g1a")
        );
        assert!(!wrong.is_hle_mode());
        assert_eq!(wrong.cpu.pc, before_pc);

        // 2. Restoring into a fresh machine whose flash was restored (like IndexedDB resume)
        //    must reconstruct identical HleRuntime and behave identically on subsequent execution!
        let mut m2 = Machine::new();
        m2.load_rom(&flash_snap);
        m2.import_state(&snap)
            .expect("HLE v7 import should succeed");
        assert!(m2.is_hle_mode());
        assert_eq!(m2.hle, m1.hle);

        // Advance both 25ms more (timer keeps firing) then press EXE to wake GetKey and finish
        let more = m1.cpu_hz() / 40;
        m1.step_cycles(more);
        m2.step_cycles(more);
        m1.set_key(1, 2, true);
        m2.set_key(1, 2, true);
        m1.step_cycles(50_000);
        m2.step_cycles(50_000);

        assert!(m1.cpu.halted && m2.cpu.halted);
        assert_eq!(
            m1.bus.read32(0x0810_0800).unwrap(),
            m2.bus.read32(0x0810_0800).unwrap()
        );
        assert!(m2.bus.read32(0x0810_0800).unwrap() >= 3);
        assert_eq!(
            m1.bus.read32(0x0810_0808).unwrap(),
            m2.bus.read32(0x0810_0808).unwrap()
        );
        assert_eq!(m2.bus.read32(0x0810_0808).unwrap(), 30004);
        assert_eq!(
            m1.bus.read32(0x0810_080C).unwrap(),
            m2.bus.read32(0x0810_080C).unwrap()
        );
        assert_ne!(m2.bus.read32(0x0810_080C).unwrap(), 0);
        assert_eq!(m1.hle, m2.hle);
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;
    use crate::cmt::Cmt;
    use crate::cpg::{CRYSTAL_HZ, MAX_PPHI_HZ};
    use crate::etmu::Etmu;
    use crate::lcd::{LCD_VISIBLE_COLS, Lcd};
    use crate::rtc::Rtc;
    use crate::tmu::Tmu;

    #[kani::proof]
    #[kani::unwind(6)]
    fn verify_reader_arbitrary_bytes_no_panic_or_overflow() {
        let buf: [u8; 24] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= buf.len());
        let mut r = Reader::new(&buf[..len]);

        // Arbitrary sequence of reads (including huge `take(n)` near usize::MAX) never panics.
        for _ in 0..4 {
            let kind: u8 = kani::any();
            kani::assume(kind < 7);
            match kind {
                0 => {
                    let _ = r.u8();
                }
                1 => {
                    let prev_pos = r.pos;
                    match r.bool() {
                        Ok(b) => {
                            assert!(prev_pos < len);
                            assert_eq!(buf[prev_pos], u8::from(b));
                        }
                        Err(_) => {
                            assert!(prev_pos >= len || buf[prev_pos] > 1);
                        }
                    }
                }
                2 => {
                    let _ = r.u16();
                }
                3 => {
                    let _ = r.u32();
                }
                4 => {
                    let _ = r.i32();
                }
                5 => {
                    let _ = r.u64();
                }
                _ => {
                    let n: usize = kani::any();
                    let prev_pos = r.pos;
                    match r.take(n) {
                        Ok(slice) => {
                            assert_eq!(slice.len(), n);
                            assert_eq!(r.pos, prev_pos + n);
                        }
                        Err(_) => {
                            assert_eq!(r.pos, prev_pos);
                        }
                    }
                }
            }
            assert!(r.pos <= len);
        }
    }

    #[kani::proof]
    fn verify_header_rejects_bad_magic_or_version() {
        let buf: [u8; 16] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= buf.len());
        let mut r = Reader::new(&buf[..len]);
        if validate_header(&mut r).is_ok() {
            assert!(len >= 12);
            assert_eq!(&buf[0..8], MAGIC);
            assert_eq!(
                u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]),
                VERSION
            );
            assert_eq!(r.pos, 12);
        }
    }

    #[kani::proof]
    fn verify_validated_lcd_never_panics_and_preserves_bounds() {
        let reg_sel: u8 = kani::any();
        let row: u8 = kani::any();
        let col: u8 = kani::any();
        let counter_mode: u8 = kani::any();
        let display_on: bool = kani::any();
        let start_line: u8 = kani::any();
        let contrast: u8 = kani::any();

        if validate_lcd(reg_sel, row, col, start_line, contrast).is_err() {
            return;
        }

        let mut lcd = Lcd::new();
        lcd.reg_sel = reg_sel;
        lcd.row = row;
        lcd.col = col;
        lcd.counter_mode = counter_mode;
        lcd.display_on = display_on;
        lcd.start_line = start_line;
        lcd.contrast = contrast;

        // Every LCD operation on a validated imported state is panic-free and preserves bounds.
        let op: u8 = kani::any();
        kani::assume(op < 5);
        match op {
            0 => lcd.write_select(kani::any()),
            1 => lcd.write_data(kani::any()),
            2 => {
                let _ = lcd.read_data();
            }
            3 => {
                let x: usize = kani::any();
                let y: usize = kani::any();
                let _ = lcd.pixel(x, y);
            }
            _ => {
                let _ = lcd.read_status();
            }
        }

        assert!(lcd.reg_sel < 16);
        assert!((lcd.row as usize) < LCD_HEIGHT);
        assert!((lcd.col as usize) < LCD_RAM_COLS);
        assert!((lcd.start_line as usize) < LCD_HEIGHT);
        assert!(lcd.contrast < 64);
        let _ = LCD_VISIBLE_COLS;
    }

    #[kani::proof]
    #[kani::unwind(7)]
    fn verify_validated_rtc_never_overflows() {
        let r64cnt: u8 = kani::any();
        let sub256: u8 = kani::any();
        let sec: u8 = kani::any();
        let min: u8 = kani::any();
        let hour: u8 = kani::any();
        let weekday: u8 = kani::any();
        let day: u8 = kani::any();
        let month: u8 = kani::any();
        let year: u16 = kani::any();
        let rcr3: u8 = kani::any();
        let cycle_acc: u64 = kani::any();

        if validate_rtc(
            r64cnt, sub256, sec, min, hour, weekday, day, month, year, rcr3, cycle_acc,
        )
        .is_err()
        {
            return;
        }

        let mut rtc = Rtc::new();
        rtc.r64cnt = r64cnt;
        rtc.sub256 = sub256;
        rtc.sec = sec;
        rtc.min = min;
        rtc.hour = hour;
        rtc.weekday = weekday;
        rtc.day = day;
        rtc.month = month;
        rtc.year = year;
        rtc.cycle_acc = cycle_acc;
        rtc.rcr1 = kani::any();
        rtc.rcr2 = kani::any();
        rtc.alarm_year = kani::any();
        rtc.rcr3 = rcr3;

        // Tick with bounded cycles (<= 4096, matching Machine::step_cycles) at a valid CPU frequency
        // where at most 2 sub-second ticks occur in one step (avoids unbounded loop unwinding).
        let cycles: u32 = kani::any();
        let cpu_hz: u32 = kani::any();
        kani::assume(cycles <= 4096);
        kani::assume((CRYSTAL_HZ as u32..=MAX_CPU_HZ as u32).contains(&cpu_hz));
        kani::assume(rtc.cycle_acc + (cycles as u64) * 256 < (cpu_hz as u64) * 2);

        let _ = rtc.tick(cycles, cpu_hz);
        let _ = rtc.read8(kani::any());
        let _ = rtc.read16(0x0E);

        assert!(rtc.r64cnt <= 127);
        assert!(rtc.sec < 60);
        assert!(rtc.min < 60);
        assert!(rtc.hour < 24);
        assert!(rtc.weekday < 7);
        assert!((1..=31).contains(&rtc.day));
        assert!((1..=12).contains(&rtc.month));
        assert!((1900..=9999).contains(&rtc.year));
        assert!(rtc.cycle_acc < MAX_CPU_HZ);
        if (rtc.rcr2 & 0x01) != 0 {
            assert!(rtc.cycle_acc < cpu_hz as u64);
        }
    }

    #[kani::proof]
    fn verify_validated_timers_and_accumulators_never_overflow() {
        let pphi_acc: u64 = kani::any();
        let etmu_acc: u64 = kani::any();
        let wdt_acc: u64 = kani::any();
        let tmu_tstr: u8 = kani::any();
        let tmu_accs: [u32; 3] = kani::any();
        let etmu_tstrs: [u8; 6] = kani::any();
        let cmt_accs: [u32; 6] = kani::any();

        if validate_timer_accs(
            pphi_acc, etmu_acc, wdt_acc, tmu_tstr, tmu_accs, etmu_tstrs, cmt_accs,
        )
        .is_err()
        {
            return;
        }

        let cpu_cycles: u32 = kani::any();
        let cpu_hz: u32 = kani::any();
        let pphi_hz: u32 = kani::any();
        kani::assume(cpu_cycles <= 4096);
        kani::assume((CRYSTAL_HZ as u32..=MAX_CPU_HZ as u32).contains(&cpu_hz));
        kani::assume((CRYSTAL_HZ as u32..=MAX_PPHI_HZ as u32).contains(&pphi_hz));

        // 1. Machine pphi accumulator math never overflows u64.
        let pphi_total = pphi_acc + (cpu_cycles as u64) * (pphi_hz as u64);
        let pphi_ticks = (pphi_total / (cpu_hz as u64)) as u32;
        let next_pphi_acc = pphi_total % (cpu_hz as u64);
        assert!(next_pphi_acc < cpu_hz as u64);

        // 2. TMU tick on validated state never overflows u32/u64.
        let mut tmu = Tmu::new();
        tmu.tstr = tmu_tstr;
        for i in 0..3 {
            tmu.channels[i].tcor = kani::any();
            tmu.channels[i].tcnt = kani::any();
            tmu.channels[i].tcr = kani::any();
            tmu.channels[i].prescale_acc = tmu_accs[i];
        }
        let _ = tmu.tick(pphi_ticks, pphi_hz);
        for i in 0..3 {
            assert!(tmu.channels[i].prescale_acc < 1024);
        }

        // 3. ETMU tick on validated state never overflows.
        let mut etmu = Etmu::new();
        etmu.cycle_acc = etmu_acc;
        for i in 0..6 {
            etmu.channels[i].tstr = etmu_tstrs[i];
            etmu.channels[i].tcor = kani::any();
            etmu.channels[i].tcnt = kani::any();
            etmu.channels[i].tcr = kani::any();
        }
        let _ = etmu.tick(cpu_cycles, cpu_hz);
        assert!(etmu.cycle_acc < cpu_hz as u64);

        // 4. CMT tick on validated state never overflows.
        let mut cmt = Cmt::new();
        cmt.cmstr = kani::any();
        for i in 0..6 {
            cmt.channels[i].cmcsr = kani::any();
            cmt.channels[i].cmcnt = kani::any();
            cmt.channels[i].cmcor = kani::any();
            cmt.channels[i].prescale_acc = cmt_accs[i];
        }
        cmt.tick(pphi_ticks);
        for i in 0..6 {
            assert!(cmt.channels[i].prescale_acc < 128);
        }

        // 5. WDT accumulator math never overflows u64.
        let wdt_total = wdt_acc + (cpu_cycles as u64) * 32_768;
        assert!(wdt_total >= wdt_acc);
    }

    #[kani::proof]
    fn verify_validated_cpu_dsp_tlb_intc_bcd_canonical() {
        let sr: u32 = kani::any();
        let a0: i64 = kani::any();
        let a1: i64 = kani::any();
        if validate_cpu_dsp(sr, a0, a1).is_ok() {
            assert_eq!(sr & !(SR_VALID_MASK | SR_RF_MASK), 0);
            assert_eq!(a0, Dsp::sext40(a0));
            assert_eq!(a1, Dsp::sext40(a1));
            // Negating canonical 40-bit accumulators never overflows i64.
            let _ = -a0;
            let _ = -a1;
        }

        let e = TlbEntry {
            vpn: kani::any(),
            asid: kani::any(),
            valid: kani::any(),
            shared: kani::any(),
            ppn: kani::any(),
            size: kani::any(),
            dirty: kani::any(),
            pr: kani::any(),
            c: kani::any(),
            wt: kani::any(),
        };
        if validate_tlb_entry(&e).is_ok() {
            assert!(e.size <= 3);
            assert!(e.pr <= 3);
            assert_eq!(e.vpn & 0x3FF, 0);
            assert_eq!(e.ppn & !0x1FFF_FC00, 0);
        }

        let imr: [u8; 13] = kani::any();
        let intmsk00: u8 = kani::any();
        if validate_intc_masks(&imr, intmsk00).is_ok() {
            for i in 0..13 {
                assert_eq!(imr[i] & !IMR_VALID_MASK[i], 0);
            }
            assert_eq!(intmsk00 & !INTMSK00_VALID_MASK, 0);
        }

        let carry: i32 = kani::any();
        if validate_bcd_carry(carry).is_ok() {
            assert!(carry == 0 || carry == 1);
        }
    }

    #[kani::proof]
    #[kani::unwind(5)]
    fn verify_validated_hle_state_invariants() {
        let cursor_col: u8 = kani::any();
        let cursor_row: u8 = kani::any();
        let next_file_handle: i32 = kani::any();
        let next_find_handle: i32 = kani::any();
        let callback_sr_t: u32 = kani::any();
        if validate_hle_scalars(
            cursor_col,
            cursor_row,
            next_file_handle,
            next_find_handle,
            callback_sr_t,
        )
        .is_ok()
        {
            assert!(cursor_col <= 20);
            assert!(cursor_row <= 7);
            assert!(next_file_handle >= 1);
            assert!(next_find_handle >= 1);
            assert!(callback_sr_t <= 1);
        }

        let timer = HleTimer {
            installed: kani::any(),
            running: kani::any(),
            handler_pc: kani::any(),
            period_ms: kani::any(),
            next_fire_cycle: kani::any(),
        };
        if validate_hle_timer(&timer).is_ok() {
            let cpu_hz: u64 = kani::any();
            kani::assume((CRYSTAL_HZ..=MAX_CPU_HZ).contains(&cpu_hz));
            if timer.running {
                assert!(timer.installed);
                assert!(timer.period_ms >= 1);
                let period_cycles = ((timer.period_ms as u64) * cpu_hz) / 1000;
                let now: u64 = kani::any();
                let _ = now.saturating_add(period_cycles.max(1));
            }
        }

        // Validate an arbitrary 2-block heap partition and verify no gaps/overlaps/overflows.
        let b0 = HeapBlock {
            addr: kani::any(),
            size: kani::any(),
            used: kani::any(),
        };
        let b1 = HeapBlock {
            addr: kani::any(),
            size: kani::any(),
            used: kani::any(),
        };
        let blocks = [b0, b1];
        if validate_hle_heap(&blocks).is_ok() {
            assert_eq!(blocks[0].addr, HLE_HEAP_START);
            assert_eq!(blocks[0].addr + blocks[0].size, blocks[1].addr);
            assert_eq!(blocks[1].addr + blocks[1].size, HLE_HEAP_END);
            assert_eq!(blocks[0].size & 7, 0);
            assert_eq!(blocks[1].size & 7, 0);
            assert!(blocks[0].size >= 8 && blocks[1].size >= 8);
        }
    }
}
