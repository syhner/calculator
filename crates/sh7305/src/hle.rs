//! Clean-room High-Level Emulation (HLE) of Casio fx-9860GII OS syscalls (`0x8001_0070`)
//! for running compiled `.g1a` add-in binaries directly on the SH7305 CPU without a Casio ROM.
//!
//! Memory layout when running a `.g1a` in HLE mode:
//! - Physical NOR Flash `0x0000_0000..0x0002_0000`: minimal clean-room SH-4A stubs (vectors,
//!   version string, syscall & exit sentinels).
//! - Physical NOR Flash `0x0002_0000..0x0026_0000`: loaded `.g1a` image, mapped via SH-4A UTLB
//!   to virtual `0x0030_0000..` (entry point `0x0030_0200`).
//! - Physical NOR Flash `0x0027_0000..0x0040_0000`: `fls0` Storage Memory volume (backing `Bfile_*`).
//! - Physical RAM `0x0800_0000..0x0807_0000` (448 KiB): mapped via UTLB to virtual `0x0810_0000..`
//!   for `.data`/`.bss` and stack (`R15 = 0x8806_C000`, below `gint`'s `0x8806_CE00..0x8806_E000` VBR).
//! - Physical RAM `0x0807_0000..0x0808_0000` (top 64 KiB, P1 `0x8807_0000..`):
//!   - `0x8807_0000..0x8807_0400`: primary 1024-byte VRAM (`GetVRAMAddress`)
//!   - `0x8807_0400..0x8807_1800`: 5 × 1024-byte `SaveDisp`/`RestoreDisp` slots (`1..=5`)
//!   - `0x8807_1800..0x8807_F800`: ~56 KiB dynamic heap (`malloc`/`calloc`/`free`)

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::Machine;
use crate::bus::{Bus, TlbEntry};
use crate::debug::CASIO_SYSCALL_DISPATCH;
use crate::fls0::{self, AddInMetadata, FLS0_START};
use crate::lcd::{LCD_HEIGHT, LCD_VISIBLE_COLS};

/// Virtual base address where `.g1a` images (starting with their 512-byte header) are mapped.
pub const G1A_BASE_VADDR: u32 = 0x0030_0000;
/// Standard `.g1a` entry point immediately after the 512-byte header.
pub const G1A_ENTRY_VADDR: u32 = 0x0030_0200;
/// Virtual base address for add-in `.data` / `.bss` user RAM (448 KiB).
pub const G1A_RAM_VADDR: u32 = 0x0810_0000;
/// Physical flash offset where the loaded `.g1a` image is stored in HLE mode.
pub(crate) const HLE_G1A_FLASH_PHYS: usize = 0x0002_0000;
/// Maximum `.g1a` size that fits before `fls0` (`0x0027_0000`), leaving 64 KiB guard space.
pub const HLE_MAX_G1A_BYTES: usize = FLS0_START - HLE_G1A_FLASH_PHYS - 0x10000;

/// Initial stack pointer (P1 cached RAM, below the `0x8806_CE00..0x8806_E000` region `gint` uses for VBR).
const HLE_INITIAL_SP: u32 = 0x8806_C000;
/// Sentinel return PC placed in `PR` at add-in entry so returning from `AddIn_main` halts cleanly.
pub const HLE_EXIT_PC: u32 = 0x8001_0074;
/// Sentinel return PC placed in `PR` when invoking an HLE `Timer_Install` or quit SH-4A callback.
pub const HLE_TIMER_RETURN_PC: u32 = 0x8001_0078;

/// Primary 1024-byte monochrome VRAM buffer (P1 RAM).
pub const HLE_VRAM_ADDR: u32 = 0x8807_0000;
const HLE_VRAM_BYTES: u32 = (LCD_HEIGHT * LCD_VISIBLE_COLS) as u32; // 1024
/// Five 1024-byte `SaveDisp` / `RestoreDisp` slots (`num` = 1..=5).
const HLE_SAVEDISP_BASE: u32 = 0x8807_0400;
const HLE_SAVEDISP_SLOTS: u32 = 5;
/// Heap bounds for HLE `malloc` / `calloc` / `realloc` / `free`.
pub(crate) const HLE_HEAP_START: u32 = 0x8807_1800;
pub(crate) const HLE_HEAP_END: u32 = 0x8807_F800;

pub(crate) const HLE_MAX_TIMERS: usize = 5;
/// First user-allocatable Casio OS timer ID (`ID_USER_TIMER1 = 5`, slots `5..=9`; `1..=4` are OS-reserved).
const HLE_TIMER_ID_BASE: i32 = 5;
pub(crate) const HLE_MAX_OPEN_FILES: usize = 16;
pub(crate) const HLE_MAX_FIND_HANDLES: usize = 8;
pub(crate) const HLE_MAX_KEY_QUEUE: usize = 32;
pub(crate) const HLE_MAX_OPEN_FILE_BYTES: usize = 1024 * 1024;
const RTC_TICKS_PER_DAY: u32 = 86_400 * 128;

/// Active blocking syscall wait state so `GetKey`, `Bkey_GetKeyWait`, and `Sleep` never block
/// the host event loop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HleWait {
    None,
    GetKey {
        out_ptr: u32,
        return_pc: u32,
    },
    GetKeyWait {
        code1_ptr: u32,
        code2_ptr: u32,
        wait_type: i32,
        deadline_cycle: Option<u64>,
        return_pc: u32,
    },
    Sleep {
        deadline_cycle: u64,
        return_pc: u32,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct HleTimer {
    pub(crate) installed: bool,
    pub(crate) running: bool,
    pub(crate) handler_pc: u32,
    pub(crate) period_ms: u32,
    pub(crate) next_fire_cycle: u64,
}

/// Saved CPU context while executing an SH-4A callback registered via `Timer_Install` or quit hook.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SavedCallbackFrame {
    pub(crate) regs: [u32; 8], // caller-saved r0..r7
    pub(crate) pc: u32,
    pub(crate) pr: u32,
    pub(crate) gbr: u32,
    pub(crate) mach: u32,
    pub(crate) macl: u32,
    pub(crate) sr_t: u32,
    pub(crate) was_sleeping: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OpenFile {
    pub(crate) name: String,
    pub(crate) data: Vec<u8>,
    pub(crate) pos: usize,
    pub(crate) writable: bool,
    pub(crate) dirty: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FindHandle {
    pub(crate) entries: Vec<(String, usize)>,
    pub(crate) index: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HeapBlock {
    pub(crate) addr: u32,
    pub(crate) size: u32,
    pub(crate) used: bool,
}

/// State for the clean-room HLE Casio OS runtime when executing a `.g1a` without a Casio ROM.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HleRuntime {
    /// Original `.g1a` image bytes (retained so `Machine::reset` cleanly restarts the add-in).
    pub g1a_image: Vec<u8>,
    /// Parsed `.g1a` header metadata.
    pub metadata: AddInMetadata,
    /// Pending blocking syscall wait state.
    pub wait: HleWait,
    /// Queued `(row, col)` key-down events captured from `Machine::set_key`.
    pub(crate) key_queue: VecDeque<(u8, u8)>,
    /// Sticky modifier flags for `GetKey` (SHIFT / ALPHA).
    pub(crate) shift_active: bool,
    pub(crate) alpha_active: bool,
    /// Whether 3-pin serial (`Serial_Open` / `Serial_Close`) is currently open.
    pub(crate) serial_open: bool,
    /// Text cursor position for `Cursor_SetPosition` (`0x0138`) / `Print` (`0x013C`).
    pub(crate) cursor_col: u8,
    pub(crate) cursor_row: u8,
    /// Optional quit callback registered via `CallbackAtQuitMainFunction` (`0x0494`).
    pub(crate) quit_callback: Option<u32>,
    /// Software timers (`ID_USER_TIMER1..=5`, indexed `0..5`).
    pub(crate) timers: [HleTimer; HLE_MAX_TIMERS],
    /// Saved register context when currently executing a timer or quit callback.
    pub(crate) active_callback: Option<SavedCallbackFrame>,
    /// Open `Bfile` handles (`handle_id -> OpenFile`).
    pub(crate) open_files: BTreeMap<i32, OpenFile>,
    pub(crate) next_file_handle: i32,
    /// Active `Bfile_FindFirst` iterators.
    pub(crate) find_handles: BTreeMap<i32, FindHandle>,
    pub(crate) next_find_handle: i32,
    /// Normalized 0-byte files created via `Bfile_CreateEntry_OS` before data is written to `fls0`.
    pub(crate) empty_files: BTreeSet<String>,
    /// Simple coalescing block allocator over `HLE_HEAP_START..HLE_HEAP_END`.
    pub(crate) heap: Vec<HeapBlock>,
    /// Unimplemented syscall IDs hit during execution (`syscall_id -> hit_count`).
    pub unhandled_syscalls: BTreeMap<u32, u32>,
    /// Total syscalls dispatched in this HLE session.
    pub syscall_count: u64,
    /// Set once `AddIn_main` returns cleanly to `HLE_EXIT_PC`.
    pub exited: bool,
}

impl HleRuntime {
    fn new(g1a_image: Vec<u8>, metadata: AddInMetadata) -> Self {
        Self {
            g1a_image,
            metadata,
            wait: HleWait::None,
            key_queue: VecDeque::new(),
            shift_active: false,
            alpha_active: false,
            serial_open: false,
            cursor_col: 0,
            cursor_row: 0,
            quit_callback: None,
            timers: [HleTimer::default(); HLE_MAX_TIMERS],
            active_callback: None,
            open_files: BTreeMap::new(),
            next_file_handle: 1,
            find_handles: BTreeMap::new(),
            next_find_handle: 1,
            empty_files: BTreeSet::new(),
            heap: vec![HeapBlock {
                addr: HLE_HEAP_START,
                size: HLE_HEAP_END - HLE_HEAP_START,
                used: false,
            }],
            unhandled_syscalls: BTreeMap::new(),
            syscall_count: 0,
            exited: false,
        }
    }

    /// Enqueues a hardware key-down event for `GetKey` / `Bkey_GetKeyWait`.
    pub(crate) fn push_key_down(&mut self, row: u8, col: u8) {
        if self.key_queue.len() < HLE_MAX_KEY_QUEUE {
            self.key_queue.push_back((row, col));
        }
    }

    /// Returns the number of CPU cycles until the next HLE deadline (blocking `Sleep`,
    /// `Bkey_GetKeyWait` timeout, pending key event, or armed `Timer_Install` callback).
    pub(crate) fn cycles_until_wakeup(&self, now_cycles: u64) -> Option<u128> {
        let mut best: Option<u128> = None;
        match &self.wait {
            HleWait::None => {}
            HleWait::GetKey { .. } => {
                if !self.key_queue.is_empty() {
                    return Some(0);
                }
            }
            HleWait::GetKeyWait { deadline_cycle, .. } => {
                if !self.key_queue.is_empty() {
                    return Some(0);
                }
                if let Some(deadline) = deadline_cycle {
                    let rem = deadline.saturating_sub(now_cycles) as u128;
                    best = Some(best.map_or(rem, |b| b.min(rem)));
                }
            }
            HleWait::Sleep { deadline_cycle, .. } => {
                let rem = deadline_cycle.saturating_sub(now_cycles) as u128;
                best = Some(best.map_or(rem, |b| b.min(rem)));
            }
        }
        if self.active_callback.is_none() {
            for t in &self.timers {
                if t.installed && t.running && t.handler_pc != 0 {
                    let rem = t.next_fire_cycle.saturating_sub(now_cycles) as u128;
                    best = Some(best.map_or(rem, |b| b.min(rem)));
                }
            }
        }
        best
    }

    /// JSON report of unhandled syscall IDs and counts for debugger/frontend diagnostics.
    pub fn unhandled_syscalls_json(&self) -> String {
        let mut s = String::from("{");
        for (idx, (&id, &count)) in self.unhandled_syscalls.iter().enumerate() {
            if idx > 0 {
                s.push(',');
            }
            use std::fmt::Write;
            let _ = write!(s, "\"0x{id:04X}\":{count}");
        }
        s.push('}');
        s
    }

    pub(crate) fn heap_alloc(&mut self, raw_size: u32) -> u32 {
        let size = (raw_size.max(1).saturating_add(7)) & !7;
        for i in 0..self.heap.len() {
            if !self.heap[i].used && self.heap[i].size >= size {
                let addr = self.heap[i].addr;
                let leftover = self.heap[i].size - size;
                self.heap[i].size = size;
                self.heap[i].used = true;
                if leftover >= 8 {
                    self.heap.insert(
                        i + 1,
                        HeapBlock {
                            addr: addr + size,
                            size: leftover,
                            used: false,
                        },
                    );
                }
                return addr;
            }
        }
        0 // NULL (out of heap)
    }

    pub(crate) fn heap_block_size(&self, ptr: u32) -> Option<u32> {
        self.heap
            .iter()
            .find(|b| b.addr == ptr && b.used)
            .map(|b| b.size)
    }

    pub(crate) fn heap_free(&mut self, ptr: u32) {
        if ptr == 0 {
            return;
        }
        if let Some(pos) = self.heap.iter().position(|b| b.addr == ptr && b.used) {
            self.heap[pos].used = false;
            // Coalesce with next block
            if pos + 1 < self.heap.len() && !self.heap[pos + 1].used {
                self.heap[pos].size += self.heap[pos + 1].size;
                self.heap.remove(pos + 1);
            }
            // Coalesce with previous block
            if pos > 0 && !self.heap[pos - 1].used {
                self.heap[pos - 1].size += self.heap[pos].size;
                self.heap.remove(pos);
            }
        }
    }
}

impl Machine {
    /// Returns true if the machine is currently running a `.g1a` add-in under the clean-room HLE OS.
    pub fn is_hle_mode(&self) -> bool {
        self.hle.is_some()
    }

    /// Returns true while blocked inside an HLE wait (`GetKey`, `Bkey_GetKeyWait`, `Sleep`)
    /// and not currently running an HLE timer callback.
    #[inline]
    pub(crate) fn hle_is_waiting(&self) -> bool {
        self.hle
            .as_ref()
            .is_some_and(|h| h.wait != HleWait::None && h.active_callback.is_none())
    }

    /// Loads and boots a compiled `.g1a` add-in directly on the SH7305 CPU using the clean-room
    /// HLE Casio OS syscall layer (no proprietary Casio ROM required).
    pub fn load_g1a(&mut self, data: &[u8]) -> Result<AddInMetadata, String> {
        let meta = fls0::parse_g1a_metadata(data).ok_or_else(|| {
            "Invalid .g1a file (missing or malformed Casio add-in header).".to_string()
        })?;
        if data.len() > HLE_MAX_G1A_BYTES {
            return Err(format!(
                "Add-in is too large for HLE flash region ({} bytes, max {} bytes).",
                data.len(),
                HLE_MAX_G1A_BYTES
            ));
        }

        // Preserve existing formatted `fls0` Storage Memory (or format a fresh volume if empty).
        let _ = fls0::ensure_formatted(&mut self.bus.flash, &mut self.bus.flash_dirty_sectors);

        self.boot_g1a_image(data.to_vec(), meta.clone());
        Ok(meta)
    }

    pub(crate) fn boot_g1a_image(&mut self, data: Vec<u8>, meta: AddInMetadata) {
        // Clear low NOR flash (0x0000_0000..0x0027_0000) without disturbing `fls0` (0x0027_0000..).
        self.bus.flash[..FLS0_START].fill(0xFF);
        // Copy `.g1a` image into NOR flash at HLE_G1A_FLASH_PHYS.
        self.bus.flash[HLE_G1A_FLASH_PHYS..HLE_G1A_FLASH_PHYS + data.len()].copy_from_slice(&data);

        // Install minimal clean-room SH-4A stubs in low NOR flash:
        // - Default VBR vectors (+0x100, +0x400, +0x600): `rte; nop` (0x002B, 0x0009)
        for &off in &[0x0000_0100usize, 0x0000_0400, 0x0000_0600] {
            write_flash_u16(&mut self.bus.flash, off, 0x002B); // rte
            write_flash_u16(&mut self.bus.flash, off + 2, 0x0009); // nop
        }
        // - Clean-room OS version string at 0x0001_0020 ("02.02.0200\0") for add-in model probes
        let ver = b"02.02.0200\0";
        self.bus.flash[0x0001_0020..0x0001_0020 + ver.len()].copy_from_slice(ver);
        // - Syscall dispatcher stub at 0x0001_0070 (`rts; nop`)
        write_flash_u16(&mut self.bus.flash, 0x0001_0070, 0x000B);
        write_flash_u16(&mut self.bus.flash, 0x0001_0072, 0x0009);
        // - Exit sentinel at 0x0001_0074 (`sleep; nop`)
        write_flash_u16(&mut self.bus.flash, 0x0001_0074, 0x001B);
        write_flash_u16(&mut self.bus.flash, 0x0001_0076, 0x0009);
        // - Timer callback return sentinel at 0x0001_0078 (`rts; nop`)
        write_flash_u16(&mut self.bus.flash, 0x0001_0078, 0x000B);
        write_flash_u16(&mut self.bus.flash, 0x0001_007A, 0x0009);

        // Reset CPU & volatile peripherals cleanly
        self.cpu.reset();
        self.bus.reset_volatile();
        self.bus.pphi_acc = 0;
        self.debug.temp_breakpoint = None;
        self.debug.last_stop = crate::debug::StopReason::None;
        self.debug.clear_trace();
        self.reset_profiler();

        // Map `.g1a` code/rodata at 0x0030_0000 and 448 KiB user RAM at 0x0810_0000 via UTLB (64 KiB pages)
        let mut slot = 0usize;
        let code_pages = data.len().div_ceil(0x10000).clamp(1, 36);
        for i in 0..code_pages {
            self.bus.utlb[slot] = TlbEntry {
                vpn: G1A_BASE_VADDR + (i as u32) * 0x10000,
                asid: 0,
                valid: true,
                shared: true,
                ppn: (HLE_G1A_FLASH_PHYS as u32) + (i as u32) * 0x10000,
                size: 2, // 64 KiB
                dirty: false,
                pr: 2, // all read/execute
                c: true,
                wt: false,
            };
            slot += 1;
        }
        // 7 × 64 KiB = 448 KiB user RAM (`0x0810_0000..0x0817_0000` -> phys `0x0800_0000..0x0807_0000`)
        for i in 0..7u32 {
            self.bus.utlb[slot] = TlbEntry {
                vpn: G1A_RAM_VADDR + i * 0x10000,
                asid: 0,
                valid: true,
                shared: true,
                ppn: 0x0800_0000 + i * 0x10000,
                size: 2, // 64 KiB
                dirty: true,
                pr: 3, // all read/write
                c: true,
                wt: false,
            };
            slot += 1;
        }
        self.bus.mmucr = 0x0000_0001; // Enable MMU (AT=1)
        self.bus.pteh = 0;

        // Configure CPU registers for fx-9860GII add-in entry (`AddIn_main(1, 0)`)
        self.cpu.pc = G1A_ENTRY_VADDR;
        self.cpu.set_sr(0x4000_0000); // MD=1, BL=0, IMASK=0
        self.bus.privileged = true;
        self.cpu.vbr = 0x8000_0000;
        self.cpu.pr = HLE_EXIT_PC;
        self.cpu.r[4] = 1; // isAppli = 1
        self.cpu.r[5] = 0; // OptionNum = 0
        self.cpu.r[15] = HLE_INITIAL_SP;

        // Enable peripherals that add-ins expect already running under Casio OS
        self.bus.lcd.reset();
        self.bus.keysc.write16(0x0C, 0x8000); // KIUCNTREG.EN = 1
        self.bus.rtc.rcr2 = 0x01; // START = 1

        self.rom_loaded = true;
        self.using_test_rom = false;
        self.hle = Some(HleRuntime::new(data, meta));
    }

    /// Checks whether the CPU is at an HLE trap address (`0x8001_0070` syscall, `0x8001_0074` exit,
    /// `0x8001_0078` timer return) and handles it. Returns `Some(cycles)` if intercepted.
    pub(crate) fn hle_intercept_step(&mut self) -> Option<u32> {
        if self.hle.is_none() || self.cpu.delayed_target().is_some() {
            return None;
        }
        match self.cpu.pc {
            CASIO_SYSCALL_DISPATCH => {
                self.bus.flush_pending_peripherals();
                self.hle_dispatch_syscall();
                Some(16)
            }
            HLE_TIMER_RETURN_PC => {
                self.bus.flush_pending_peripherals();
                self.hle_finish_timer_callback();
                Some(4)
            }
            HLE_EXIT_PC => {
                self.bus.flush_pending_peripherals();
                self.hle_flush_vram_to_lcd();
                if let Some(hle) = self.hle.as_mut() {
                    hle.exited = true;
                }
                self.cpu.halted = true;
                Some(1)
            }
            _ => None,
        }
    }

    /// Polls active HLE blocking waits (`GetKey`, `Bkey_GetKeyWait`, `Sleep`) and due software timers.
    pub(crate) fn hle_poll(&mut self) {
        if self.hle.is_none() || self.cpu.halted {
            return;
        }
        let now = self.cpu.cycles;

        // 1. Check blocking wait completion
        let wait_clone = self.hle.as_ref().map(|h| h.wait.clone());
        if let Some(wait) = wait_clone {
            match wait {
                HleWait::None => {}
                HleWait::GetKey { out_ptr, return_pc } => {
                    if let Some(keycode) = self.hle_pop_getkey_code() {
                        if out_ptr != 0 {
                            let _ = self.bus.write32(out_ptr, keycode);
                        }
                        self.cpu.r[0] = 1;
                        self.cpu.pc = return_pc;
                        self.cpu.sleeping = false;
                        if let Some(h) = self.hle.as_mut() {
                            h.wait = HleWait::None;
                        }
                        if keycode == 30003 {
                            self.hle_maybe_invoke_quit_callback();
                        }
                    }
                }
                HleWait::GetKeyWait {
                    code1_ptr,
                    code2_ptr,
                    wait_type: _,
                    deadline_cycle,
                    return_pc,
                } => {
                    if let Some((row, col)) =
                        self.hle.as_mut().and_then(|h| h.key_queue.pop_front())
                    {
                        let (c1, c2) = matrix_to_bkey_codes(row, col);
                        if code1_ptr != 0 {
                            let _ = self.bus.write32(code1_ptr, c1);
                        }
                        if code2_ptr != 0 {
                            let _ = self.bus.write32(code2_ptr, c2);
                        }
                        self.cpu.r[0] = 1; // KEYREP_KEYEVENT
                        self.cpu.pc = return_pc;
                        self.cpu.sleeping = false;
                        if let Some(h) = self.hle.as_mut() {
                            h.wait = HleWait::None;
                        }
                    } else if let Some(deadline) = deadline_cycle
                        && now >= deadline
                    {
                        self.cpu.r[0] = 2; // KEYREP_TIMEREVENT
                        self.cpu.pc = return_pc;
                        self.cpu.sleeping = false;
                        if let Some(h) = self.hle.as_mut() {
                            h.wait = HleWait::None;
                        }
                    }
                }
                HleWait::Sleep {
                    deadline_cycle,
                    return_pc,
                } => {
                    if now >= deadline_cycle {
                        self.cpu.r[0] = 0;
                        self.cpu.pc = return_pc;
                        self.cpu.sleeping = false;
                        if let Some(h) = self.hle.as_mut() {
                            h.wait = HleWait::None;
                        }
                    }
                }
            }
        }

        // 2. Fire due HLE `Timer_Install` callbacks (if not already inside one or in a delay slot)
        if self.cpu.delayed_target().is_none() {
            let cpu_hz = self.bus.cpg.cpu_hz() as u64;
            let due_handler = self.hle.as_mut().and_then(|h| {
                if h.active_callback.is_some() {
                    return None;
                }
                for t in &mut h.timers {
                    if t.installed && t.running && t.handler_pc != 0 && now >= t.next_fire_cycle {
                        let period_cycles = ((t.period_ms as u64).max(1) * cpu_hz) / 1000;
                        t.next_fire_cycle = now.saturating_add(period_cycles.max(1));
                        return Some(t.handler_pc);
                    }
                }
                None
            });
            if let Some(handler_pc) = due_handler {
                self.hle_invoke_callback(handler_pc);
            }
        }
    }

    fn hle_invoke_callback(&mut self, handler_pc: u32) {
        if handler_pc == 0
            || self
                .hle
                .as_ref()
                .is_none_or(|h| h.active_callback.is_some())
        {
            return;
        }
        let frame = SavedCallbackFrame {
            regs: [
                self.cpu.r[0],
                self.cpu.r[1],
                self.cpu.r[2],
                self.cpu.r[3],
                self.cpu.r[4],
                self.cpu.r[5],
                self.cpu.r[6],
                self.cpu.r[7],
            ],
            pc: self.cpu.pc,
            pr: self.cpu.pr,
            gbr: self.cpu.gbr,
            mach: self.cpu.mach,
            macl: self.cpu.macl,
            sr_t: self.cpu.sr & 1,
            was_sleeping: self.cpu.sleeping,
        };
        if let Some(h) = self.hle.as_mut() {
            h.active_callback = Some(frame);
        }
        self.cpu.sleeping = false;
        self.cpu.pr = HLE_TIMER_RETURN_PC;
        self.cpu.pc = handler_pc;
    }

    fn hle_maybe_invoke_quit_callback(&mut self) {
        let cb = self.hle.as_ref().and_then(|h| h.quit_callback);
        if let Some(handler_pc) = cb {
            self.hle_invoke_callback(handler_pc);
        }
    }

    fn hle_finish_timer_callback(&mut self) {
        let Some(frame) = self.hle.as_mut().and_then(|h| h.active_callback.take()) else {
            self.cpu.pc = self.cpu.pr;
            return;
        };
        self.cpu.r[..8].copy_from_slice(&frame.regs);
        self.cpu.pc = frame.pc;
        self.cpu.pr = frame.pr;
        self.cpu.gbr = frame.gbr;
        self.cpu.mach = frame.mach;
        self.cpu.macl = frame.macl;
        self.cpu.set_sr((self.cpu.sr & !1) | (frame.sr_t & 1));
        self.cpu.sleeping = frame.was_sleeping;
    }

    /// Pops the next queued key event and translates it to a Casio `GetKey` keycode.
    fn hle_pop_getkey_code(&mut self) -> Option<u32> {
        let hle = self.hle.as_mut()?;
        let (row, col) = hle.key_queue.pop_front()?;
        // Track sticky SHIFT (8,6) and ALPHA (7,6) toggles like Casio OS GetKey
        if (row, col) == (8, 6) {
            hle.shift_active = !hle.shift_active;
            return Some(30006); // KEY_CTRL_SHIFT
        }
        if (row, col) == (7, 6) {
            hle.alpha_active = !hle.alpha_active;
            return Some(30007); // KEY_CTRL_ALPHA
        }
        let shift = hle.shift_active;
        let alpha = hle.alpha_active;
        hle.shift_active = false;
        hle.alpha_active = false;
        Some(matrix_to_getkey_code(row, col, shift, alpha))
    }

    /// Copies the 1024-byte HLE VRAM (`0x8807_0000`) to the T6K11 LCD controller.
    fn hle_flush_vram_to_lcd(&mut self) {
        let mut fb = [0u8; LCD_HEIGHT * LCD_VISIBLE_COLS];
        for (i, dst) in fb.iter_mut().enumerate() {
            *dst = self.bus.read8(HLE_VRAM_ADDR + i as u32).unwrap_or(0);
        }
        self.bus.lcd.blit_packed_framebuffer(&fb);
    }

    /// Dispatches the Casio OS syscall identified by `R0` with arguments in `R4..R7` (+ stack).
    fn hle_dispatch_syscall(&mut self) {
        let id = self.cpu.r[0];
        let r4 = self.cpu.r[4];
        let r5 = self.cpu.r[5];
        let r6 = self.cpu.r[6];
        let r7 = self.cpu.r[7];
        let return_pc = self.cpu.pr;

        if let Some(h) = self.hle.as_mut() {
            h.syscall_count += 1;
        }

        match id {
            // ---- Display / VRAM ----
            // 0x0028: void Bdisp_PutDisp_DD(void)
            0x0028 => {
                self.hle_flush_vram_to_lcd();
                self.cpu.pc = return_pc;
            }
            // 0x0135: void* GetVRAMAddress(void)
            0x0135 => {
                self.cpu.r[0] = HLE_VRAM_ADDR;
                self.cpu.pc = return_pc;
            }
            // 0x0138: void Cursor_SetPosition(int col, int row)
            0x0138 => {
                if let Some(h) = self.hle.as_mut() {
                    h.cursor_col = (r4 as u8).min(20);
                    h.cursor_row = (r5 as u8).min(7);
                }
                self.cpu.pc = return_pc;
            }
            // 0x013C: void Print(const unsigned char *str)
            0x013C => {
                let text = read_c_string(&mut self.bus, r4, 128);
                let (mut col, mut row) = self
                    .hle
                    .as_ref()
                    .map_or((0, 0), |h| (h.cursor_col, h.cursor_row));
                for ch in text.chars() {
                    if ch == '\n' {
                        col = 0;
                        row = (row + 1).min(7);
                        continue;
                    }
                    if col >= 21 {
                        col = 0;
                        row = (row + 1).min(7);
                    }
                    draw_glyph_5x7_to_vram(
                        &mut self.bus,
                        (col as usize) * 6,
                        (row as usize) * 8,
                        ch,
                        false,
                    );
                    col += 1;
                }
                if let Some(h) = self.hle.as_mut() {
                    h.cursor_col = col.min(20);
                    h.cursor_row = row.min(7);
                }
                self.cpu.pc = return_pc;
            }
            // 0x0143: void Bdisp_AllClr_VRAM(void)
            0x0143 => {
                for off in 0..HLE_VRAM_BYTES {
                    let _ = self.bus.write8(HLE_VRAM_ADDR + off, 0);
                }
                self.cpu.pc = return_pc;
            }
            // 0x0153: void SaveDisp(unsigned char num) (1..=5)
            0x0153 => {
                if let Some(slot_addr) = savedisp_slot_addr(r4) {
                    for off in 0..HLE_VRAM_BYTES {
                        let b = self.bus.read8(HLE_VRAM_ADDR + off).unwrap_or(0);
                        let _ = self.bus.write8(slot_addr + off, b);
                    }
                }
                self.cpu.pc = return_pc;
            }
            // 0x0154: void RestoreDisp(unsigned char num) (1..=5)
            0x0154 => {
                if let Some(slot_addr) = savedisp_slot_addr(r4) {
                    for off in 0..HLE_VRAM_BYTES {
                        let b = self.bus.read8(slot_addr + off).unwrap_or(0);
                        let _ = self.bus.write8(HLE_VRAM_ADDR + off, b);
                    }
                }
                self.cpu.pc = return_pc;
            }
            // 0x0155: void* Disp_GetPtr(unsigned char num)
            0x0155 => {
                self.cpu.r[0] = savedisp_slot_addr(r4).unwrap_or(HLE_VRAM_ADDR);
                self.cpu.pc = return_pc;
            }
            // 0x0158: Disp_Manage(...)
            0x0158 => {
                self.cpu.r[0] = 0;
                self.cpu.pc = return_pc;
            }

            // ---- RTC & Timers ----
            // 0x0039: void RTC_Reset(int mode)
            0x0039 => {
                if r4 != 0 {
                    self.bus.rtc.sec = 0;
                    self.bus.rtc.min = 0;
                    self.bus.rtc.hour = 0;
                }
                self.bus.rtc.sub256 = 0;
                self.bus.rtc.r64cnt = 0;
                self.bus.rtc.cycle_acc = 0;
                self.cpu.r[0] = 0;
                self.cpu.pc = return_pc;
            }
            // 0x003A: void RTC_GetTime(int *hour, int *min, int *sec, int *ms)
            0x003A => {
                let rtc = &self.bus.rtc;
                let hour = rtc.hour as u32;
                let min = rtc.min as u32;
                let sec = rtc.sec as u32;
                let ms = ((rtc.r64cnt as u32) * 1000) / 128;
                if r4 != 0 {
                    let _ = self.bus.write32(r4, hour);
                }
                if r5 != 0 {
                    let _ = self.bus.write32(r5, min);
                }
                if r6 != 0 {
                    let _ = self.bus.write32(r6, sec);
                }
                if r7 != 0 {
                    let _ = self.bus.write32(r7, ms);
                }
                self.cpu.r[0] = 0;
                self.cpu.pc = return_pc;
            }
            // 0x003B: int RTC_GetTicks(void) (128 Hz ticks since midnight)
            0x003B => {
                let rtc = &self.bus.rtc;
                let secs = (rtc.hour as u32) * 3600 + (rtc.min as u32) * 60 + (rtc.sec as u32);
                self.cpu.r[0] = secs.wrapping_mul(128).wrapping_add(rtc.r64cnt as u32);
                self.cpu.pc = return_pc;
            }
            // 0x003C: int RTC_HasElapsed_ms(int start_ticks, int duration_ms)
            0x003C => {
                let rtc = &self.bus.rtc;
                let secs = (rtc.hour as u32) * 3600 + (rtc.min as u32) * 60 + (rtc.sec as u32);
                let now_ticks = secs.wrapping_mul(128).wrapping_add(rtc.r64cnt as u32);
                let start = r4 % RTC_TICKS_PER_DAY;
                let elapsed_ticks = if now_ticks >= start {
                    now_ticks - start
                } else {
                    RTC_TICKS_PER_DAY - start + now_ticks
                };
                let needed_ticks = ((r5 as u64) * 128).div_ceil(1000) as u32;
                self.cpu.r[0] = u32::from(elapsed_ticks >= needed_ticks);
                self.cpu.pc = return_pc;
            }
            // 0x0118: int Timer_Install(int id, void (*handler)(void), int elapse_ms)
            0x0118 => {
                let id_req = r4 as i32;
                let handler_pc = r5;
                let period_ms = r6.max(1);
                let assigned = self.hle.as_mut().and_then(|h| {
                    let slot = if id_req == 0 {
                        h.timers.iter().position(|t| !t.installed)?
                    } else if (HLE_TIMER_ID_BASE..HLE_TIMER_ID_BASE + HLE_MAX_TIMERS as i32)
                        .contains(&id_req)
                    {
                        (id_req - HLE_TIMER_ID_BASE) as usize
                    } else {
                        return None;
                    };
                    h.timers[slot] = HleTimer {
                        installed: true,
                        running: false,
                        handler_pc,
                        period_ms,
                        next_fire_cycle: 0,
                    };
                    Some((slot as i32 + HLE_TIMER_ID_BASE) as u32)
                });
                self.cpu.r[0] = assigned.unwrap_or((-1i32) as u32);
                self.cpu.pc = return_pc;
            }
            // 0x0119: int Timer_Deinstall(int id)
            0x0119 => {
                let id_req = r4 as i32;
                let ok = self.hle.as_mut().is_some_and(|h| {
                    if (HLE_TIMER_ID_BASE..HLE_TIMER_ID_BASE + HLE_MAX_TIMERS as i32)
                        .contains(&id_req)
                    {
                        let t = &mut h.timers[(id_req - HLE_TIMER_ID_BASE) as usize];
                        if t.installed {
                            *t = HleTimer::default();
                            return true;
                        }
                    }
                    false
                });
                self.cpu.r[0] = if ok { 0 } else { (-2i32) as u32 };
                self.cpu.pc = return_pc;
            }
            // 0x011A: int Timer_Start(int id)
            0x011A => {
                let id_req = r4 as i32;
                let now = self.cpu.cycles;
                let cpu_hz = self.bus.cpg.cpu_hz() as u64;
                let ok = self.hle.as_mut().is_some_and(|h| {
                    if (HLE_TIMER_ID_BASE..HLE_TIMER_ID_BASE + HLE_MAX_TIMERS as i32)
                        .contains(&id_req)
                    {
                        let t = &mut h.timers[(id_req - HLE_TIMER_ID_BASE) as usize];
                        if t.installed {
                            t.running = true;
                            let period_cycles = ((t.period_ms as u64).max(1) * cpu_hz) / 1000;
                            t.next_fire_cycle = now.saturating_add(period_cycles.max(1));
                            return true;
                        }
                    }
                    false
                });
                self.cpu.r[0] = if ok { 0 } else { (-2i32) as u32 };
                self.cpu.pc = return_pc;
            }
            // 0x011B: int Timer_Stop(int id)
            0x011B => {
                let id_req = r4 as i32;
                let ok = self.hle.as_mut().is_some_and(|h| {
                    if (HLE_TIMER_ID_BASE..HLE_TIMER_ID_BASE + HLE_MAX_TIMERS as i32)
                        .contains(&id_req)
                    {
                        let t = &mut h.timers[(id_req - HLE_TIMER_ID_BASE) as usize];
                        if t.installed {
                            t.running = false;
                            return true;
                        }
                    }
                    false
                });
                self.cpu.r[0] = if ok { 0 } else { (-2i32) as u32 };
                self.cpu.pc = return_pc;
            }
            // 0x0420: void Sleep(int milliseconds)
            0x0420 => {
                let ms = r4 as i32;
                if ms <= 0 {
                    self.cpu.r[0] = 0;
                    self.cpu.pc = return_pc;
                } else {
                    let wait_cycles = ((ms as u64) * (self.bus.cpg.cpu_hz() as u64)) / 1000;
                    let deadline_cycle = self.cpu.cycles.saturating_add(wait_cycles.max(1));
                    if let Some(h) = self.hle.as_mut() {
                        h.wait = HleWait::Sleep {
                            deadline_cycle,
                            return_pc,
                        };
                    }
                    self.cpu.sleeping = true;
                }
            }

            // ---- Keyboard ----
            // 0x090F: int GetKey(unsigned int *keycode)
            0x090F => {
                // Real Casio OS GetKey always flushes VRAM to LCD before waiting for input.
                self.hle_flush_vram_to_lcd();
                if let Some(keycode) = self.hle_pop_getkey_code() {
                    if r4 != 0 {
                        let _ = self.bus.write32(r4, keycode);
                    }
                    self.cpu.r[0] = 1;
                    self.cpu.pc = return_pc;
                    if keycode == 30003 {
                        self.hle_maybe_invoke_quit_callback();
                    }
                } else {
                    if let Some(h) = self.hle.as_mut() {
                        h.wait = HleWait::GetKey {
                            out_ptr: r4,
                            return_pc,
                        };
                    }
                    self.cpu.sleeping = true;
                }
            }
            // 0x0247: int Bkey_GetKeyWait(int *code1, int *code2, int wait_type, int time, int menu, short *unused)
            0x0247 => {
                let wait_type = r6 as i32;
                let time_secs = r7 as i32;
                if let Some((row, col)) = self.hle.as_mut().and_then(|h| h.key_queue.pop_front()) {
                    let (c1, c2) = matrix_to_bkey_codes(row, col);
                    if r4 != 0 {
                        let _ = self.bus.write32(r4, c1);
                    }
                    if r5 != 0 {
                        let _ = self.bus.write32(r5, c2);
                    }
                    self.cpu.r[0] = 1; // KEYREP_KEYEVENT
                    self.cpu.pc = return_pc;
                } else if wait_type == 1 {
                    // KEYWAIT_HALTOFF_TIMEROFF: non-blocking poll
                    self.cpu.r[0] = 0; // KEYREP_NOEVENT
                    self.cpu.pc = return_pc;
                } else {
                    let deadline_cycle = if wait_type == 2 {
                        let secs = time_secs.max(0) as u64;
                        Some(
                            self.cpu
                                .cycles
                                .saturating_add(secs.saturating_mul(self.bus.cpg.cpu_hz() as u64)),
                        )
                    } else {
                        None
                    };
                    if let Some(h) = self.hle.as_mut() {
                        h.wait = HleWait::GetKeyWait {
                            code1_ptr: r4,
                            code2_ptr: r5,
                            wait_type,
                            deadline_cycle,
                            return_pc,
                        };
                    }
                    self.cpu.sleeping = true;
                }
            }

            // ---- System / MMU / Lifecycle ----
            // 0x03FA: Hmem_SetMMU(...) (HLE UTLB already maps add-in code + user RAM)
            0x03FA => {
                self.cpu.r[0] = 0;
                self.cpu.pc = return_pc;
            }
            // 0x0494: void CallbackAtQuitMainFunction(void (*callback)(void))
            0x0494 => {
                if let Some(h) = self.hle.as_mut() {
                    h.quit_callback = if r4 == 0 { None } else { Some(r4) };
                }
                self.cpu.r[0] = 0;
                self.cpu.pc = return_pc;
            }

            // ---- 3-pin Serial (SCIF0) ----
            // 0x040C: int Serial_ReadOneByte(unsigned char *result)
            0x040C => {
                let open = self.hle.as_ref().is_some_and(|h| h.serial_open);
                if !open {
                    self.cpu.r[0] = 3; // port closed
                } else if !self.bus.scif.rx_fifo.is_empty() {
                    let b = self.bus.scif.read8(0x14);
                    if r4 != 0 {
                        let _ = self.bus.write8(r4, b);
                    }
                    self.cpu.r[0] = 0;
                } else {
                    self.cpu.r[0] = 1; // no data
                }
                self.cpu.pc = return_pc;
            }
            // 0x040D: int Serial_ReadNBytes(unsigned char *dst, int max_size, short *actual_size)
            0x040D => {
                let open = self.hle.as_ref().is_some_and(|h| h.serial_open);
                if !open {
                    self.cpu.r[0] = 3;
                } else {
                    let max_n = (r5 as i32).clamp(0, 16) as usize;
                    let mut count = 0usize;
                    while count < max_n && !self.bus.scif.rx_fifo.is_empty() {
                        let b = self.bus.scif.read8(0x14);
                        if r4 != 0 {
                            let _ = self.bus.write8(r4.wrapping_add(count as u32), b);
                        }
                        count += 1;
                    }
                    if r6 != 0 {
                        let _ = self.bus.write16(r6, count as u16);
                    }
                    self.cpu.r[0] = if count > 0 { 0 } else { 1 };
                }
                self.cpu.pc = return_pc;
            }
            // 0x040E: int Serial_BufferedTransmitOneByte(unsigned char byte)
            0x040E => {
                let open = self.hle.as_ref().is_some_and(|h| h.serial_open);
                if !open {
                    self.cpu.r[0] = 3;
                } else if self.bus.scif.tx_fifo.len() >= 16 {
                    self.cpu.r[0] = 2; // TX buffer full
                } else {
                    self.bus.scif.write8(0x0C, r4 as u8);
                    self.cpu.r[0] = 0;
                }
                self.cpu.pc = return_pc;
            }
            // 0x040F: int Serial_BufferedTransmitNBytes(unsigned char *src, int size)
            0x040F => {
                let open = self.hle.as_ref().is_some_and(|h| h.serial_open);
                let size = r5 as i32;
                if !open {
                    self.cpu.r[0] = 3;
                } else if size < 0 {
                    self.cpu.r[0] = 1;
                } else if self.bus.scif.tx_fifo.len().saturating_add(size as usize) > 16 {
                    self.cpu.r[0] = 2; // not enough TX capacity
                } else {
                    for i in 0..(size as usize) {
                        let b = self.bus.read8(r4.wrapping_add(i as u32)).unwrap_or(0);
                        self.bus.scif.write8(0x0C, b);
                    }
                    self.cpu.r[0] = 0;
                }
                self.cpu.pc = return_pc;
            }
            // 0x0410: int Serial_DirectTransmitOneByte(unsigned char byte)
            0x0410 => {
                let open = self.hle.as_ref().is_some_and(|h| h.serial_open);
                if !open {
                    self.cpu.r[0] = 3;
                } else {
                    self.bus.scif.write8(0x0C, r4 as u8);
                    self.cpu.r[0] = 0;
                }
                self.cpu.pc = return_pc;
            }
            // 0x0411: int Serial_GetRxBufferSize(void) (Serial_PollRX)
            0x0411 => {
                self.cpu.r[0] = self.bus.scif.rx_fifo.len() as u32;
                self.cpu.pc = return_pc;
            }
            // 0x0412: int Serial_GetTxBufferFreeCapacity(void) (Serial_PollTX)
            0x0412 => {
                self.cpu.r[0] = 16u32.saturating_sub(self.bus.scif.tx_fifo.len() as u32);
                self.cpu.pc = return_pc;
            }
            // 0x0413: int Serial_ClearReceiveBuffer(void)
            0x0413 => {
                self.bus.scif.rx_fifo.clear();
                self.cpu.r[0] = 0;
                self.cpu.pc = return_pc;
            }
            // 0x0414: int Serial_ClearTransmitBuffer(void)
            0x0414 => {
                self.bus.scif.tx_fifo.clear();
                self.cpu.r[0] = 0;
                self.cpu.pc = return_pc;
            }
            // 0x0418: int Serial_Open(unsigned char *mode)
            0x0418 => {
                if let Some(h) = self.hle.as_mut() {
                    h.serial_open = true;
                }
                self.bus.cpg.mstpcr0 &= !(1 << 7); // Un-gate SCIF0 module clock
                self.bus.scif.write16(0x08, 0x0030); // TE | RE
                self.cpu.r[0] = 0;
                self.cpu.pc = return_pc;
            }
            // 0x0419: int Serial_Close(int mode)
            0x0419 => {
                if let Some(h) = self.hle.as_mut() {
                    h.serial_open = false;
                }
                if r4 == 1 {
                    self.bus.scif.rx_fifo.clear();
                    self.bus.scif.tx_fifo.clear();
                }
                self.bus.scif.write16(0x08, 0x0000);
                self.cpu.r[0] = 0;
                self.cpu.pc = return_pc;
            }
            // 0x0422: int Serial_Peek(int index, unsigned char *dst)
            0x0422 => {
                let open = self.hle.as_ref().is_some_and(|h| h.serial_open);
                if !open {
                    self.cpu.r[0] = 3;
                } else if let Some(&b) = self.bus.scif.rx_fifo.get(r4 as usize) {
                    if r5 != 0 {
                        let _ = self.bus.write8(r5, b);
                    }
                    self.cpu.r[0] = 0;
                } else {
                    self.cpu.r[0] = 1;
                }
                self.cpu.pc = return_pc;
            }
            // 0x0425: int Serial_IsOpen(void) (1 = open, 3 = closed)
            0x0425 => {
                let open = self.hle.as_ref().is_some_and(|h| h.serial_open);
                self.cpu.r[0] = if open { 1 } else { 3 };
                self.cpu.pc = return_pc;
            }

            // ---- Storage Memory (Bfile backed by fls0) ----
            // 0x0429: int Bfile_IdentifyDevice_OS(...)
            0x0429 => {
                self.cpu.r[0] = 0;
                self.cpu.pc = return_pc;
            }
            // 0x042C: int Bfile_OpenFile_OS(const FONTCHARACTER *filename, int mode, int mode2)
            0x042C => {
                let raw = read_utf16be_string(&mut self.bus, r4, 128);
                let result = self.hle_bfile_open(&raw, r5);
                self.cpu.r[0] = result as u32;
                self.cpu.pc = return_pc;
            }
            // 0x042D: int Bfile_CloseFile_OS(int handle)
            0x042D => {
                let result = self.hle_bfile_close(r4 as i32);
                self.cpu.r[0] = result as u32;
                self.cpu.pc = return_pc;
            }
            // 0x042E: int Bfile_GetMediaFree_OS(const FONTCHARACTER *device, int *free_bytes)
            0x042E => {
                let listing = fls0::list_files(&self.bus.flash);
                if r5 != 0 {
                    let _ = self.bus.write32(r5, listing.free_bytes as u32);
                }
                self.cpu.r[0] = 0;
                self.cpu.pc = return_pc;
            }
            // 0x042F: int Bfile_GetFileSize_OS(int handle)
            0x042F => {
                let handle = r4 as i32;
                let res = self
                    .hle
                    .as_ref()
                    .and_then(|h| h.open_files.get(&handle))
                    .map_or(-1i32, |f| f.data.len() as i32);
                self.cpu.r[0] = res as u32;
                self.cpu.pc = return_pc;
            }
            // 0x0431: int Bfile_SeekFile_OS(int handle, int pos) -> remaining bytes to EOF (`size - pos`)
            0x0431 => {
                let handle = r4 as i32;
                let pos = r5 as i32;
                let res = if pos < 0 {
                    -1
                } else if let Some(file) = self
                    .hle
                    .as_mut()
                    .and_then(|h| h.open_files.get_mut(&handle))
                {
                    let clamped = (pos as usize).min(file.data.len());
                    file.pos = clamped;
                    (file.data.len() - clamped) as i32
                } else {
                    -1
                };
                self.cpu.r[0] = res as u32;
                self.cpu.pc = return_pc;
            }
            // 0x0432: int Bfile_ReadFile_OS(int handle, void *buf, int size, int readpos)
            0x0432 => {
                let res = self.hle_bfile_read(r4 as i32, r5, r6 as i32, r7 as i32);
                self.cpu.r[0] = res as u32;
                self.cpu.pc = return_pc;
            }
            // 0x0434: int Bfile_CreateEntry_OS(const FONTCHARACTER *filename, int mode, int *size)
            0x0434 => {
                let raw = read_utf16be_string(&mut self.bus, r4, 128);
                let size = if r6 != 0 {
                    self.bus.read32(r6).unwrap_or(0) as usize
                } else {
                    0
                };
                let res = self.hle_bfile_create(&raw, r5, size);
                self.cpu.r[0] = res as u32;
                self.cpu.pc = return_pc;
            }
            // 0x0435: int Bfile_WriteFile_OS(int handle, const void *buf, int size)
            0x0435 => {
                let res = self.hle_bfile_write(r4 as i32, r5, r6 as i32);
                self.cpu.r[0] = res as u32;
                self.cpu.pc = return_pc;
            }
            // 0x0438: int Bfile_RenameEntry(const FONTCHARACTER *old_path, const FONTCHARACTER *new_path)
            0x0438 => {
                let old_raw = read_utf16be_string(&mut self.bus, r4, 128);
                let new_raw = read_utf16be_string(&mut self.bus, r5, 128);
                let res = self.hle_bfile_rename(&old_raw, &new_raw);
                self.cpu.r[0] = res as u32;
                self.cpu.pc = return_pc;
            }
            // 0x0439: int Bfile_DeleteEntry(const FONTCHARACTER *filename)
            0x0439 => {
                let raw = read_utf16be_string(&mut self.bus, r4, 128);
                let res = self.hle_bfile_delete(&raw);
                self.cpu.r[0] = res as u32;
                self.cpu.pc = return_pc;
            }
            // 0x043B: int Bfile_FindFirst(const FONTCHARACTER *pattern, int *find_handle, FONTCHARACTER *found_file, FILE_INFO *file_info)
            0x043B => {
                let pattern = read_utf16be_string(&mut self.bus, r4, 128);
                let res = self.hle_bfile_find_first(&pattern, r5, r6, r7);
                self.cpu.r[0] = res as u32;
                self.cpu.pc = return_pc;
            }
            // 0x043C: int Bfile_FindNext(int find_handle, FONTCHARACTER *found_file, FILE_INFO *file_info)
            0x043C => {
                let res = self.hle_bfile_find_next(r4 as i32, r5, r6);
                self.cpu.r[0] = res as u32;
                self.cpu.pc = return_pc;
            }
            // 0x043D: int Bfile_FindClose(int find_handle)
            0x043D => {
                let removed = self
                    .hle
                    .as_mut()
                    .and_then(|h| h.find_handles.remove(&(r4 as i32)))
                    .is_some();
                self.cpu.r[0] = if removed { 0 } else { (-1i32) as u32 };
                self.cpu.pc = return_pc;
            }

            // ---- Heap / Memory ----
            // 0x0ACC: void free(void *ptr)
            0x0ACC => {
                if let Some(h) = self.hle.as_mut() {
                    h.heap_free(r4);
                }
                self.cpu.r[0] = 0;
                self.cpu.pc = return_pc;
            }
            // 0x0ACD: void* malloc(size_t size)
            0x0ACD => {
                self.cpu.r[0] = self.hle.as_mut().map_or(0, |h| h.heap_alloc(r4));
                self.cpu.pc = return_pc;
            }
            // 0x0E6B: void* calloc(size_t nmemb, size_t size)
            0x0E6B => {
                let total = r4.saturating_mul(r5);
                let ptr = self.hle.as_mut().map_or(0, |h| h.heap_alloc(total));
                if ptr != 0 {
                    for off in 0..total {
                        let _ = self.bus.write8(ptr.wrapping_add(off), 0);
                    }
                }
                self.cpu.r[0] = ptr;
                self.cpu.pc = return_pc;
            }
            // 0x0E6C: void* memmove(void *dst, const void *src, size_t len)
            0x0E6C => {
                let len = r6.min(512 * 1024);
                let mut tmp = vec![0u8; len as usize];
                for (i, b) in tmp.iter_mut().enumerate() {
                    *b = self.bus.read8(r5.wrapping_add(i as u32)).unwrap_or(0);
                }
                for (i, &b) in tmp.iter().enumerate() {
                    let _ = self.bus.write8(r4.wrapping_add(i as u32), b);
                }
                self.cpu.r[0] = r4;
                self.cpu.pc = return_pc;
            }
            // 0x0E6D: void* realloc(void *ptr, size_t size)
            0x0E6D => {
                let ptr = r4;
                let new_size = r5;
                let res = if ptr == 0 {
                    self.hle.as_mut().map_or(0, |h| h.heap_alloc(new_size))
                } else if new_size == 0 {
                    if let Some(h) = self.hle.as_mut() {
                        h.heap_free(ptr);
                    }
                    0
                } else if let Some(old_size) =
                    self.hle.as_ref().and_then(|h| h.heap_block_size(ptr))
                {
                    if new_size <= old_size {
                        ptr
                    } else {
                        let new_ptr = self.hle.as_mut().map_or(0, |h| h.heap_alloc(new_size));
                        if new_ptr != 0 {
                            for i in 0..old_size {
                                let b = self.bus.read8(ptr.wrapping_add(i)).unwrap_or(0);
                                let _ = self.bus.write8(new_ptr.wrapping_add(i), b);
                            }
                            if let Some(h) = self.hle.as_mut() {
                                h.heap_free(ptr);
                            }
                        }
                        new_ptr
                    }
                } else {
                    0
                };
                self.cpu.r[0] = res;
                self.cpu.pc = return_pc;
            }

            // ---- Unhandled syscall: log and return 0 safely ----
            _ => {
                if let Some(h) = self.hle.as_mut() {
                    *h.unhandled_syscalls.entry(id).or_insert(0) += 1;
                }
                self.cpu.r[0] = 0;
                self.cpu.pc = return_pc;
            }
        }
    }

    fn hle_bfile_open(&mut self, raw_path: &str, mode: u32) -> i32 {
        let Some(name) = parse_bfile_name(raw_path) else {
            return -1;
        };
        let norm = name.to_ascii_uppercase();
        let data = match fls0::read_file(&self.bus.flash, &name) {
            Ok(bytes) => bytes,
            Err(_) => {
                let is_empty = self
                    .hle
                    .as_ref()
                    .is_some_and(|h| h.empty_files.contains(&norm));
                if is_empty {
                    Vec::new()
                } else {
                    return -1; // ENTRY_NOT_FOUND
                }
            }
        };
        let Some(h) = self.hle.as_mut() else {
            return -1;
        };
        if h.open_files.len() >= HLE_MAX_OPEN_FILES {
            return -1;
        }
        let handle = h.next_file_handle;
        h.next_file_handle += 1;
        // Casio OS `Bfile_WriteFile_OS` allows writes on any valid open handle (verified against
        // real fx-9860GII OS 02.09 ROM across modes 0x00, 0x01, 0x03, and 0x80).
        let _ = mode;
        let writable = true;
        h.open_files.insert(
            handle,
            OpenFile {
                name: norm,
                data,
                pos: 0,
                writable,
                dirty: false,
            },
        );
        handle
    }

    fn hle_bfile_close(&mut self, handle: i32) -> i32 {
        let Some(file) = self.hle.as_mut().and_then(|h| h.open_files.remove(&handle)) else {
            return -1;
        };
        if file.dirty && !file.data.is_empty() {
            if fls0::write_file(
                &mut self.bus.flash,
                &mut self.bus.flash_dirty_sectors,
                &file.name,
                &file.data,
            )
            .is_err()
            {
                return -1;
            }
            if let Some(h) = self.hle.as_mut() {
                h.empty_files.remove(&file.name);
            }
        }
        0
    }

    fn hle_bfile_create(&mut self, raw_path: &str, mode: u32, size: usize) -> i32 {
        // mode == 1: CREATEMODE_FILE; mode == 5: CREATEMODE_FOLDER (no-op success for root)
        if mode == 5 {
            return 0;
        }
        let Some(name) = parse_bfile_name(raw_path) else {
            return -1;
        };
        if size > HLE_MAX_OPEN_FILE_BYTES {
            return -1;
        }
        let norm = name.to_ascii_uppercase();
        if fls0::read_file(&self.bus.flash, &norm).is_ok()
            || self
                .hle
                .as_ref()
                .is_some_and(|h| h.empty_files.contains(&norm))
        {
            return -13; // IML_FILE_ALREADY_EXISTS
        }
        if size == 0 {
            let _ = fls0::delete_file(
                &mut self.bus.flash,
                &mut self.bus.flash_dirty_sectors,
                &norm,
            );
            if let Some(h) = self.hle.as_mut() {
                h.empty_files.insert(norm);
            }
            return 0;
        }
        let zeros = vec![0u8; size];
        match fls0::write_file(
            &mut self.bus.flash,
            &mut self.bus.flash_dirty_sectors,
            &norm,
            &zeros,
        ) {
            Ok(_) => {
                if let Some(h) = self.hle.as_mut() {
                    h.empty_files.remove(&norm);
                }
                0
            }
            Err(_) => -1,
        }
    }

    fn hle_bfile_read(&mut self, handle: i32, buf_ptr: u32, size: i32, readpos: i32) -> i32 {
        if size < 0 {
            return -1;
        }
        let slice = {
            let Some(file) = self
                .hle
                .as_mut()
                .and_then(|h| h.open_files.get_mut(&handle))
            else {
                return -1;
            };
            let pos = if readpos >= 0 {
                readpos as usize
            } else {
                file.pos
            };
            if pos >= file.data.len() {
                return 0;
            }
            let count = (size as usize).min(file.data.len() - pos);
            file.pos = pos + count;
            file.data[pos..pos + count].to_vec()
        };
        for (i, &b) in slice.iter().enumerate() {
            let _ = self.bus.write8(buf_ptr.wrapping_add(i as u32), b);
        }
        slice.len() as i32
    }

    fn hle_bfile_write(&mut self, handle: i32, buf_ptr: u32, size: i32) -> i32 {
        if !(0..=HLE_MAX_OPEN_FILE_BYTES as i32).contains(&size) {
            return -1;
        }
        let mut bytes = vec![0u8; size as usize];
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = self.bus.read8(buf_ptr.wrapping_add(i as u32)).unwrap_or(0);
        }
        let flush_info = {
            let Some(file) = self
                .hle
                .as_mut()
                .and_then(|h| h.open_files.get_mut(&handle))
            else {
                return -1;
            };
            if !file.writable {
                return -1;
            }
            let end = file.pos.saturating_add(bytes.len());
            if end > HLE_MAX_OPEN_FILE_BYTES {
                return -1;
            }
            if end > file.data.len() {
                file.data.resize(end, 0);
            }
            file.data[file.pos..end].copy_from_slice(&bytes);
            file.pos = end;
            file.dirty = true;
            (file.name.clone(), file.data.clone())
        };
        if !flush_info.1.is_empty() {
            // Persist eagerly so fls0 stays up to date even before close
            if fls0::write_file(
                &mut self.bus.flash,
                &mut self.bus.flash_dirty_sectors,
                &flush_info.0,
                &flush_info.1,
            )
            .is_err()
            {
                return -1;
            }
            if let Some(h) = self.hle.as_mut() {
                h.empty_files.remove(&flush_info.0);
                if let Some(file) = h.open_files.get_mut(&handle) {
                    file.dirty = false;
                }
            }
        }
        bytes.len() as i32
    }

    fn hle_bfile_rename(&mut self, old_raw: &str, new_raw: &str) -> i32 {
        let (Some(old_name), Some(new_name)) =
            (parse_bfile_name(old_raw), parse_bfile_name(new_raw))
        else {
            return -1;
        };
        let old_norm = old_name.to_ascii_uppercase();
        let new_norm = new_name.to_ascii_uppercase();
        if old_norm == new_norm {
            return 0;
        }
        if let Ok(data) = fls0::read_file(&self.bus.flash, &old_norm) {
            if fls0::write_file(
                &mut self.bus.flash,
                &mut self.bus.flash_dirty_sectors,
                &new_norm,
                &data,
            )
            .is_err()
            {
                return -1;
            }
            let _ = fls0::delete_file(
                &mut self.bus.flash,
                &mut self.bus.flash_dirty_sectors,
                &old_norm,
            );
            if let Some(h) = self.hle.as_mut() {
                h.empty_files.remove(&old_norm);
                h.empty_files.remove(&new_norm);
            }
            return 0;
        }
        if let Some(h) = self.hle.as_mut()
            && h.empty_files.remove(&old_norm)
        {
            let _ = fls0::delete_file(
                &mut self.bus.flash,
                &mut self.bus.flash_dirty_sectors,
                &new_norm,
            );
            h.empty_files.insert(new_norm);
            return 0;
        }
        -1
    }

    fn hle_bfile_delete(&mut self, raw_path: &str) -> i32 {
        let Some(name) = parse_bfile_name(raw_path) else {
            return -1;
        };
        let norm = name.to_ascii_uppercase();
        let removed_empty = self
            .hle
            .as_mut()
            .is_some_and(|h| h.empty_files.remove(&norm));
        match fls0::delete_file(
            &mut self.bus.flash,
            &mut self.bus.flash_dirty_sectors,
            &norm,
        ) {
            Ok(true) => 0,
            _ if removed_empty => 0,
            _ => -1,
        }
    }

    fn hle_bfile_find_first(
        &mut self,
        pattern: &str,
        handle_out_ptr: u32,
        found_name_ptr: u32,
        file_info_ptr: u32,
    ) -> i32 {
        let Some(pat_name) = parse_bfile_name(pattern) else {
            return -1;
        };
        let listing = fls0::list_files(&self.bus.flash);
        let mut entries: Vec<(String, usize)> = listing
            .files
            .into_iter()
            .filter(|f| f.folder.is_none() && wildcard_match(&pat_name, &f.name))
            .map(|f| (f.name, f.size))
            .collect();
        if let Some(h) = self.hle.as_ref() {
            for name in &h.empty_files {
                if wildcard_match(&pat_name, name)
                    && !entries.iter().any(|(n, _)| n.eq_ignore_ascii_case(name))
                {
                    entries.push((name.clone(), 0));
                }
            }
        }
        if entries.is_empty() {
            return -16; // FILE_NOT_FOUND
        }
        let first = entries[0].clone();
        let Some(h) = self.hle.as_mut() else {
            return -1;
        };
        if h.find_handles.len() >= HLE_MAX_FIND_HANDLES {
            return -1;
        }
        let handle = h.next_find_handle;
        h.next_find_handle += 1;
        h.find_handles
            .insert(handle, FindHandle { entries, index: 1 });

        if handle_out_ptr != 0 {
            let _ = self.bus.write32(handle_out_ptr, handle as u32);
        }
        write_find_result(
            &mut self.bus,
            found_name_ptr,
            file_info_ptr,
            &first.0,
            first.1,
        );
        0
    }

    fn hle_bfile_find_next(
        &mut self,
        find_handle: i32,
        found_name_ptr: u32,
        file_info_ptr: u32,
    ) -> i32 {
        let next = self.hle.as_mut().and_then(|h| {
            let fh = h.find_handles.get_mut(&find_handle)?;
            if fh.index < fh.entries.len() {
                let item = fh.entries[fh.index].clone();
                fh.index += 1;
                Some(item)
            } else {
                None
            }
        });
        let Some((name, size)) = next else {
            return -16; // no more files
        };
        write_find_result(&mut self.bus, found_name_ptr, file_info_ptr, &name, size);
        0
    }
}

fn write_flash_u16(flash: &mut [u8], offset: usize, val: u16) {
    let bytes = val.to_be_bytes();
    flash[offset] = bytes[0];
    flash[offset + 1] = bytes[1];
}

fn savedisp_slot_addr(num: u32) -> Option<u32> {
    if (1..=HLE_SAVEDISP_SLOTS).contains(&num) {
        Some(HLE_SAVEDISP_BASE + (num - 1) * HLE_VRAM_BYTES)
    } else {
        None
    }
}

fn read_c_string(bus: &mut Bus, addr: u32, max_len: usize) -> String {
    let mut out = String::new();
    for i in 0..max_len {
        let b = bus.read8(addr.wrapping_add(i as u32)).unwrap_or(0);
        if b == 0 {
            break;
        }
        out.push(b as char);
    }
    out
}

fn read_utf16be_string(bus: &mut Bus, addr: u32, max_chars: usize) -> String {
    let mut units = Vec::new();
    for i in 0..max_chars {
        let u = bus.read16(addr.wrapping_add((i * 2) as u32)).unwrap_or(0);
        if u == 0 {
            break;
        }
        units.push(u);
    }
    String::from_utf16_lossy(&units)
}

fn write_find_result(bus: &mut Bus, name_ptr: u32, info_ptr: u32, name: &str, size: usize) {
    if name_ptr != 0 {
        for (i, u) in name.encode_utf16().chain(std::iter::once(0u16)).enumerate() {
            let _ = bus.write16(name_ptr.wrapping_add((i * 2) as u32), u);
        }
    }
    if info_ptr != 0 {
        // FILE_INFO: u16 id, u16 type (1=file), u32 fsize (allocated flash size incl. 64B header),
        // u32 dsize (file data size), u32 property, u32 address
        let _ = bus.write16(info_ptr, 0);
        let _ = bus.write16(info_ptr.wrapping_add(2), 1);
        let _ = bus.write32(info_ptr.wrapping_add(4), (size + 64) as u32);
        let _ = bus.write32(info_ptr.wrapping_add(8), size as u32);
        let _ = bus.write32(info_ptr.wrapping_add(12), 0);
        let _ = bus.write32(info_ptr.wrapping_add(16), 0);
    }
}

/// Extracts the normalized filename from a Casio `Bfile` path such as `\\fls0\FOO.BIN`.
fn parse_bfile_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let rest = if let Some(after) = trimmed.strip_prefix("\\\\") {
        // Skip device name (e.g., `fls0\`)
        after.split_once('\\').map_or(after, |(_, tail)| tail)
    } else {
        trimmed.trim_start_matches('\\')
    };
    let leaf = rest.rsplit('\\').next().unwrap_or("").trim();
    if leaf.is_empty() {
        None
    } else {
        Some(leaf.to_string())
    }
}

/// Case-insensitive `*` / `?` wildcard matcher for `Bfile_FindFirst`.
fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_ascii_uppercase().chars().collect();
    let t: Vec<char> = text.to_ascii_uppercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Translates SH7305 KEYSC `(row, col)` to Casio `Bkey_GetKeyWait` `(code1=col+1, code2=row+1)`.
fn matrix_to_bkey_codes(row: u8, col: u8) -> (u32, u32) {
    if (row, col) == (0, 0) {
        (1, 1) // AC/ON
    } else {
        ((col as u32) + 1, (row as u32) + 1)
    }
}

/// Translates SH7305 KEYSC `(row, col)` + modifiers to standard Casio `keybios.h` `GetKey` keycodes.
fn matrix_to_getkey_code(row: u8, col: u8, shift: bool, alpha: bool) -> u32 {
    if alpha {
        let ch = match (row, col) {
            (6, 6) => Some('A'),
            (6, 5) => Some('B'),
            (6, 4) => Some('C'),
            (6, 3) => Some('D'),
            (6, 2) => Some('E'),
            (6, 1) => Some('F'),
            (5, 6) => Some('G'),
            (5, 5) => Some('H'),
            (5, 4) => Some('I'),
            (5, 3) => Some('J'),
            (5, 2) => Some('K'),
            (5, 1) => Some('L'),
            (4, 6) => Some('M'),
            (4, 5) => Some('N'),
            (4, 4) => Some('O'),
            (3, 6) => Some('P'),
            (3, 5) => Some('Q'),
            (3, 4) => Some('R'),
            (3, 3) => Some('S'),
            (3, 2) => Some('T'),
            (2, 6) => Some('U'),
            (2, 5) => Some('V'),
            (2, 4) => Some('W'),
            (2, 3) => Some('X'),
            (2, 2) => Some('Y'),
            (1, 6) => Some('Z'),
            (1, 5) => Some(' '),
            (1, 4) => Some('"'),
            _ => None,
        };
        if let Some(c) = ch {
            return c as u32;
        }
    }
    if shift {
        match (row, col) {
            (7, 3) => return 30029, // KEY_CTRL_QUIT
            (8, 3) => return 30037, // KEY_CTRL_SETUP
            (8, 4) => return 30028, // KEY_CTRL_PRGM
            (4, 3) => return 30026, // KEY_CTRL_INS
            (8, 1) => return 30022, // KEY_CTRL_PAGEUP
            (7, 2) => return 30024, // KEY_CTRL_PAGEDOWN
            (4, 6) => return 30029, // KEY_CTRL_CAPTURE
            (4, 5) => return 30030, // KEY_CTRL_CLIP
            (4, 4) => return 30031, // KEY_CTRL_PASTE
            (3, 6) => return 30032, // KEY_CTRL_CATALOG
            (2, 3) => return b'[' as u32,
            (2, 2) => return b']' as u32,
            (3, 3) => return b'{' as u32,
            (3, 2) => return b'}' as u32,
            (1, 5) => return b'=' as u32,
            (1, 4) => return 0xD0, // KEY_CHAR_PI
            _ => {}
        }
    }
    match (row, col) {
        // Function keys
        (9, 6) => 30009, // KEY_CTRL_F1
        (9, 5) => 30010, // KEY_CTRL_F2
        (9, 4) => 30011, // KEY_CTRL_F3
        (9, 3) => 30012, // KEY_CTRL_F4
        (9, 2) => 30013, // KEY_CTRL_F5
        (9, 1) => 30014, // KEY_CTRL_F6
        // Control & navigation
        (8, 6) => 30006, // KEY_CTRL_SHIFT
        (8, 5) => 30008, // KEY_CTRL_OPTN
        (8, 4) => 30016, // KEY_CTRL_VARS
        (8, 3) => 30003, // KEY_CTRL_MENU
        (8, 1) => 30018, // KEY_CTRL_UP
        (8, 2) => 30020, // KEY_CTRL_LEFT
        (7, 6) => 30007, // KEY_CTRL_ALPHA
        (7, 3) => 30002, // KEY_CTRL_EXIT
        (7, 2) => 30023, // KEY_CTRL_DOWN
        (7, 1) => 30021, // KEY_CTRL_RIGHT
        (6, 6) => 30001, // KEY_CTRL_XTT
        (5, 5) => 30017, // KEY_CTRL_FD
        (4, 3) => 30025, // KEY_CTRL_DEL
        (0, 0) => 30015, // KEY_CTRL_AC
        (1, 2) => 30004, // KEY_CTRL_EXE
        // Digits & operators
        (1, 6) => b'0' as u32,
        (2, 6) => b'1' as u32,
        (2, 5) => b'2' as u32,
        (2, 4) => b'3' as u32,
        (3, 6) => b'4' as u32,
        (3, 5) => b'5' as u32,
        (3, 4) => b'6' as u32,
        (4, 6) => b'7' as u32,
        (4, 5) => b'8' as u32,
        (4, 4) => b'9' as u32,
        (1, 5) => b'.' as u32,
        (1, 4) => 0x0F, // KEY_CHAR_EXP
        (1, 3) => 0x87, // KEY_CHAR_PMINUS
        (2, 3) => 0x89, // KEY_CHAR_PLUS
        (2, 2) => 0x99, // KEY_CHAR_MINUS
        (3, 3) => 0xA9, // KEY_CHAR_MULT
        (3, 2) => 0xB9, // KEY_CHAR_DIV
        (5, 6) => 0xBB, // KEY_CHAR_FRAC
        (5, 4) => b'(' as u32,
        (5, 3) => b')' as u32,
        (5, 2) => b',' as u32,
        (5, 1) => 0x0E, // KEY_CHAR_STORE
        (6, 5) => 0x95, // KEY_CHAR_LOG
        (6, 4) => 0x85, // KEY_CHAR_LN
        (6, 3) => 0x81, // KEY_CHAR_SIN
        (6, 2) => 0x82, // KEY_CHAR_COS
        (6, 1) => 0x83, // KEY_CHAR_TAN
        (7, 5) => 0x8B, // KEY_CHAR_SQUARE
        (7, 4) => 0xA8, // KEY_CHAR_POW
        _ => ((col as u32) + 1) * 10 + (row as u32),
    }
}

/// Draws a clean-room 5×7 printable ASCII glyph inside a 6×8 cell in HLE VRAM (`HLE_VRAM_ADDR`),
/// clearing the trailing column/row so overwriting previous text leaves no stray pixels.
fn draw_glyph_5x7_to_vram(bus: &mut Bus, x0: usize, y0: usize, ch: char, invert: bool) {
    let g = glyph_5x7(ch);
    for (dy, row_bits) in g.iter().copied().chain(std::iter::once(0)).enumerate() {
        let y = y0 + dy;
        if y >= LCD_HEIGHT {
            continue;
        }
        for dx in 0..6 {
            let x = x0 + dx;
            if x >= 128 {
                continue;
            }
            let on = dx < 5 && ((row_bits >> (4 - dx)) & 1) != 0;
            let pix = if invert { !on } else { on };
            let addr = HLE_VRAM_ADDR + (y * LCD_VISIBLE_COLS + (x >> 3)) as u32;
            let mask = 0x80u8 >> (x & 7);
            let cur = bus.read8(addr).unwrap_or(0);
            let next = if pix { cur | mask } else { cur & !mask };
            let _ = bus.write8(addr, next);
        }
    }
}

/// Clean-room 5×7 printable ASCII bitmap font (`0x20..=0x7E`, uppercase, lowercase, and punctuation).
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1E],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x13, 0x11, 0x11, 0x0E],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x0A, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        'a' => [0x00, 0x00, 0x0E, 0x01, 0x0F, 0x11, 0x0F],
        'b' => [0x10, 0x10, 0x1E, 0x11, 0x11, 0x11, 0x1E],
        'c' => [0x00, 0x00, 0x0E, 0x10, 0x10, 0x11, 0x0E],
        'd' => [0x01, 0x01, 0x0F, 0x11, 0x11, 0x11, 0x0F],
        'e' => [0x00, 0x00, 0x0E, 0x11, 0x1F, 0x10, 0x0E],
        'f' => [0x06, 0x08, 0x1C, 0x08, 0x08, 0x08, 0x08],
        'g' => [0x00, 0x0F, 0x11, 0x11, 0x0F, 0x01, 0x0E],
        'h' => [0x10, 0x10, 0x1E, 0x11, 0x11, 0x11, 0x11],
        'i' => [0x04, 0x00, 0x0C, 0x04, 0x04, 0x04, 0x0E],
        'j' => [0x02, 0x00, 0x06, 0x02, 0x02, 0x12, 0x0C],
        'k' => [0x10, 0x10, 0x12, 0x14, 0x18, 0x14, 0x12],
        'l' => [0x0C, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'm' => [0x00, 0x00, 0x1A, 0x15, 0x15, 0x15, 0x15],
        'n' => [0x00, 0x00, 0x1E, 0x11, 0x11, 0x11, 0x11],
        'o' => [0x00, 0x00, 0x0E, 0x11, 0x11, 0x11, 0x0E],
        'p' => [0x00, 0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10],
        'q' => [0x00, 0x0F, 0x11, 0x11, 0x0F, 0x01, 0x01],
        'r' => [0x00, 0x00, 0x16, 0x19, 0x10, 0x10, 0x10],
        's' => [0x00, 0x00, 0x0F, 0x10, 0x0E, 0x01, 0x1E],
        't' => [0x08, 0x08, 0x1E, 0x08, 0x08, 0x09, 0x06],
        'u' => [0x00, 0x00, 0x11, 0x11, 0x11, 0x13, 0x0D],
        'v' => [0x00, 0x00, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'w' => [0x00, 0x00, 0x11, 0x11, 0x15, 0x15, 0x0A],
        'x' => [0x00, 0x00, 0x11, 0x0A, 0x04, 0x0A, 0x11],
        'y' => [0x00, 0x11, 0x11, 0x11, 0x0F, 0x01, 0x0E],
        'z' => [0x00, 0x00, 0x1F, 0x02, 0x04, 0x08, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x0E, 0x11, 0x01, 0x06, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        '?' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x04, 0x04, 0x08],
        ':' => [0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x00],
        ';' => [0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x08],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        '=' => [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00],
        '*' => [0x00, 0x04, 0x15, 0x0E, 0x15, 0x04, 0x00],
        '/' => [0x01, 0x01, 0x02, 0x04, 0x08, 0x10, 0x10],
        '\\' => [0x10, 0x10, 0x08, 0x04, 0x02, 0x01, 0x01],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '[' => [0x0E, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0E],
        ']' => [0x0E, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0E],
        '{' => [0x06, 0x08, 0x08, 0x10, 0x08, 0x08, 0x06],
        '}' => [0x0C, 0x02, 0x02, 0x01, 0x02, 0x02, 0x0C],
        '<' => [0x02, 0x04, 0x08, 0x10, 0x08, 0x04, 0x02],
        '>' => [0x08, 0x04, 0x02, 0x01, 0x02, 0x04, 0x08],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        '"' => [0x0A, 0x0A, 0x00, 0x00, 0x00, 0x00, 0x00],
        '\'' => [0x04, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00],
        '`' => [0x08, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00],
        '#' => [0x0A, 0x0A, 0x1F, 0x0A, 0x1F, 0x0A, 0x0A],
        '$' => [0x04, 0x0F, 0x14, 0x0E, 0x05, 0x1E, 0x04],
        '%' => [0x19, 0x19, 0x02, 0x04, 0x08, 0x13, 0x13],
        '&' => [0x0C, 0x12, 0x14, 0x08, 0x15, 0x12, 0x0D],
        '^' => [0x04, 0x0A, 0x11, 0x00, 0x00, 0x00, 0x00],
        '|' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        '~' => [0x00, 0x00, 0x08, 0x15, 0x02, 0x00, 0x00],
        '@' => [0x0E, 0x11, 0x17, 0x15, 0x17, 0x10, 0x0E],
        _ => [0; 7],
    }
}

/// Packs raw SH-4A code bytes into a valid clean-room `.g1a` image (512-byte header + code)
/// with standard Casio OS header fields and checksum (`0x16..0x18`).
pub fn pack_minimal_g1a(internal_name: &[u8], code: &[u8]) -> Vec<u8> {
    let total_size = (0x200 + code.len()) as u32;
    let mut g1a = vec![0u8; total_size as usize];

    // Standard inverted 32-byte Casio `.g1a` header prefix
    let mut hdr = [0xFFu8; 32];
    hdr[0..8].copy_from_slice(b"USBPower");
    hdr[8..14].copy_from_slice(&[0xF3, 0x00, 0x10, 0x00, 0x10, 0x00]);
    hdr[0x0E] = total_size.wrapping_add(0x41) as u8;
    hdr[0x0F] = 0x01;
    hdr[16..20].copy_from_slice(&total_size.to_be_bytes());
    hdr[0x14] = total_size.wrapping_add(0xB8) as u8;
    for i in 0..32 {
        g1a[i] = hdr[i] ^ 0xFF;
    }

    let name_len = internal_name.len().min(10);
    g1a[0x20..0x20 + name_len].copy_from_slice(&internal_name[..name_len]);
    g1a[0x2B] = 0x01;
    g1a[0x30..0x3A].copy_from_slice(b"01.00.0000");
    g1a[0x3C..0x4A].copy_from_slice(b"2026.0101.0000");
    g1a[0x1F0..0x1F4].copy_from_slice(&total_size.to_be_bytes());
    g1a[0x200..].copy_from_slice(code);

    // G1A header checksum at 0x16..0x18 (inverted 16-bit BE sum of 8 words at 0x300..0x310)
    if g1a.len() >= 0x310 {
        let sum: u16 = (0x300..0x310).step_by(2).fold(0u16, |acc, off| {
            acc.wrapping_add(u16::from_be_bytes([g1a[off], g1a[off + 1]]))
        });
        let raw_cksum = (!sum).to_be_bytes();
        g1a[0x16] = raw_cksum[0];
        g1a[0x17] = raw_cksum[1];
    }
    g1a
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::asm::Asm;

    /// Emits a call to a Casio OS syscall (`r0 = id; jsr @0x8001_0070`).
    fn emit_syscall(a: &mut Asm, id: u32) {
        a.mov_l_lit(2, CASIO_SYSCALL_DISPATCH);
        a.mov_l_lit(0, id);
        a.jsr(2);
        a.nop();
    }

    #[test]
    fn hle_g1a_vram_print_savedisp_and_clean_exit() {
        let mut a = Asm::new_auto_flush();
        a.sts_l_pr_push(15);

        // Clear VRAM, set cursor (1, 1), Print("HI"), SaveDisp(1), Clear, RestoreDisp(1), PutDisp_DD
        emit_syscall(&mut a, 0x0143); // Bdisp_AllClr_VRAM
        a.mov_imm(4, 1);
        a.mov_imm(5, 1);
        emit_syscall(&mut a, 0x0138); // Cursor_SetPosition(1, 1)
        a.mov_l_label(4, "hello_str");
        emit_syscall(&mut a, 0x013C); // Print("HI")
        a.mov_imm(4, 1);
        emit_syscall(&mut a, 0x0153); // SaveDisp(1)
        emit_syscall(&mut a, 0x0143); // Bdisp_AllClr_VRAM
        a.mov_imm(4, 1);
        emit_syscall(&mut a, 0x0154); // RestoreDisp(1)
        emit_syscall(&mut a, 0x0028); // Bdisp_PutDisp_DD

        a.lds_l_pr_pop(15);
        a.rts();
        a.nop();
        a.flush_lits_raw();
        a.label("hello_str");
        a.emit_bytes_aligned(b"HI\0");

        let g1a = pack_minimal_g1a(b"@HLETEST", &a.finish(G1A_ENTRY_VADDR));
        let mut m = Machine::new();
        let meta = m.load_g1a(&g1a).expect("load_g1a should succeed");
        assert_eq!(meta.internal_name, "@HLETEST");
        assert!(m.is_hle_mode());

        m.step_cycles(50_000);
        assert!(
            m.cpu.halted,
            "returning from AddIn_main should halt cleanly"
        );
        assert!(m.hle.as_ref().unwrap().exited);
        assert!(m.hle.as_ref().unwrap().unhandled_syscalls.is_empty());

        let mut fb = [0u8; 1024];
        m.copy_framebuffer(&mut fb);
        let lit: u32 = fb.iter().map(|b| b.count_ones()).sum();
        assert!(
            lit > 10,
            "Print(\"HI\") + RestoreDisp + PutDisp_DD should draw visible pixels"
        );

        // Machine::reset() must cleanly restart the loaded .g1a
        m.reset();
        assert!(m.is_hle_mode());
        assert!(!m.cpu.halted);
        assert_eq!(m.cpu.pc, G1A_ENTRY_VADDR);
    }

    #[test]
    fn hle_g1a_getkey_and_bkey_getkeywait() {
        let mut a = Asm::new_auto_flush();
        a.sts_l_pr_push(15);
        // Out buffer in user RAM at 0x0810_0100:
        //   +0x00: GetKey result
        //   +0x04: Bkey poll ret
        //   +0x08: Bkey timeout ret
        //   +0x0C: Bkey key ret
        //   +0x10: Bkey code1
        //   +0x14: Bkey code2
        a.mov_l_lit(10, 0x0810_0100);

        // 1. GetKey(&out[0])
        a.mov_reg(10, 4);
        emit_syscall(&mut a, 0x090F);

        // 2. Bkey_GetKeyWait(&code1, &code2, KEYWAIT_HALTOFF_TIMEROFF=1, 0, 0, NULL) -> expect 0
        a.mov_reg(10, 4);
        a.add_imm(4, 0x10);
        a.mov_reg(10, 5);
        a.add_imm(5, 0x14);
        a.mov_imm(6, 1); // non-blocking poll
        a.mov_imm(7, 0);
        emit_syscall(&mut a, 0x0247);
        a.mov_l_store_disp(0, 10, 1); // +0x04

        // 3. Bkey_GetKeyWait(..., KEYWAIT_HALTON_TIMERON=2, timeout=1s) -> expect 2 (timeout)
        a.mov_reg(10, 4);
        a.add_imm(4, 0x10);
        a.mov_reg(10, 5);
        a.add_imm(5, 0x14);
        a.mov_imm(6, 2); // timed wait
        a.mov_imm(7, 1); // 1 second
        emit_syscall(&mut a, 0x0247);
        a.mov_l_store_disp(0, 10, 2); // +0x08

        // 4. Bkey_GetKeyWait(..., KEYWAIT_HALTON_TIMEROFF=0) -> expect 1 (key event)
        a.mov_reg(10, 4);
        a.add_imm(4, 0x10);
        a.mov_reg(10, 5);
        a.add_imm(5, 0x14);
        a.mov_imm(6, 0);
        a.mov_imm(7, 0);
        emit_syscall(&mut a, 0x0247);
        a.mov_l_store_disp(0, 10, 3); // +0x0C

        a.lds_l_pr_pop(15);
        a.rts();
        a.nop();

        let g1a = pack_minimal_g1a(b"@KEYS", &a.finish(G1A_ENTRY_VADDR));
        let mut m = Machine::new();
        m.load_g1a(&g1a).unwrap();

        // Advance until blocked in GetKey
        m.step_cycles(10_000);
        assert!(m.cpu.sleeping);
        assert!(matches!(
            m.hle.as_ref().unwrap().wait,
            HleWait::GetKey { .. }
        ));

        // Press EXE (row=1, col=2 -> KEY_CTRL_EXE = 30004)
        m.set_key(1, 2, true);
        m.step_cycles(10_000);
        m.set_key(1, 2, false);
        assert_eq!(m.bus.read32(0x0810_0100).unwrap(), 30004);
        // Non-blocking poll returned 0, now blocked in 1-second timed wait
        assert_eq!(m.bus.read32(0x0810_0104).unwrap(), 0);
        assert!(m.cpu.sleeping);

        // Advance 1 full second -> Bkey_GetKeyWait times out (returns 2), then blocks in wait #4
        let one_sec = m.cpu_hz();
        m.step_cycles(one_sec + 10_000);
        assert_eq!(m.bus.read32(0x0810_0108).unwrap(), 2);
        assert!(m.cpu.sleeping);

        // Press F1 (row=9, col=6 -> code1 = 7, code2 = 10)
        m.set_key(9, 6, true);
        m.step_cycles(10_000);
        assert!(m.cpu.halted);
        assert_eq!(m.bus.read32(0x0810_010C).unwrap(), 1);
        assert_eq!(m.bus.read32(0x0810_0110).unwrap(), 7);
        assert_eq!(m.bus.read32(0x0810_0114).unwrap(), 10);
    }

    #[test]
    fn hle_g1a_rtc_sleep_and_software_timer_callback() {
        let mut a = Asm::new_auto_flush();
        a.sts_l_pr_push(15);
        // Output struct at 0x0810_0200:
        //   +0x00: timer callback counter
        //   +0x04: ticks before Sleep(50)
        //   +0x08: ticks after Sleep(50)
        //   +0x0C: RTC_HasElapsed_ms(start, 40) -> expect 1
        a.mov_l_lit(10, 0x0810_0200);
        a.mov_imm(0, 0);
        a.mov_l_store(0, 10);

        // Install & start timer (id=0 auto-assign, handler=timer_cb, period=10ms)
        a.mov_imm(4, 0);
        a.mov_l_label(5, "timer_cb");
        a.mov_imm(6, 10);
        emit_syscall(&mut a, 0x0118); // Timer_Install
        a.mov_reg(0, 11); // save timer id
        a.mov_reg(11, 4);
        emit_syscall(&mut a, 0x011A); // Timer_Start

        // Record start RTC ticks
        emit_syscall(&mut a, 0x003B); // RTC_GetTicks
        a.mov_reg(0, 12);
        a.mov_l_store_disp(0, 10, 1);

        // Sleep(50 ms) — timer callback should fire ~5 times while sleeping!
        a.mov_imm(4, 50);
        emit_syscall(&mut a, 0x0420); // Sleep(50)

        // Stop & deinstall timer
        a.mov_reg(11, 4);
        emit_syscall(&mut a, 0x011B); // Timer_Stop
        a.mov_reg(11, 4);
        emit_syscall(&mut a, 0x0119); // Timer_Deinstall

        // Record end RTC ticks & RTC_HasElapsed_ms(start, 40)
        emit_syscall(&mut a, 0x003B);
        a.mov_l_store_disp(0, 10, 2);
        a.mov_reg(12, 4);
        a.mov_imm(5, 40);
        emit_syscall(&mut a, 0x003C);
        a.mov_l_store_disp(0, 10, 3);

        a.lds_l_pr_pop(15);
        a.rts();
        a.nop();

        // SH-4A timer callback: increments u32 at 0x0810_0200
        a.flush_lits_raw();
        a.label("timer_cb");
        a.mov_l_lit(1, 0x0810_0200);
        a.mov_l_load(1, 0);
        a.add_imm(0, 1);
        a.mov_l_store(0, 1);
        a.rts();
        a.nop();

        let g1a = pack_minimal_g1a(b"@TIMER", &a.finish(G1A_ENTRY_VADDR));
        let mut m = Machine::new();
        m.load_g1a(&g1a).unwrap();

        // Run ~100 ms of emulated time
        let budget = m.cpu_hz() / 10;
        m.step_cycles(budget);
        assert!(
            m.cpu.halted,
            "add-in should finish Sleep(50) and exit cleanly"
        );

        let cb_hits = m.bus.read32(0x0810_0200).unwrap();
        let t0 = m.bus.read32(0x0810_0204).unwrap();
        let t1 = m.bus.read32(0x0810_0208).unwrap();
        let elapsed_ok = m.bus.read32(0x0810_020C).unwrap();
        assert!(
            (4..=6).contains(&cb_hits),
            "10ms timer during 50ms sleep should fire ~5 times, got {cb_hits}"
        );
        assert!(
            t1 > t0,
            "RTC_GetTicks must advance during Sleep (t0={t0}, t1={t1})"
        );
        assert_eq!(
            elapsed_ok, 1,
            "RTC_HasElapsed_ms(start, 40) should be 1 after 50ms sleep"
        );
    }

    #[test]
    fn hle_g1a_bfile_and_heap_roundtrip() {
        let mut a = Asm::new_auto_flush();
        a.sts_l_pr_push(15);
        // Results at 0x0810_0300:
        //   +0x00: malloc ptr
        //   +0x04: calloc ptr
        //   +0x08: file size
        //   +0x0C: first 4 bytes read back (0xCAFE_BABE)
        //   +0x10: free media bytes
        //   +0x14: Bfile_FindFirst return (0 = found)
        a.mov_l_lit(10, 0x0810_0300);

        // malloc(64), write 0xCAFE_BABE, calloc(1, 64), memmove(calloc, malloc, 4)
        a.mov_imm(4, 64);
        emit_syscall(&mut a, 0x0ACD); // malloc
        a.mov_reg(0, 11);
        a.mov_l_store_disp(0, 10, 0);
        a.mov_l_lit(1, 0xCAFE_BABE);
        a.mov_l_store(1, 11);

        a.mov_imm(4, 1);
        a.mov_imm(5, 64);
        emit_syscall(&mut a, 0x0E6B); // calloc
        a.mov_reg(0, 12);
        a.mov_l_store_disp(0, 10, 1);

        a.mov_reg(12, 4);
        a.mov_reg(11, 5);
        a.mov_imm(6, 4);
        emit_syscall(&mut a, 0x0E6C); // memmove

        // Create \\fls0\TEST.BIN (size 4), open write, write 4 bytes, close
        a.mov_l_lit(6, 0x0810_0340);
        a.mov_imm(0, 4);
        a.mov_l_store(0, 6);
        a.mov_l_label(4, "file_path");
        a.mov_imm(5, 1); // CREATEMODE_FILE
        emit_syscall(&mut a, 0x0434); // Bfile_CreateEntry_OS

        a.mov_l_label(4, "file_path");
        a.mov_imm(5, 2); // WRITE
        a.mov_imm(6, 0);
        emit_syscall(&mut a, 0x042C); // Bfile_OpenFile_OS
        a.mov_reg(0, 13);

        a.mov_reg(13, 4);
        a.mov_reg(12, 5);
        a.mov_imm(6, 4);
        emit_syscall(&mut a, 0x0435); // Bfile_WriteFile_OS

        a.mov_reg(13, 4);
        emit_syscall(&mut a, 0x042D); // Bfile_CloseFile_OS

        // Open read, get size, read back into 0x0810_030C, close
        a.mov_l_label(4, "file_path");
        a.mov_imm(5, 0); // READ
        a.mov_imm(6, 0);
        emit_syscall(&mut a, 0x042C);
        a.mov_reg(0, 13);

        a.mov_reg(13, 4);
        emit_syscall(&mut a, 0x042F); // Bfile_GetFileSize_OS
        a.mov_l_store_disp(0, 10, 2);

        a.mov_reg(13, 4);
        a.mov_reg(10, 5);
        a.add_imm(5, 0x0C);
        a.mov_imm(6, 4);
        a.mov_imm(7, 0);
        emit_syscall(&mut a, 0x0432); // Bfile_ReadFile_OS

        a.mov_reg(13, 4);
        emit_syscall(&mut a, 0x042D);

        // Bfile_GetMediaFree_OS -> 0x0810_0310
        a.mov_l_label(4, "file_path");
        a.mov_reg(10, 5);
        a.add_imm(5, 0x10);
        emit_syscall(&mut a, 0x042E);

        // Bfile_FindFirst("\\fls0\*.BIN", &fhandle, found_name, file_info) -> 0x0810_0314
        a.mov_l_label(4, "find_pat");
        a.mov_l_lit(5, 0x0810_0360);
        a.mov_l_lit(6, 0x0810_0380);
        a.mov_l_lit(7, 0x0810_03C0);
        emit_syscall(&mut a, 0x043B);
        a.mov_l_store_disp(0, 10, 5);

        // Free heap buffers
        a.mov_reg(11, 4);
        emit_syscall(&mut a, 0x0ACC);
        a.mov_reg(12, 4);
        emit_syscall(&mut a, 0x0ACC);

        a.lds_l_pr_pop(15);
        a.rts();
        a.nop();
        a.flush_lits_raw();

        a.label("file_path");
        let path_bytes: Vec<u8> = "\\\\fls0\\TEST.BIN\0"
            .encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect();
        a.emit_bytes_aligned(&path_bytes);

        a.label("find_pat");
        let pat_bytes: Vec<u8> = "\\\\fls0\\*.BIN\0"
            .encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect();
        a.emit_bytes_aligned(&pat_bytes);

        let g1a = pack_minimal_g1a(b"@BFILE", &a.finish(G1A_ENTRY_VADDR));
        let mut m = Machine::new();
        m.load_g1a(&g1a).unwrap();
        m.step_cycles(100_000);
        assert!(m.cpu.halted);

        let malloc_ptr = m.bus.read32(0x0810_0300).unwrap();
        let calloc_ptr = m.bus.read32(0x0810_0304).unwrap();
        assert_ne!(malloc_ptr, 0);
        assert_ne!(calloc_ptr, 0);
        assert_ne!(malloc_ptr, calloc_ptr);
        assert_eq!(m.bus.read32(0x0810_0308).unwrap(), 4);
        assert_eq!(m.bus.read32(0x0810_030C).unwrap(), 0xCAFE_BABE);
        assert!(m.bus.read32(0x0810_0310).unwrap() > 1_000_000);
        assert_eq!(m.bus.read32(0x0810_0314).unwrap(), 0);
        // Verify file is persisted in fls0
        assert_eq!(
            m.fls0_read_file("TEST.BIN").unwrap(),
            0xCAFE_BABEu32.to_be_bytes()
        );
        // Verify both freed blocks coalesced back into one free block
        assert_eq!(m.hle.as_ref().unwrap().heap.len(), 1);
        assert!(!m.hle.as_ref().unwrap().heap[0].used);
    }

    #[test]
    fn hle_runs_real_probe_g1a_without_rom_if_present() {
        let probe_path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../roms/PROBE.g1a");
        let Ok(bytes) = std::fs::read(&probe_path) else {
            return; // Optional local integration test (skipped in clean CI checkouts)
        };
        let mut m = Machine::new();
        let meta = m
            .load_g1a(&bytes)
            .expect("PROBE.g1a should load in HLE mode");
        assert_eq!(meta.internal_name, "@PROBE");

        // Run up to 120 emulated frames until PROBE.g1a finishes and enters GetKey wait
        for _ in 0..120 {
            let cyc = m.cpu_hz() / 60;
            m.step_cycles(cyc);
            if matches!(m.hle.as_ref().unwrap().wait, HleWait::GetKey { .. }) {
                break;
            }
        }
        assert!(
            matches!(m.hle.as_ref().unwrap().wait, HleWait::GetKey { .. }),
            "PROBE.g1a should complete and wait in GetKey (PC=0x{:08X}, unhandled={:?})",
            m.cpu.pc,
            m.hle.as_ref().unwrap().unhandled_syscalls
        );

        // Verify PROBE.BIN was written cleanly to fls0 with SH7305PR magic!
        let probe_bin = m
            .fls0_read_file("PROBE.BIN")
            .expect("PROBE.g1a should write PROBE.BIN via HLE Bfile syscalls");
        assert_eq!(probe_bin.len(), 2048);
        assert_eq!(&probe_bin[..8], b"SH7305PR");

        // Verify solid OK banner (0xFF) rendered to LCD
        let mut fb = [0u8; 1024];
        m.copy_framebuffer(&mut fb);
        assert_eq!(
            fb[24 * 16 + 4],
            0xFF,
            "PROBE.g1a should draw solid OK banner"
        );
    }

    #[test]
    fn hle_serial_full_syscall_family() {
        let mut a = Asm::new_auto_flush();
        a.sts_l_pr_push(15);
        // Results at 0x0810_0400:
        //   +0x00: Serial_IsOpen before Open (expect 3)
        //   +0x04: Serial_IsOpen after Open (expect 1)
        //   +0x08: Serial_GetRxBufferSize (expect 3)
        //   +0x0C: Serial_Peek(1) byte (expect 0x55)
        //   +0x10: Serial_ReadNBytes ret (expect 0)
        //   +0x14: actual_size read (u16 in low 16 bits, expect 2)
        //   +0x18: read bytes [0], [1] (0xAA, 0x55)
        //   +0x1C: Serial_GetTxBufferFreeCapacity after sending 3 bytes (expect 13)
        //   +0x20: Serial_IsOpen after Close (expect 3)
        a.mov_l_lit(10, 0x0810_0400);

        emit_syscall(&mut a, 0x0425); // Serial_IsOpen -> 3
        a.mov_l_store_disp(0, 10, 0);

        a.mov_imm(4, 0);
        emit_syscall(&mut a, 0x0418); // Serial_Open

        emit_syscall(&mut a, 0x0425); // Serial_IsOpen -> 1
        a.mov_l_store_disp(0, 10, 1);

        // Wait 1ms so test harness can inject RX bytes after Serial_Open enables RE
        a.mov_imm(4, 1);
        emit_syscall(&mut a, 0x0420); // Sleep(1)

        emit_syscall(&mut a, 0x0411); // Serial_GetRxBufferSize -> 3
        a.mov_l_store_disp(0, 10, 2);

        // Serial_Peek(1, &buf_peek)
        a.mov_imm(4, 1);
        a.mov_reg(10, 5);
        a.add_imm(5, 0x0C);
        emit_syscall(&mut a, 0x0422);

        // Serial_ReadNBytes(0x0810_0418, 2, 0x0810_0414)
        a.mov_reg(10, 4);
        a.add_imm(4, 0x18);
        a.mov_imm(5, 2);
        a.mov_reg(10, 6);
        a.add_imm(6, 0x14);
        emit_syscall(&mut a, 0x040D);
        a.mov_l_store_disp(0, 10, 4);

        // Serial_ClearReceiveBuffer
        emit_syscall(&mut a, 0x0413);

        // Serial_BufferedTransmitNBytes(tx_str, 3)
        a.mov_l_label(4, "tx_bytes");
        a.mov_imm(5, 3);
        emit_syscall(&mut a, 0x040F);

        emit_syscall(&mut a, 0x0412); // Serial_GetTxBufferFreeCapacity -> 16 (drained to host_tx)
        a.mov_l_store_disp(0, 10, 7);

        a.mov_imm(4, 0); // close without clearing TX so host can drain it
        emit_syscall(&mut a, 0x0419);

        emit_syscall(&mut a, 0x0425); // Serial_IsOpen -> 3
        a.mov_l_store_disp(0, 10, 8);

        a.lds_l_pr_pop(15);
        a.rts();
        a.nop();
        a.flush_lits_raw();
        a.label("tx_bytes");
        a.emit_bytes_aligned(b"XYZ\0");

        let g1a = pack_minimal_g1a(b"@SERIAL", &a.finish(G1A_ENTRY_VADDR));
        let mut m = Machine::new();
        m.load_g1a(&g1a).unwrap();
        // Step until blocked in Sleep(1) right after Serial_Open
        m.step_cycles(10_000);
        assert!(matches!(
            m.hle.as_ref().unwrap().wait,
            HleWait::Sleep { .. }
        ));
        m.scif_inject_rx(&[0xAA, 0x55, 0xCC]);
        let two_ms = m.cpu_hz() / 500;
        m.step_cycles(two_ms + 50_000);
        assert!(m.cpu.halted);
        assert!(m.hle.as_ref().unwrap().unhandled_syscalls.is_empty());

        assert_eq!(m.bus.read32(0x0810_0400).unwrap(), 3);
        assert_eq!(m.bus.read32(0x0810_0404).unwrap(), 1);
        assert_eq!(m.bus.read32(0x0810_0408).unwrap(), 3);
        assert_eq!(m.bus.read8(0x0810_040C).unwrap(), 0x55);
        assert_eq!(m.bus.read32(0x0810_0410).unwrap(), 0);
        assert_eq!(m.bus.read16(0x0810_0414).unwrap(), 2);
        assert_eq!(m.bus.read8(0x0810_0418).unwrap(), 0xAA);
        assert_eq!(m.bus.read8(0x0810_0419).unwrap(), 0x55);
        assert_eq!(m.bus.read32(0x0810_041C).unwrap(), 16);
        assert_eq!(m.bus.read32(0x0810_0420).unwrap(), 3);
        assert_eq!(m.scif_drain_tx(), b"XYZ");
        assert!(m.bus.scif.rx_fifo.is_empty());
    }

    #[test]
    fn hle_bfile_zero_byte_seek_rename_realloc_and_quit_callback() {
        let mut a = Asm::new_auto_flush();
        a.sts_l_pr_push(15);
        // Results at 0x0810_0500:
        //   +0x00: Bfile_CreateEntry(0 bytes) ret (expect 0)
        //   +0x04: Bfile_SeekFile_OS(h, 2) ret (expect 2)
        //   +0x08: Bfile_RenameEntry ret (expect 0)
        //   +0x0C: realloc preserved u32 (expect 0x1234_5678)
        //   +0x10: quit callback counter (expect 1)
        //   +0x14: GetKey returned keycode (expect 30003)
        //   +0x18: GBR after quit callback (expect 0x1122_3344)
        a.mov_l_lit(10, 0x0810_0500);
        a.mov_imm(0, 0);
        a.mov_l_store_disp(0, 10, 4);

        // Register quit callback (0x0494)
        a.mov_l_label(4, "quit_cb");
        emit_syscall(&mut a, 0x0494);

        // Create 0-byte file \\fls0\EMPTY.DAT
        a.mov_l_lit(6, 0x0810_0540);
        a.mov_imm(0, 0);
        a.mov_l_store(0, 6);
        a.mov_l_label(4, "old_path");
        a.mov_imm(5, 1); // CREATEMODE_FILE
        emit_syscall(&mut a, 0x0434);
        a.mov_l_store_disp(0, 10, 0);

        // Open WRITE, write "ABCD", seek to 2, overwrite "XY" -> "ABXY", close
        a.mov_l_label(4, "old_path");
        a.mov_imm(5, 2);
        a.mov_imm(6, 0);
        emit_syscall(&mut a, 0x042C);
        a.mov_reg(0, 11);

        a.mov_reg(11, 4);
        a.mov_l_label(5, "abcd_str");
        a.mov_imm(6, 4);
        emit_syscall(&mut a, 0x0435);

        a.mov_reg(11, 4);
        a.mov_imm(5, 2);
        emit_syscall(&mut a, 0x0431); // Bfile_SeekFile_OS -> returns remaining bytes (4 - 2 = 2)
        a.mov_l_store_disp(0, 10, 1);

        a.mov_reg(11, 4);
        a.mov_l_label(5, "xy_str");
        a.mov_imm(6, 2);
        emit_syscall(&mut a, 0x0435);

        a.mov_reg(11, 4);
        emit_syscall(&mut a, 0x042D);

        // Rename EMPTY.DAT -> RENAMED.DAT
        a.mov_l_label(4, "old_path");
        a.mov_l_label(5, "new_path");
        emit_syscall(&mut a, 0x0438);
        a.mov_l_store_disp(0, 10, 2);

        // malloc(8), write 0x1234_5678, realloc(ptr, 64), read back
        a.mov_imm(4, 8);
        emit_syscall(&mut a, 0x0ACD);
        a.mov_reg(0, 12);
        a.mov_l_lit(1, 0x1234_5678);
        a.mov_l_store(1, 12);
        a.mov_reg(12, 4);
        a.mov_imm(5, 64);
        emit_syscall(&mut a, 0x0E6D); // realloc
        a.mov_l_load(0, 1);
        a.mov_l_store_disp(1, 10, 3);

        // Set GBR = 0x1122_3344, call GetKey(&out[5]), store GBR after quit callback
        a.mov_l_lit(0, 0x1122_3344);
        a.emit(0x401E); // ldc r0, gbr
        a.mov_reg(10, 4);
        a.add_imm(4, 0x14);
        emit_syscall(&mut a, 0x090F);
        a.emit(0x0012); // stc gbr, r0
        a.mov_l_store_disp(0, 10, 6);

        a.lds_l_pr_pop(15);
        a.rts();
        a.nop();
        a.flush_lits_raw();

        // Quit callback: clobbers GBR and increments counter at 0x0810_0510
        a.label("quit_cb");
        a.mov_imm(0, 0);
        a.emit(0x401E); // ldc r0, gbr (must be restored by HLE!)
        a.mov_l_lit(1, 0x0810_0510);
        a.mov_l_load(1, 0);
        a.add_imm(0, 1);
        a.mov_l_store(0, 1);
        a.rts();
        a.nop();
        a.flush_lits_raw();

        a.label("old_path");
        let old_u16: Vec<u8> = "\\\\fls0\\EMPTY.DAT\0\0"
            .encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect();
        a.emit_bytes_aligned(&old_u16);

        a.label("new_path");
        let new_u16: Vec<u8> = "\\\\fls0\\RENAMED.DAT\0\0"
            .encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect();
        a.emit_bytes_aligned(&new_u16);

        a.label("abcd_str");
        a.emit_bytes_aligned(b"ABCD");
        a.label("xy_str");
        a.emit_bytes_aligned(b"XY\0\0");

        let g1a = pack_minimal_g1a(b"@HLEEXT", &a.finish(G1A_ENTRY_VADDR));
        let mut m = Machine::new();
        m.load_g1a(&g1a).unwrap();
        m.step_cycles(100_000);
        assert!(matches!(
            m.hle.as_ref().unwrap().wait,
            HleWait::GetKey { .. }
        ));

        // Press MENU (row=8, col=3 -> KEY_CTRL_MENU = 30003) -> invokes quit_cb!
        m.set_key(8, 3, true);
        m.step_cycles(50_000);
        assert!(m.cpu.halted);
        assert!(m.hle.as_ref().unwrap().unhandled_syscalls.is_empty());

        assert_eq!(m.bus.read32(0x0810_0500).unwrap(), 0);
        assert_eq!(m.bus.read32(0x0810_0504).unwrap(), 2);
        assert_eq!(m.bus.read32(0x0810_0508).unwrap(), 0);
        assert_eq!(m.bus.read32(0x0810_050C).unwrap(), 0x1234_5678);
        assert_eq!(m.bus.read32(0x0810_0510).unwrap(), 1);
        assert_eq!(m.bus.read32(0x0810_0514).unwrap(), 30003);
        assert_eq!(m.bus.read32(0x0810_0518).unwrap(), 0x1122_3344);
        assert!(m.fls0_read_file("EMPTY.DAT").is_err());
        assert_eq!(m.fls0_read_file("RENAMED.DAT").unwrap(), b"ABXY");
    }

    #[test]
    fn hle_font_distinguishes_case_clears_cell_and_rtc_handles_midnight_rollover() {
        assert_ne!(glyph_5x7('A'), glyph_5x7('a'));
        assert_ne!(glyph_5x7('$'), [0; 7]);
        assert_ne!(glyph_5x7('{'), [0; 7]);
        assert_ne!(glyph_5x7('~'), [0; 7]);

        // Verify midnight rollover in RTC_HasElapsed_ms (23:59:59.500 -> 00:00:00.500 = 1000ms)
        let mut a = Asm::new_auto_flush();
        a.sts_l_pr_push(15);
        a.mov_l_lit(4, 86_399 * 128 + 64); // 23:59:59.500
        a.mov_l_lit(5, 900); // 900 ms
        emit_syscall(&mut a, 0x003C);
        a.mov_l_lit(1, 0x0810_0600);
        a.mov_l_store(0, 1);
        a.lds_l_pr_pop(15);
        a.rts();
        a.nop();

        let g1a = pack_minimal_g1a(b"@RTCMID", &a.finish(G1A_ENTRY_VADDR));
        let mut m = Machine::new();
        m.load_g1a(&g1a).unwrap();
        m.set_rtc_datetime(2026, 12, 23, 3, 0, 0, 0);
        m.bus.rtc.r64cnt = 64; // 00:00:00.500
        m.step_cycles(50_000);
        assert!(m.cpu.halted);
        assert_eq!(m.bus.read32(0x0810_0600).unwrap(), 1);
    }

    #[test]
    fn hle_boots_all_bundled_web_addins_cleanly() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web/public/addins");
        let entries: Vec<_> = std::fs::read_dir(&dir)
            .expect("web/public/addins directory should exist")
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("g1a"))
            })
            .collect();
        assert!(
            !entries.is_empty(),
            "expected at least one bundled .g1a add-in in {}",
            dir.display()
        );

        let licenses =
            std::fs::read_to_string(dir.join("LICENSES.md")).expect("LICENSES.md should exist");

        for path in entries {
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            assert!(
                licenses.contains(&name),
                "LICENSES.md missing attribution for bundled add-in {name}"
            );
            let data = std::fs::read(&path).unwrap();
            let mut m = Machine::new();
            m.load_g1a(&data)
                .unwrap_or_else(|e| panic!("failed to load {name}: {e}"));
            for _ in 0..60 {
                m.step_cycles(100_000);
            }
            let mut fb = [0u8; LCD_HEIGHT * LCD_VISIBLE_COLS];
            m.copy_framebuffer(&mut fb);
            let dark_pixels: u32 = fb.iter().map(|b| b.count_ones()).sum();
            assert!(
                dark_pixels > 200,
                "bundled add-in {name} rendered only {dark_pixels} dark pixels"
            );
            let hle = m.hle.as_ref().unwrap();
            assert!(
                hle.unhandled_syscalls.is_empty(),
                "bundled add-in {name} hit unhandled syscalls: {:?}",
                hle.unhandled_syscalls
            );
            assert!(
                !m.cpu.halted && m.cpu.pc < 0xA000_0000,
                "bundled add-in {name} crashed or exited unexpectedly (pc=0x{:08X})",
                m.cpu.pc
            );
        }
    }
}
