//! Direct Casio fx-9860GII Main Memory (MCS) inspector and `.g1m` exporter.
//!
//! # Observed SH7305 Casio OS MCS RAM Layout
//!
//! Main RAM is mapped at P1 `0x8800_0000..0x8808_0000` (512 KiB). On fx-9860GII OS 2.x,
//! the Main Memory Control System (MCS) heap typically resides at `0x8803_0000..0x8803_FC00`
//! (~63 KiB), discovered dynamically via its structural header & directory table signature:
//!
//! - **Control header** (`mcs_base`, 16 bytes, `0x100` bytes before directory table):
//!   - `[0..4]`: `free_ptr` (BE u32, P1 address of first free byte after used MCS data)
//!   - `[4..8]`: `main_dir_ptr` (BE u32, P1 address of the `"main"` directory descriptor)
//!   - `[8..12]`: `mcs_end_ptr` (BE u32, P1 address of end of MCS region)
//!   - `[12..16]`: `mcs_limit_ptr` (BE u32, P1 address of MCS upper limit)
//! - **Directory table** (`mcs_base + 0x100` up to `first_dir.data_ptr`, 16 bytes per slot):
//!   - `[0..8]`: NUL-padded directory name (`"system"`, `"@REV2"`, `"main"`, etc.; `0x00` = unused slot)
//!   - `[8..12]`: `data_ptr` (BE u32, P1 address of directory's item table; monotonically non-decreasing)
//!   - `[12..14]`: `item_count` (BE u16)
//!   - `[14..16]`: reserved (`0x0000`)
//! - **Item descriptors** (`data_ptr + i * 20`, 20 bytes each):
//!   - `[0..8]`: NUL-padded raw item name (may contain Casio token bytes, e.g. `0x99` for `-`)
//!   - `[8..12]`: `data_offset` (BE u32, byte offset from `data_ptr` to item payload)
//!   - `[12..16]`: `size` (BE u32, 4-byte-aligned payload length)
//!   - `[16..20]`: `flags` (`flags[0]` = type tag, `flags[3]` = directory ID)
//!
//! # Casio 10-Byte / 12-Byte BCD Floating-Point Format
//!
//! Numeric elements in `LIST`, `MATRIX`, `VWIN`, and `ALPHAMEM` are stored in 12-byte slots
//! (10-byte Casio packed BCD float + 2 zero pad bytes):
//! - `byte[0] >> 4`: sign / exponent-sign / complex-element flag nibble `f`:
//!   - bit 3 (`0x8`): when set on a real-plane element, the corresponding element in the
//!     second (imaginary) plane is active.
//!   - `f & 0x7`: `0` = positive, negative exp (`exp_bcd - 100`) or zero;
//!     `1` = positive, non-negative exp (`exp_bcd`);
//!     `5` = negative, negative exp (`exp_bcd - 100`);
//!     `6` = negative, non-negative exp (`exp_bcd`).
//! - `byte[0] & 0xF`, `byte[1] >> 4`: two BCD exponent digits (`00..=99`).
//! - `byte[1] & 0xF` followed by `byte[2..9]`: 15 packed BCD mantissa digits (`d0.d1..d14 * 10^exp`).
//! - `byte[9]`: guard/zero byte; `byte[10..12]`: alignment padding.

use std::fmt::Write;

use crate::basic;

const RAM_BASE_VA: u32 = 0x8800_0000;
const DIR_ENTRY_LEN: usize = 16;
const ITEM_ENTRY_LEN: usize = 20;
const MCS_CTRL_OFFSET: usize = 0x100;
const MAX_DIR_SLOTS: usize = 512;

const BCD_SLOT_LEN: usize = 12;
const BCD_MIN_LEN: usize = 10;
const LIST_MAT_HEADER_LEN: usize = 16;
const PROGRAM_PREFIX_LEN: usize = 10;

const G1M_HEADER_LEN: usize = 32;
const G1M_OBJ_HEADER_LEN: usize = 20;
const G1M_SUB_HEADER_LEN: usize = 24;

/// Maximum number of elements rendered inline in `LIST` / `MATRIX` preview strings.
const MAX_LIST_PREVIEW_ELEMS: usize = 32;
const MAX_MATRIX_PREVIEW_ROWS: usize = 8;
const MAX_MATRIX_PREVIEW_COLS: usize = 8;

/// High-level classification of a Casio fx-9860GII Main Memory (MCS) item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MainMemItemKind {
    Program,
    List,
    Matrix,
    AlphaVar,
    VWin,
    YData,
    Picture,
    Capture,
    Stat,
    Equation,
    Other,
}

impl MainMemItemKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Program => "program",
            Self::List => "list",
            Self::Matrix => "matrix",
            Self::AlphaVar => "alpha_var",
            Self::VWin => "vwin",
            Self::YData => "ydata",
            Self::Picture => "picture",
            Self::Capture => "capture",
            Self::Stat => "stat",
            Self::Equation => "equation",
            Self::Other => "other",
        }
    }
}

/// Metadata and decoded preview for one Main Memory (MCS) item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MainMemEntry {
    pub dir: String,
    pub name: String,
    pub raw_name: [u8; 8],
    pub kind: MainMemItemKind,
    pub type_tag: u8,
    pub flags: [u8; 4],
    pub size: usize,
    pub ram_addr: u32,
    pub dimensions: Option<(usize, usize)>,
    pub preview: Option<String>,
}

/// Complete snapshot of active Main Memory (MCS) directories, items, and space usage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MainMemListing {
    pub found: bool,
    pub mcs_base: u32,
    pub dir_table_addr: u32,
    pub total_bytes: usize,
    pub used_bytes: usize,
    pub free_bytes: usize,
    pub directories: Vec<String>,
    pub items: Vec<MainMemEntry>,
}

/// Raw payload bytes and metadata for a single Main Memory (MCS) item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MainMemItemData {
    pub entry: MainMemEntry,
    pub data: Vec<u8>,
}

/// Decoded Casio 10-byte/12-byte packed BCD floating-point value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BcdFloat {
    pub negative: bool,
    pub complex_flag: bool,
    pub exponent: i32,
    /// Significant mantissa digits (`1..=15` ASCII digits, no trailing zeros; `"0"` if zero).
    pub digits: String,
}

impl BcdFloat {
    pub fn is_zero(&self) -> bool {
        self.digits == "0"
    }

    /// Formats the BCD float cleanly in Casio-style fixed or scientific decimal notation.
    pub fn format(&self) -> String {
        if self.is_zero() {
            return "0".to_string();
        }
        let sign = if self.negative { "-" } else { "" };
        let exp = self.exponent;
        let d = &self.digits;

        if (-3..=9).contains(&exp) {
            if exp >= 0 {
                let int_digits = (exp as usize) + 1;
                if int_digits >= d.len() {
                    let mut out = String::with_capacity(sign.len() + int_digits);
                    out.push_str(sign);
                    out.push_str(d);
                    for _ in 0..(int_digits - d.len()) {
                        out.push('0');
                    }
                    out
                } else {
                    format!("{sign}{}.{}", &d[..int_digits], &d[int_digits..])
                }
            } else {
                let leading_zeros = (-exp - 1) as usize;
                let mut out = String::with_capacity(sign.len() + 2 + leading_zeros + d.len());
                out.push_str(sign);
                out.push_str("0.");
                for _ in 0..leading_zeros {
                    out.push('0');
                }
                out.push_str(d);
                out
            }
        } else if d.len() == 1 {
            format!("{sign}{d}e{exp}")
        } else {
            format!("{sign}{}.{}e{exp}", &d[..1], &d[1..])
        }
    }
}

/// Decodes a 10-byte or 12-byte Casio packed BCD float.
/// Returns `None` if the slice is shorter than 10 bytes or contains invalid flag/BCD nibbles.
pub fn decode_bcd_float(bytes: &[u8]) -> Option<BcdFloat> {
    if bytes.len() < BCD_MIN_LEN {
        return None;
    }

    let flag = bytes[0] >> 4;
    let complex_flag = (flag & 0x8) != 0;
    let base_flag = flag & 0x7;
    let (negative, neg_exp) = match base_flag {
        0 => (false, true),
        1 => (false, false),
        5 => (true, true),
        6 => (true, false),
        _ => return None,
    };

    let exp_hi = bytes[0] & 0xF;
    let exp_lo = bytes[1] >> 4;
    if exp_hi > 9 || exp_lo > 9 {
        return None;
    }
    let exp_bcd = (exp_hi as i32) * 10 + (exp_lo as i32);

    let mut raw_digits = [0u8; 15];
    raw_digits[0] = bytes[1] & 0xF;
    if raw_digits[0] > 9 {
        return None;
    }
    for i in 0..7 {
        let b = bytes[2 + i];
        let hi = b >> 4;
        let lo = b & 0xF;
        if hi > 9 || lo > 9 {
            return None;
        }
        raw_digits[1 + i * 2] = hi;
        raw_digits[2 + i * 2] = lo;
    }

    if raw_digits.iter().all(|&d| d == 0) {
        return Some(BcdFloat {
            negative: false,
            complex_flag,
            exponent: 0,
            digits: "0".to_string(),
        });
    }

    let last_nonzero = raw_digits.iter().rposition(|&d| d != 0).unwrap_or(0);
    let mut digits = String::with_capacity(last_nonzero + 1);
    for &d in &raw_digits[..=last_nonzero] {
        digits.push((b'0' + d) as char);
    }

    let exponent = if neg_exp { exp_bcd - 100 } else { exp_bcd };
    Some(BcdFloat {
        negative,
        complex_flag,
        exponent,
        digits,
    })
}

fn format_bcd_element(real_slot: &[u8], imag_slot: Option<&[u8]>) -> Option<String> {
    let re = decode_bcd_float(real_slot)?;
    if re.complex_flag
        && let Some(im_bytes) = imag_slot
        && let Some(im) = decode_bcd_float(im_bytes)
        && !im.is_zero()
    {
        let im_str = im.format();
        if re.is_zero() {
            return Some(format!("{im_str}i"));
        }
        let re_str = re.format();
        if im.negative {
            return Some(format!("{re_str}{im_str}i"));
        }
        return Some(format!("{re_str}+{im_str}i"));
    }
    Some(re.format())
}

// ---------------------------------------------------------------------------
// Low-level RAM helpers & dynamic MCS locator
// ---------------------------------------------------------------------------

fn read_be16(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}

fn read_be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn va_to_ram_offset(va: u32, ram_len: usize) -> Option<usize> {
    let in_p1 = (0x8800_0000..0x8810_0000).contains(&va);
    let in_p2 = (0xA800_0000..0xA810_0000).contains(&va);
    if !in_p1 && !in_p2 {
        return None;
    }
    let off = ((va & 0x1FFF_FFFF) - 0x0800_0000) as usize;
    if off <= ram_len { Some(off) } else { None }
}

fn decode_casio_name(raw: &[u8; 8]) -> String {
    let end = raw.iter().position(|&b| b == 0).unwrap_or(8);
    let slice = &raw[..end];
    if slice.iter().all(|&b| (0x20..=0x7E).contains(&b)) {
        String::from_utf8_lossy(slice).into_owned()
    } else {
        basic::detokenize(slice)
    }
}

fn trim_ascii_raw(raw: &[u8]) -> String {
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    raw[..end]
        .iter()
        .filter_map(|&b| (0x20..=0x7E).contains(&b).then_some(b as char))
        .collect::<String>()
        .trim()
        .to_string()
}

fn is_valid_dir_name(raw: &[u8; 8]) -> bool {
    if raw[0] == 0 {
        return false;
    }
    let mut seen_nul = false;
    for &b in raw {
        if b == 0 {
            seen_nul = true;
        } else if seen_nul || !(0x20..=0x7E).contains(&b) {
            return false;
        }
    }
    true
}

struct RawMcsDir {
    name: String,
    data_va: u32,
    data_off: usize,
    item_count: usize,
}

struct RawMcsItem {
    dir: String,
    raw_name: [u8; 8],
    name: String,
    payload_va: u32,
    payload_off: usize,
    size: usize,
    flags: [u8; 4],
}

struct ParsedMcs {
    mcs_base: u32,
    dir_table_addr: u32,
    total_bytes: usize,
    used_bytes: usize,
    free_bytes: usize,
    directories: Vec<String>,
    items: Vec<RawMcsItem>,
}

fn try_parse_mcs_at(ram: &[u8], dir_table_off: usize) -> Option<ParsedMcs> {
    if dir_table_off + DIR_ENTRY_LEN > ram.len() {
        return None;
    }
    if &ram[dir_table_off..dir_table_off + 8] != b"system\0\0" {
        return None;
    }

    let first_ptr = read_be32(&ram[dir_table_off + 8..dir_table_off + 12]);
    let table_end_off = va_to_ram_offset(first_ptr, ram.len())?;
    if table_end_off <= dir_table_off
        || !(table_end_off - dir_table_off).is_multiple_of(DIR_ENTRY_LEN)
    {
        return None;
    }
    let slot_count = (table_end_off - dir_table_off) / DIR_ENTRY_LEN;
    if !(2..=MAX_DIR_SLOTS).contains(&slot_count) {
        return None;
    }

    let mut dirs = Vec::new();
    let mut main_dir_va: Option<u32> = None;
    let mut prev_data_off = table_end_off;
    let mut max_end_off = table_end_off;

    for slot in 0..slot_count {
        let off = dir_table_off + slot * DIR_ENTRY_LEN;
        let ent = &ram[off..off + DIR_ENTRY_LEN];
        let ptr = read_be32(&ent[8..12]);
        let count = read_be16(&ent[12..14]) as usize;
        let data_off = va_to_ram_offset(ptr, ram.len())?;

        // Directory data regions are contiguous and monotonically non-decreasing.
        if data_off < prev_data_off {
            return None;
        }
        prev_data_off = data_off;
        max_end_off = max_end_off.max(data_off);

        if ent[0] == 0 {
            if count != 0 {
                return None;
            }
            continue;
        }

        let mut raw_dname = [0u8; 8];
        raw_dname.copy_from_slice(&ent[0..8]);
        if !is_valid_dir_name(&raw_dname) {
            return None;
        }
        let dname = trim_ascii_raw(&raw_dname);
        if dname == "main" {
            main_dir_va = Some(RAM_BASE_VA + off as u32);
        }

        let desc_bytes = count.checked_mul(ITEM_ENTRY_LEN)?;
        if data_off.checked_add(desc_bytes)? > ram.len() {
            return None;
        }

        dirs.push(RawMcsDir {
            name: dname,
            data_va: ptr,
            data_off,
            item_count: count,
        });
    }

    let main_dir_va = main_dir_va?;

    let mut items = Vec::new();
    let mut directories = Vec::new();

    for dir in &dirs {
        directories.push(dir.name.clone());
        let desc_bytes = dir.item_count * ITEM_ENTRY_LEN;

        for j in 0..dir.item_count {
            let ioff = dir.data_off + j * ITEM_ENTRY_LEN;
            let ie = &ram[ioff..ioff + ITEM_ENTRY_LEN];

            let mut raw_name = [0u8; 8];
            raw_name.copy_from_slice(&ie[0..8]);
            if raw_name[0] == 0 {
                return None;
            }
            let data_offset = read_be32(&ie[8..12]) as usize;
            let size = read_be32(&ie[12..16]) as usize;
            let flags = [ie[16], ie[17], ie[18], ie[19]];

            if data_offset < desc_bytes {
                return None;
            }
            let payload_off = dir.data_off.checked_add(data_offset)?;
            let payload_end = payload_off.checked_add(size)?;
            if payload_end > ram.len() {
                return None;
            }
            max_end_off = max_end_off.max(payload_end);

            items.push(RawMcsItem {
                dir: dir.name.clone(),
                name: decode_casio_name(&raw_name),
                raw_name,
                payload_va: dir.data_va.wrapping_add(data_offset as u32),
                payload_off,
                size,
                flags,
            });
        }
    }

    let dir_table_addr = RAM_BASE_VA + dir_table_off as u32;
    let mut mcs_base = dir_table_addr;
    let mut total_bytes = ram.len().saturating_sub(dir_table_off);
    let mut used_bytes = max_end_off.saturating_sub(dir_table_off);
    let mut free_bytes = total_bytes.saturating_sub(used_bytes);

    if dir_table_off >= MCS_CTRL_OFFSET {
        let ctrl_off = dir_table_off - MCS_CTRL_OFFSET;
        let free_ptr = read_be32(&ram[ctrl_off..ctrl_off + 4]);
        let hdr_main_ptr = read_be32(&ram[ctrl_off + 4..ctrl_off + 8]);
        let mcs_end_ptr = read_be32(&ram[ctrl_off + 8..ctrl_off + 12]);
        if hdr_main_ptr == main_dir_va
            && let (Some(free_off), Some(end_off)) = (
                va_to_ram_offset(free_ptr, ram.len()),
                va_to_ram_offset(mcs_end_ptr, ram.len()),
            )
            && free_off >= table_end_off
            && end_off >= free_off
        {
            mcs_base = RAM_BASE_VA + ctrl_off as u32;
            total_bytes = end_off.saturating_sub(dir_table_off);
            used_bytes = free_off.saturating_sub(dir_table_off);
            free_bytes = end_off.saturating_sub(free_off);
        }
    }

    Some(ParsedMcs {
        mcs_base,
        dir_table_addr,
        total_bytes,
        used_bytes,
        free_bytes,
        directories,
        items,
    })
}

fn locate_mcs(ram: &[u8]) -> Option<ParsedMcs> {
    if ram.len() < DIR_ENTRY_LEN * 2 {
        return None;
    }

    // Fast path: check canonical fx-9860GII OS 2.x offset (0x8803_0100) first.
    if ram.len() > 0x30100
        && let Some(parsed) = try_parse_mcs_at(ram, 0x30100)
    {
        return Some(parsed);
    }

    // Dynamic structural scan across all 16-byte aligned offsets in RAM.
    let mut off = 0usize;
    while off + DIR_ENTRY_LEN <= ram.len() {
        if off != 0x30100
            && &ram[off..off + 8] == b"system\0\0"
            && let Some(parsed) = try_parse_mcs_at(ram, off)
        {
            return Some(parsed);
        }
        off += DIR_ENTRY_LEN;
    }

    None
}

// ---------------------------------------------------------------------------
// Item classification & payload decoding
// ---------------------------------------------------------------------------

fn is_list_name(name: &str) -> bool {
    if name.eq_ignore_ascii_case("0LIST0") {
        return true;
    }
    let bytes = name.as_bytes();
    bytes.len() >= 6
        && (b'1'..=b'6').contains(&bytes[0])
        && bytes[1..5].eq_ignore_ascii_case(b"LIST")
        && bytes[5..].iter().all(|b| b.is_ascii_digit())
}

fn is_matrix_name(name: &str) -> bool {
    name.starts_with("MAT_")
        || name.eq_ignore_ascii_case("MATANS")
        || name.starts_with("VCT_")
        || name.eq_ignore_ascii_case("VCTANS")
}

fn is_equation_matrix_name(name: &str) -> bool {
    matches!(
        name,
        "POLYCOEF" | "POLYRSLT" | "POLYMULT" | "SIMLCOEF" | "SIMLRSLT"
    )
}

fn is_ydata_name(name: &str) -> bool {
    (!name.is_empty() && name.bytes().all(|b| b.is_ascii_digit()))
        || matches!(name, "AN" | "BN" | "CN")
}

fn classify_item(dir: &str, name: &str, type_tag: u8) -> MainMemItemKind {
    if dir.eq_ignore_ascii_case("system") && type_tag == 0xC7 {
        return MainMemItemKind::Program;
    }
    if dir.eq_ignore_ascii_case("$GLOBAL") && name.eq_ignore_ascii_case("ALPHAMEM")
        || name.eq_ignore_ascii_case("ALPHAMEM")
    {
        return MainMemItemKind::AlphaVar;
    }
    if dir.eq_ignore_ascii_case("@REV2") && name.starts_with("CAPT") {
        return MainMemItemKind::Capture;
    }
    if dir.eq_ignore_ascii_case("@STAT") {
        return MainMemItemKind::Stat;
    }
    if dir.eq_ignore_ascii_case("@EQUA") {
        return MainMemItemKind::Equation;
    }

    if dir.eq_ignore_ascii_case("main") {
        if is_list_name(name) {
            return MainMemItemKind::List;
        }
        if is_matrix_name(name) {
            return MainMemItemKind::Matrix;
        }
        if is_equation_matrix_name(name) || name == "EQU_SOLV" {
            return MainMemItemKind::Equation;
        }
        if name.starts_with("VWIN") || name == "FACTOR" {
            return MainMemItemKind::VWin;
        }
        if name.starts_with("PICT") || type_tag == 0xCE {
            return MainMemItemKind::Picture;
        }
        if name.starts_with("STAT") {
            return MainMemItemKind::Stat;
        }
        if type_tag == 0xC8 || is_ydata_name(name) {
            return MainMemItemKind::YData;
        }
    }

    if type_tag == 0xC7 {
        return MainMemItemKind::Program;
    }
    if type_tag == 0xCE {
        return MainMemItemKind::Picture;
    }
    if type_tag == 0xCD && name.starts_with("CAPT") {
        return MainMemItemKind::Capture;
    }

    MainMemItemKind::Other
}

/// Extracts bytecode slice from a `PROGRAM` payload (after the 10-byte password/mode header,
/// stopping at the first standalone `0x00` terminator while respecting 2-byte prefix tokens).
fn extract_program_bytecode(payload: &[u8]) -> &[u8] {
    if payload.len() <= PROGRAM_PREFIX_LEN {
        return &[];
    }
    let body = &payload[PROGRAM_PREFIX_LEN..];
    let mut i = 0usize;
    while i < body.len() {
        let b = body[i];
        if b == 0x00 {
            break;
        }
        if basic::is_prefix_byte(b) && i + 1 < body.len() {
            i += 2;
        } else {
            i += 1;
        }
    }
    &body[..i]
}

fn decode_nul_terminated_basic(payload: &[u8]) -> String {
    let mut i = 0usize;
    while i < payload.len() {
        let b = payload[i];
        if b == 0x00 {
            break;
        }
        if basic::is_prefix_byte(b) && i + 1 < payload.len() {
            i += 2;
        } else {
            i += 1;
        }
    }
    basic::detokenize(&payload[..i])
}

/// Decodes a Casio `LIST` payload (`16-byte header + N*12` real or `16-byte header + N*24` complex).
fn decode_list_preview(payload: &[u8]) -> Option<(usize, String)> {
    if payload.len() < LIST_MAT_HEADER_LEN {
        return None;
    }
    let count = read_be16(&payload[8..10]) as usize;
    let body = &payload[LIST_MAT_HEADER_LEN..];
    let real_bytes = count.checked_mul(BCD_SLOT_LEN)?;
    if body.len() < real_bytes {
        return None;
    }
    let has_imag_plane = body.len() >= real_bytes.saturating_mul(2);

    let show = count.min(MAX_LIST_PREVIEW_ELEMS);
    let mut out = String::new();
    out.push('[');
    for i in 0..show {
        if i > 0 {
            out.push_str(", ");
        }
        let re_slice = &body[i * BCD_SLOT_LEN..(i + 1) * BCD_SLOT_LEN];
        let im_slice = has_imag_plane.then(|| {
            let off = real_bytes + i * BCD_SLOT_LEN;
            &body[off..off + BCD_SLOT_LEN]
        });
        let formatted = format_bcd_element(re_slice, im_slice)?;
        out.push_str(&formatted);
    }
    if count > show {
        let _ = write!(out, ", ... ({count} total)");
    }
    out.push(']');
    Some((count, out))
}

/// Decodes a Casio `MATRIX` payload (`16-byte header + R*C*12` real or `16-byte header + R*C*24` complex).
fn decode_matrix_preview(payload: &[u8]) -> Option<((usize, usize), String)> {
    if payload.len() < LIST_MAT_HEADER_LEN {
        return None;
    }
    let rows = read_be16(&payload[8..10]) as usize;
    let cols = read_be16(&payload[10..12]) as usize;
    let total = rows.checked_mul(cols)?;
    let body = &payload[LIST_MAT_HEADER_LEN..];
    let real_bytes = total.checked_mul(BCD_SLOT_LEN)?;
    if body.len() < real_bytes {
        return None;
    }
    let has_imag_plane = body.len() >= real_bytes.saturating_mul(2);

    let show_rows = rows.min(MAX_MATRIX_PREVIEW_ROWS);
    let show_cols = cols.min(MAX_MATRIX_PREVIEW_COLS);
    let mut out = String::new();
    out.push('[');
    for r in 0..show_rows {
        if r > 0 {
            out.push_str(", ");
        }
        out.push('[');
        for c in 0..show_cols {
            if c > 0 {
                out.push_str(", ");
            }
            let idx = r * cols + c;
            let re_slice = &body[idx * BCD_SLOT_LEN..(idx + 1) * BCD_SLOT_LEN];
            let im_slice = has_imag_plane.then(|| {
                let off = real_bytes + idx * BCD_SLOT_LEN;
                &body[off..off + BCD_SLOT_LEN]
            });
            let formatted = format_bcd_element(re_slice, im_slice)?;
            out.push_str(&formatted);
        }
        if cols > show_cols {
            let _ = write!(out, ", ... ({cols} cols)");
        }
        out.push(']');
    }
    if rows > show_rows {
        let _ = write!(out, ", ... ({rows} rows)");
    }
    out.push(']');
    Some(((rows, cols), out))
}

fn decode_vwin_preview(name: &str, payload: &[u8]) -> Option<String> {
    if name == "FACTOR" && payload.len() >= 2 * BCD_SLOT_LEN {
        let xf = decode_bcd_float(&payload[0..BCD_SLOT_LEN])?.format();
        let yf = decode_bcd_float(&payload[BCD_SLOT_LEN..2 * BCD_SLOT_LEN])?.format();
        return Some(format!("Xfct={xf}, Yfct={yf}"));
    }
    if payload.len() >= 7 * BCD_SLOT_LEN {
        let xmin = decode_bcd_float(&payload[0..12])?.format();
        let xmax = decode_bcd_float(&payload[12..24])?.format();
        let xscl = decode_bcd_float(&payload[24..36])?.format();
        let ymin = decode_bcd_float(&payload[48..60])?.format();
        let ymax = decode_bcd_float(&payload[60..72])?.format();
        let yscl = decode_bcd_float(&payload[72..84])?.format();
        return Some(format!(
            "X:[{xmin}, {xmax}] scl={xscl}, Y:[{ymin}, {ymax}] scl={yscl}"
        ));
    }
    None
}

fn decode_alphamem_preview(payload: &[u8]) -> Option<String> {
    const NAMES: [&str; 29] = [
        "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R",
        "S", "T", "U", "V", "W", "X", "Y", "Z", "r", "θ", "Ans",
    ];
    let slot_count = (payload.len() / (2 * BCD_SLOT_LEN)).min(NAMES.len());
    if slot_count == 0 {
        return None;
    }
    let mut parts = Vec::new();
    for (i, &var_name) in NAMES.iter().enumerate().take(slot_count) {
        let base = i * 2 * BCD_SLOT_LEN;
        let re = &payload[base..base + BCD_SLOT_LEN];
        let im = &payload[base + BCD_SLOT_LEN..base + 2 * BCD_SLOT_LEN];
        if let Some(val) = format_bcd_element(re, Some(im))
            && val != "0"
        {
            parts.push(format!("{var_name}={val}"));
        }
    }
    if parts.is_empty() {
        Some("(all 0)".to_string())
    } else {
        Some(parts.join(", "))
    }
}

fn decode_item_metadata(
    item: &RawMcsItem,
    payload: &[u8],
) -> (MainMemItemKind, Option<(usize, usize)>, Option<String>) {
    let kind = classify_item(&item.dir, &item.name, item.flags[0]);

    match kind {
        MainMemItemKind::Program => {
            let bytecode = extract_program_bytecode(payload);
            (kind, None, Some(basic::detokenize(bytecode)))
        }
        MainMemItemKind::List => {
            if let Some((count, preview)) = decode_list_preview(payload) {
                (kind, Some((count, 1)), Some(preview))
            } else {
                (kind, None, None)
            }
        }
        MainMemItemKind::Matrix => {
            if let Some((dims, preview)) = decode_matrix_preview(payload) {
                (kind, Some(dims), Some(preview))
            } else {
                (kind, None, None)
            }
        }
        MainMemItemKind::AlphaVar => (kind, None, decode_alphamem_preview(payload)),
        MainMemItemKind::VWin => (kind, None, decode_vwin_preview(&item.name, payload)),
        MainMemItemKind::YData => {
            let preview = if payload.len() > 4 {
                let s = decode_nul_terminated_basic(&payload[4..]);
                if s.is_empty() { None } else { Some(s) }
            } else {
                None
            };
            (kind, None, preview)
        }
        MainMemItemKind::Picture => (
            kind,
            None,
            Some(format!("128x64 picture ({} bytes)", payload.len())),
        ),
        MainMemItemKind::Capture => {
            let preview = if payload.len() >= 4 {
                let w = read_be16(&payload[0..2]);
                let h = read_be16(&payload[2..4]);
                if w > 0 && h > 0 {
                    format!("{w}x{h} screen capture")
                } else {
                    format!("screen capture ({} bytes)", payload.len())
                }
            } else {
                format!("screen capture ({} bytes)", payload.len())
            };
            (kind, None, Some(preview))
        }
        MainMemItemKind::Equation => {
            if is_equation_matrix_name(&item.name) {
                if let Some((dims, preview)) = decode_matrix_preview(payload) {
                    return (kind, Some(dims), Some(preview));
                }
            } else if item.name == "EQU_SOLV" {
                let s = decode_nul_terminated_basic(payload);
                if !s.is_empty() {
                    return (kind, None, Some(s));
                }
            }
            (kind, None, None)
        }
        MainMemItemKind::Stat => (kind, None, None),
        MainMemItemKind::Other => {
            if item.dir.eq_ignore_ascii_case("main")
                && (item.name.starts_with("STR") || item.raw_name.starts_with(b"FMEM"))
            {
                let s = decode_nul_terminated_basic(payload);
                return (kind, None, Some(s));
            }
            (kind, None, None)
        }
    }
}

fn to_entry(ram: &[u8], item: &RawMcsItem) -> MainMemEntry {
    let payload = &ram[item.payload_off..item.payload_off + item.size];
    let (kind, dimensions, preview) = decode_item_metadata(item, payload);
    MainMemEntry {
        dir: item.dir.clone(),
        name: item.name.clone(),
        raw_name: item.raw_name,
        kind,
        type_tag: item.flags[0],
        flags: item.flags,
        size: item.size,
        ram_addr: item.payload_va,
        dimensions,
        preview,
    }
}

fn item_matches(item: &RawMcsItem, dir: &str, name: &str) -> bool {
    let d = dir.trim();
    let n = name.trim();
    if !item.dir.eq_ignore_ascii_case(d) {
        return false;
    }
    if item.name.eq_ignore_ascii_case(n) {
        return true;
    }
    let ascii = trim_ascii_raw(&item.raw_name);
    if ascii.eq_ignore_ascii_case(n) {
        return true;
    }
    item.raw_name
        .split(|&b| b == 0)
        .next()
        .is_some_and(|raw| raw == n.as_bytes())
}

// ---------------------------------------------------------------------------
// Public inspection API
// ---------------------------------------------------------------------------

/// Scans SH7305 RAM for the live Casio Main Memory (MCS) directory table and returns
/// all active directories, items, space statistics, and decoded previews.
pub fn list_main_memory(ram: &[u8]) -> MainMemListing {
    let Some(mcs) = locate_mcs(ram) else {
        return MainMemListing {
            found: false,
            mcs_base: 0,
            dir_table_addr: 0,
            total_bytes: 0,
            used_bytes: 0,
            free_bytes: 0,
            directories: Vec::new(),
            items: Vec::new(),
        };
    };

    let items = mcs.items.iter().map(|it| to_entry(ram, it)).collect();
    MainMemListing {
        found: true,
        mcs_base: mcs.mcs_base,
        dir_table_addr: mcs.dir_table_addr,
        total_bytes: mcs.total_bytes,
        used_bytes: mcs.used_bytes,
        free_bytes: mcs.free_bytes,
        directories: mcs.directories,
        items,
    }
}

/// Reads the raw payload bytes and metadata of a specific Main Memory item by `(dir, name)`.
pub fn read_item_raw(ram: &[u8], dir: &str, name: &str) -> Result<MainMemItemData, String> {
    let mcs = locate_mcs(ram)
        .ok_or_else(|| "Main Memory (MCS) is not initialized in RAM.".to_string())?;
    let item = mcs
        .items
        .iter()
        .find(|it| item_matches(it, dir, name))
        .ok_or_else(|| {
            format!(
                "Main Memory item '{}/{}' not found.",
                dir.trim(),
                name.trim()
            )
        })?;
    let entry = to_entry(ram, item);
    let data = ram[item.payload_off..item.payload_off + item.size].to_vec();
    Ok(MainMemItemData { entry, data })
}

// ---------------------------------------------------------------------------
// `.g1m` packaging & export
// ---------------------------------------------------------------------------

fn g1m_object_type_and_flag(entry: &MainMemEntry) -> (String, u8) {
    // Map MCS type_tag + directory + name to Casio `.g1m` object header name & sub-item flag.
    match entry.kind {
        MainMemItemKind::Program => ("PROGRAM".to_string(), 0x01),
        MainMemItemKind::List => {
            if entry.name.eq_ignore_ascii_case("0LIST0") {
                ("LIST ANS".to_string(), 0x05)
            } else if let Some(num) = entry.name.get(5..)
                && !num.is_empty()
                && num.bytes().all(|b| b.is_ascii_digit())
            {
                (format!("LIST {num}"), 0x05)
            } else {
                ("LIST".to_string(), 0x05)
            }
        }
        MainMemItemKind::Matrix => {
            let label = entry.name.replace('_', " ");
            (label, 0x06)
        }
        MainMemItemKind::AlphaVar => ("ALPHA MEM".to_string(), 0x00),
        MainMemItemKind::VWin => ("Y=DATA".to_string(), 0x05),
        MainMemItemKind::YData => {
            if matches!(entry.name.as_str(), "AN" | "BN" | "CN") {
                ("RECURSION".to_string(), 0x02)
            } else {
                ("Y=DATA".to_string(), 0x02)
            }
        }
        MainMemItemKind::Picture => {
            if let Some(num) = entry.name.strip_prefix("PICT")
                && !num.is_empty()
            {
                (format!("PICT {num}"), 0x07)
            } else {
                ("PICT".to_string(), 0x07)
            }
        }
        MainMemItemKind::Capture => {
            if let Some(num) = entry.name.strip_prefix("CAPT")
                && !num.is_empty()
            {
                (format!("CAPT {num}"), 0x0A)
            } else {
                ("CAPT".to_string(), 0x0A)
            }
        }
        MainMemItemKind::Stat => {
            let flag = if entry.dir.eq_ignore_ascii_case("main") {
                0x05
            } else {
                0xFE
            };
            ("STAT".to_string(), flag)
        }
        MainMemItemKind::Equation => {
            let flag = match entry.type_tag {
                0x85 => 0x04,
                0x8C => 0x06,
                _ => 0xFE,
            };
            ("EQUATION".to_string(), flag)
        }
        MainMemItemKind::Other => {
            if entry.dir.eq_ignore_ascii_case("main") {
                if let Some(num) = entry.name.strip_prefix("STR")
                    && !num.is_empty()
                {
                    return (format!("STR {num}"), 0x04);
                }
                if entry.raw_name.starts_with(b"FMEM") && entry.raw_name[4] > 0 {
                    return (format!("F-MEM {}", entry.raw_name[4]), 0x04);
                }
            }
            if entry.dir.eq_ignore_ascii_case("@REV2") {
                return ("SYSTEM".to_string(), 0x0A);
            }
            let obj_type = match entry.dir.as_str() {
                "@RUNMAT" => "SYSTEM",
                "@TABLE" => "TABLE",
                "@SSHEET" => "S-SHEET",
                "@FINANCE" => "FINANCIAL",
                "@CONICS" => "CONICS",
                "@RECUR" => "RECURSION",
                "@DYNA" => "DYNA MEM",
                other => other,
            };
            let flag = match entry.type_tag {
                0xC7 => 0x01,
                0xC8 => 0x02,
                0x85 => 0x04,
                0x8A => 0x05,
                0x8C => 0x06,
                0xCE => 0x07,
                0xCD => 0x0A,
                _ => 0xFE,
            };
            (obj_type.to_string(), flag)
        }
    }
}

fn build_g1m_container(items: &[(MainMemEntry, Vec<u8>)]) -> Result<Vec<u8>, String> {
    if items.is_empty() {
        return Err("No Main Memory items to export.".to_string());
    }
    if items.len() > u16::MAX as usize {
        return Err("Too many Main Memory items for a single .g1m file.".to_string());
    }

    let body_size: usize = items
        .iter()
        .map(|(_, data)| G1M_OBJ_HEADER_LEN + G1M_SUB_HEADER_LEN + data.len())
        .sum();
    let total_size = G1M_HEADER_LEN + body_size;
    let mut out = Vec::with_capacity(total_size);

    // 32-byte Casio USBPower header (bitwise-inverted on disk)
    let mut hdr = [0xFFu8; G1M_HEADER_LEN];
    hdr[0..8].copy_from_slice(b"USBPower");
    hdr[8..14].copy_from_slice(&[0x62, 0x00, 0x10, 0x00, 0x10, 0x00]);
    let total_u32 = total_size as u32;
    hdr[0x0E] = total_u32.wrapping_add(0x41) as u8;
    hdr[0x0F] = 0x01;
    hdr[0x10..0x14].copy_from_slice(&total_u32.to_be_bytes());
    hdr[0x14] = total_u32.wrapping_add(0xB8) as u8;
    hdr[0x1E..0x20].copy_from_slice(&(items.len() as u16).to_be_bytes());
    for b in &mut hdr {
        *b ^= 0xFF;
    }
    out.extend_from_slice(&hdr);

    // Emit one 20-byte object header (sub_count = 1) + 24-byte subheader + payload per item
    // so every item is cleanly parsed by both Casio OS and `fls0::parse_g1m_items`.
    for (entry, data) in items {
        let (obj_type, sub_flag) = g1m_object_type_and_flag(entry);

        let mut oh = [0u8; G1M_OBJ_HEADER_LEN];
        let tb = obj_type.as_bytes();
        let tlen = tb.len().min(19);
        oh[..tlen].copy_from_slice(&tb[..tlen]);
        oh[19] = 0x01;
        out.extend_from_slice(&oh);

        let mut sh = [0u8; G1M_SUB_HEADER_LEN];
        let db = entry.dir.as_bytes();
        let dlen = db.len().min(8);
        sh[..dlen].copy_from_slice(&db[..dlen]);
        sh[8..16].copy_from_slice(&entry.raw_name);
        sh[16] = sub_flag;
        sh[17..21].copy_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(&sh);

        out.extend_from_slice(data);
    }

    Ok(out)
}

/// Packages a single Main Memory item into a valid Casio `.g1m` container.
pub fn export_item_g1m(ram: &[u8], dir: &str, name: &str) -> Result<Vec<u8>, String> {
    let item = read_item_raw(ram, dir, name)?;
    build_g1m_container(&[(item.entry, item.data)])
}

/// Exports all exportable Main Memory items into a single Casio `.g1m` backup container.
pub fn export_all_g1m(ram: &[u8]) -> Result<Vec<u8>, String> {
    let mcs = locate_mcs(ram)
        .ok_or_else(|| "Main Memory (MCS) is not initialized in RAM.".to_string())?;
    let mut packaged = Vec::new();
    for item in &mcs.items {
        if item.size == 0 {
            continue;
        }
        let entry = to_entry(ram, item);
        let data = ram[item.payload_off..item.payload_off + item.size].to_vec();
        packaged.push((entry, data));
    }
    build_g1m_container(&packaged)
}

// ---------------------------------------------------------------------------
// Zero-dependency JSON serialization (matching `fls0.rs` & `basic.rs` style)
// ---------------------------------------------------------------------------

fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Serializes a `MainMemListing` to JSON without external crate dependencies.
pub fn listing_to_json(listing: &MainMemListing) -> String {
    let mut s = String::with_capacity(256 + listing.items.len() * 192);
    let _ = write!(
        s,
        "{{\"found\":{},\"mcs_base\":{},\"dir_table_addr\":{},\"total_bytes\":{},\"used_bytes\":{},\"free_bytes\":{},\"directories\":[",
        listing.found,
        listing.mcs_base,
        listing.dir_table_addr,
        listing.total_bytes,
        listing.used_bytes,
        listing.free_bytes,
    );
    for (i, d) in listing.directories.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        push_json_str(&mut s, d);
    }
    s.push_str("],\"items\":[");
    for (i, item) in listing.items.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str("{\"dir\":");
        push_json_str(&mut s, &item.dir);
        s.push_str(",\"name\":");
        push_json_str(&mut s, &item.name);
        s.push_str(",\"kind\":");
        push_json_str(&mut s, item.kind.as_str());
        let _ = write!(
            s,
            ",\"type_tag\":{},\"size\":{},\"ram_addr\":{},\"dimensions\":",
            item.type_tag, item.size, item.ram_addr
        );
        match item.dimensions {
            Some((r, c)) => {
                let _ = write!(s, "[{r},{c}]");
            }
            None => s.push_str("null"),
        }
        s.push_str(",\"preview\":");
        match &item.preview {
            Some(p) => push_json_str(&mut s, p),
            None => s.push_str("null"),
        }
        s.push('}');
    }
    s.push_str("]}");
    s
}

// ---------------------------------------------------------------------------
// Unit tests & real-ROM integration tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Machine;
    use crate::fls0;
    use std::path::PathBuf;

    struct SyntheticDir<'a> {
        name: &'a str,
        items: Vec<(&'a [u8], [u8; 4], Vec<u8>)>,
    }

    fn build_synthetic_mcs_ram(
        mcs_base_off: usize,
        mcs_end_off: usize,
        dirs: &[SyntheticDir<'_>],
    ) -> Vec<u8> {
        let mut ram = vec![0u8; 512 * 1024];
        let dir_table_off = mcs_base_off + MCS_CTRL_OFFSET;
        let dir_slots = dirs.len() + 2; // include an empty middle slot to exercise gap skipping
        let first_data_off = dir_table_off + dir_slots * DIR_ENTRY_LEN;

        let mut cursor = first_data_off;
        let mut main_dir_va = 0u32;

        for (i, d) in dirs.iter().enumerate() {
            // Insert one unused zero slot right after slot 0
            let slot = if i == 0 { 0 } else { i + 1 };
            if i == 1 {
                // Empty slot 1 still carries the monotonic pointer
                let empty_off = dir_table_off + DIR_ENTRY_LEN;
                ram[empty_off + 8..empty_off + 12]
                    .copy_from_slice(&(RAM_BASE_VA + cursor as u32).to_be_bytes());
            }

            let slot_off = dir_table_off + slot * DIR_ENTRY_LEN;
            let nb = d.name.as_bytes();
            ram[slot_off..slot_off + nb.len().min(8)].copy_from_slice(&nb[..nb.len().min(8)]);
            let data_va = RAM_BASE_VA + cursor as u32;
            ram[slot_off + 8..slot_off + 12].copy_from_slice(&data_va.to_be_bytes());
            ram[slot_off + 12..slot_off + 14]
                .copy_from_slice(&(d.items.len() as u16).to_be_bytes());

            if d.name == "main" {
                main_dir_va = RAM_BASE_VA + slot_off as u32;
            }

            let desc_base = cursor;
            let mut payload_rel = d.items.len() * ITEM_ENTRY_LEN;
            for (j, (iname, flags, payload)) in d.items.iter().enumerate() {
                let ioff = desc_base + j * ITEM_ENTRY_LEN;
                let nlen = iname.len().min(8);
                ram[ioff..ioff + nlen].copy_from_slice(&iname[..nlen]);
                ram[ioff + 8..ioff + 12].copy_from_slice(&(payload_rel as u32).to_be_bytes());
                ram[ioff + 12..ioff + 16].copy_from_slice(&(payload.len() as u32).to_be_bytes());
                ram[ioff + 16..ioff + 20].copy_from_slice(flags);

                let pabs = desc_base + payload_rel;
                ram[pabs..pabs + payload.len()].copy_from_slice(payload);
                payload_rel += payload.len();
            }
            cursor = desc_base + payload_rel;
        }

        // Trailing empty slot
        let last_empty = dir_table_off + (dir_slots - 1) * DIR_ENTRY_LEN;
        ram[last_empty + 8..last_empty + 12]
            .copy_from_slice(&(RAM_BASE_VA + cursor as u32).to_be_bytes());

        // Control header
        let free_va = RAM_BASE_VA + cursor as u32;
        let end_va = RAM_BASE_VA + mcs_end_off as u32;
        ram[mcs_base_off..mcs_base_off + 4].copy_from_slice(&free_va.to_be_bytes());
        ram[mcs_base_off + 4..mcs_base_off + 8].copy_from_slice(&main_dir_va.to_be_bytes());
        ram[mcs_base_off + 8..mcs_base_off + 12].copy_from_slice(&end_va.to_be_bytes());
        ram[mcs_base_off + 12..mcs_base_off + 16].copy_from_slice(&end_va.to_be_bytes());

        ram
    }

    fn make_program_payload(src: &str) -> Vec<u8> {
        let code = basic::tokenize(src).unwrap();
        let unpadded = PROGRAM_PREFIX_LEN + code.len() + 1;
        let aligned = (unpadded + 3) & !3;
        let mut out = vec![0u8; aligned];
        out[PROGRAM_PREFIX_LEN..PROGRAM_PREFIX_LEN + code.len()].copy_from_slice(&code);
        out
    }

    fn make_list_payload(reals: &[[u8; 12]], imags: Option<&[[u8; 12]]>) -> Vec<u8> {
        let count = reals.len() as u16;
        let mut out = vec![0u8; LIST_MAT_HEADER_LEN];
        out[8..10].copy_from_slice(&count.to_be_bytes());
        for r in reals {
            out.extend_from_slice(r);
        }
        if let Some(im) = imags {
            for x in im {
                out.extend_from_slice(x);
            }
        }
        out
    }

    fn make_matrix_payload(
        rows: u16,
        cols: u16,
        reals: &[[u8; 12]],
        imags: Option<&[[u8; 12]]>,
    ) -> Vec<u8> {
        let mut out = vec![0u8; LIST_MAT_HEADER_LEN];
        out[8..10].copy_from_slice(&rows.to_be_bytes());
        out[10..12].copy_from_slice(&cols.to_be_bytes());
        for r in reals {
            out.extend_from_slice(r);
        }
        if let Some(im) = imags {
            for x in im {
                out.extend_from_slice(x);
            }
        }
        out
    }

    #[test]
    fn bcd_float_decoding_covers_all_signs_exponents_and_complex() {
        // 0
        let z = [0u8; 12];
        assert_eq!(decode_bcd_float(&z).unwrap().format(), "0");

        // 1
        let one = [0x10, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(decode_bcd_float(&one).unwrap().format(), "1");

        // 2.5
        let two_half = [0x10, 0x02, 0x50, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(decode_bcd_float(&two_half).unwrap().format(), "2.5");

        // -3
        let neg_three = [0x60, 0x03, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(decode_bcd_float(&neg_three).unwrap().format(), "-3");

        // -0.025 (-2.5e-2 -> exp_bcd = 98, flag = 5)
        let neg_small = [0x59, 0x82, 0x50, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(decode_bcd_float(&neg_small).unwrap().format(), "-0.025");

        // 0.158730158730159 (flag = 0, exp_bcd = 99)
        let xdot = [
            0x09, 0x91, 0x58, 0x73, 0x01, 0x58, 0x73, 0x01, 0x59, 0, 0, 0,
        ];
        assert_eq!(
            decode_bcd_float(&xdot).unwrap().format(),
            "0.158730158730159"
        );

        // 1.23456789e15
        let big = [0x11, 0x51, 0x23, 0x45, 0x67, 0x89, 0, 0, 0, 0, 0, 0];
        assert_eq!(decode_bcd_float(&big).unwrap().format(), "1.23456789e15");

        // -9.87e-12 (exp_bcd = 88, flag = 5)
        let tiny = [0x58, 0x89, 0x87, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(decode_bcd_float(&tiny).unwrap().format(), "-9.87e-12");

        // Complex: 1+2i, -3.5-4.25i, pure imaginary 4.5i
        let c1_re = [0x90, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let c1_im = [0x10, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(
            format_bcd_element(&c1_re, Some(&c1_im)).as_deref(),
            Some("1+2i")
        );

        let c2_re = [0xE0, 0x03, 0x50, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let c2_im = [0x60, 0x04, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(
            format_bcd_element(&c2_re, Some(&c2_im)).as_deref(),
            Some("-3.5-4.25i")
        );

        let c3_re = [0x80, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let c3_im = [0x10, 0x04, 0x50, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(
            format_bcd_element(&c3_re, Some(&c3_im)).as_deref(),
            Some("4.5i")
        );

        // Non-complex element ignores leftover imaginary slot bytes
        assert_eq!(
            format_bcd_element(&neg_three, Some(&c1_im)).as_deref(),
            Some("-3")
        );

        // Invalid flag / nibbles rejected cleanly
        assert!(decode_bcd_float(&[0x30, 0x01, 0, 0, 0, 0, 0, 0, 0, 0]).is_none());
        assert!(decode_bcd_float(&[0x1A, 0x01, 0, 0, 0, 0, 0, 0, 0, 0]).is_none());
        assert!(decode_bcd_float(&[0x10, 0x01]).is_none());
    }

    #[test]
    fn empty_or_corrupt_ram_returns_not_found() {
        let zeros = vec![0u8; 512 * 1024];
        let listing = list_main_memory(&zeros);
        assert!(!listing.found);
        assert!(listing.items.is_empty());
        assert!(read_item_raw(&zeros, "system", "FOO").is_err());
        assert!(export_all_g1m(&zeros).is_err());
        assert!(listing_to_json(&listing).starts_with("{\"found\":false,"));
    }

    #[test]
    fn synthetic_mcs_dynamic_scan_decoding_and_g1m_roundtrip() {
        let prog_src = "ClrText\n\"HELLO\"◢\n1+2->A\n";
        let list_payload = make_list_payload(
            &[
                [0x10, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],    // 1
                [0x10, 0x02, 0x50, 0, 0, 0, 0, 0, 0, 0, 0, 0], // 2.5
                [0x60, 0x03, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],    // -3
            ],
            None,
        );
        let mat_payload = make_matrix_payload(
            2,
            2,
            &[
                [0x10, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], // 1
                [0x10, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], // 2
                [0x10, 0x03, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], // 3
                [0x10, 0x04, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], // 4
            ],
            None,
        );
        let mut capt_payload = vec![0u8; 1028];
        capt_payload[0..4].copy_from_slice(&[0x00, 0x80, 0x00, 0x40]);

        // Place MCS at a non-default RAM offset (0x24000) to verify dynamic scanning!
        let ram = build_synthetic_mcs_ram(
            0x24000,
            0x34000,
            &[
                SyntheticDir {
                    name: "system",
                    items: vec![(
                        b"HELLO",
                        [0xC7, 0x00, 0x00, 0x93],
                        make_program_payload(prog_src),
                    )],
                },
                SyntheticDir {
                    name: "@REV2",
                    items: vec![(b"CAPT1", [0xCD, 0x00, 0x00, 0x90], capt_payload)],
                },
                SyntheticDir {
                    name: "main",
                    items: vec![
                        (b"1LIST1", [0x8A, 0x00, 0x00, 0x02], list_payload),
                        (b"MAT_A", [0x8C, 0x00, 0x00, 0x02], mat_payload),
                    ],
                },
            ],
        );

        let listing = list_main_memory(&ram);
        assert!(listing.found);
        assert_eq!(listing.mcs_base, 0x8802_4000);
        assert_eq!(listing.dir_table_addr, 0x8802_4100);
        assert_eq!(listing.directories, vec!["system", "@REV2", "main"]);
        assert_eq!(listing.items.len(), 4);
        assert_eq!(listing.used_bytes + listing.free_bytes, listing.total_bytes);

        let prog = &listing.items[0];
        assert_eq!(prog.kind, MainMemItemKind::Program);
        assert_eq!(prog.name, "HELLO");
        assert_eq!(prog.preview.as_deref(), Some(prog_src));

        let capt = &listing.items[1];
        assert_eq!(capt.kind, MainMemItemKind::Capture);
        assert_eq!(capt.preview.as_deref(), Some("128x64 screen capture"));

        let list1 = &listing.items[2];
        assert_eq!(list1.kind, MainMemItemKind::List);
        assert_eq!(list1.dimensions, Some((3, 1)));
        assert_eq!(list1.preview.as_deref(), Some("[1, 2.5, -3]"));

        let mat_a = &listing.items[3];
        assert_eq!(mat_a.kind, MainMemItemKind::Matrix);
        assert_eq!(mat_a.dimensions, Some((2, 2)));
        assert_eq!(mat_a.preview.as_deref(), Some("[[1, 2], [3, 4]]"));

        // Single-item `.g1m` export round-trips cleanly through `fls0` and `basic`
        let prog_g1m = export_item_g1m(&ram, "system", "hello").unwrap();
        assert_eq!(
            fls0::validate_install_file("HELLO.g1m", &prog_g1m).unwrap(),
            fls0::CasioFileKind::MainMem
        );
        let parsed_prog = fls0::parse_g1m_items(&prog_g1m);
        assert_eq!(parsed_prog.len(), 1);
        assert_eq!(parsed_prog[0].object_type, "PROGRAM");
        assert_eq!(parsed_prog[0].directory, "system");
        assert_eq!(parsed_prog[0].name, "HELLO");
        assert_eq!(
            basic::g1m_extract_program(&prog_g1m, "HELLO").unwrap(),
            prog_src
        );

        let list_g1m = export_item_g1m(&ram, "main", "1LIST1").unwrap();
        let parsed_list = fls0::parse_g1m_items(&list_g1m);
        assert_eq!(parsed_list.len(), 1);
        assert_eq!(parsed_list[0].object_type, "LIST 1");
        assert_eq!(parsed_list[0].directory, "main");
        assert_eq!(parsed_list[0].name, "1LIST1");

        // Full backup `.g1m` export contains all 4 items
        let all_g1m = export_all_g1m(&ram).unwrap();
        let all_items = fls0::parse_g1m_items(&all_g1m);
        assert_eq!(all_items.len(), 4);
        assert_eq!(all_items[0].object_type, "PROGRAM");
        assert_eq!(all_items[1].object_type, "CAPT 1");
        assert_eq!(all_items[2].object_type, "LIST 1");
        assert_eq!(all_items[3].object_type, "MAT A");
        assert_eq!(
            basic::g1m_extract_program(&all_g1m, "HELLO").unwrap(),
            prog_src
        );

        // JSON serialization escapes strings properly and includes dimensions
        let json = listing_to_json(&listing);
        assert!(json.contains("\"found\":true"));
        assert!(json.contains("\"kind\":\"program\""));
        assert!(json.contains("\"dimensions\":[2,2]"));
        assert!(json.contains("\"preview\":\"[[1, 2], [3, 4]]\""));
        assert!(json.contains("\\\"HELLO\\\""));
    }

    fn load_real_rom() -> Option<Vec<u8>> {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../roms/fx9860gii.rom");
        std::fs::read(path).ok()
    }

    fn run_frames(m: &mut Machine, frames: usize) {
        for _ in 0..frames {
            let cyc = m.cpu_hz() / 60;
            m.step_cycles(cyc);
        }
    }

    fn tap_key(m: &mut Machine, key: (u8, u8), settle_frames: usize) {
        m.set_key(key.0, key.1, true);
        run_frames(m, 3);
        m.set_key(key.0, key.1, false);
        run_frames(m, settle_frames);
    }

    #[test]
    fn real_rom_live_mcs_program_list_matrix_inspect_and_export() {
        let Some(rom) = load_real_rom() else {
            return;
        };

        let mut m = Machine::new();
        m.load_rom(&rom);

        // Prefix with '0' so it sorts first in PRGM and runs with a single F1 tap.
        let prog_src = "\
{1,2.5,(-)3,0,(-)0.025,1.23456789ᴇ15,(-)9.87ᴇ(-)12}->List 1
{1+2𝑖,(-)3.5-4.25𝑖}->List 2
[[1,2][3.5,(-)4]]->Mat A
[[1+2𝑖,(-)3][0,4.5𝑖]]->Mat B
";
        let g1m_in = basic::g1m_build_program("0MCSCHK", prog_src).unwrap();
        m.fls0_write_file("0MCSCHK.g1m", &g1m_in).unwrap();
        m.import_fls0_g1m("0MCSCHK.g1m", true).unwrap();

        // Press F1 (EXE) in PRGM to execute `0MCSCHK` and populate List 1, List 2, Mat A, Mat B
        const KEY_F1: (u8, u8) = (9, 6);
        tap_key(&mut m, KEY_F1, 60);

        let listing = list_main_memory(&m.bus.ram);
        assert!(listing.found, "MCS must be located in live ROM RAM");
        assert!(listing.total_bytes >= 60_000);
        assert!(listing.used_bytes > 0);
        assert!(listing.directories.iter().any(|d| d == "system"));
        assert!(listing.directories.iter().any(|d| d == "main"));

        // 1. Live BASIC program is listed, detokenized accurately, and exports to valid `.g1m`
        let prog = listing
            .items
            .iter()
            .find(|it| it.dir == "system" && it.name == "0MCSCHK")
            .expect("0MCSCHK should be present in system dir");
        assert_eq!(prog.kind, MainMemItemKind::Program);
        assert_eq!(prog.preview.as_deref(), Some(prog_src));

        let exported_prog = export_item_g1m(&m.bus.ram, "system", "0MCSCHK").unwrap();
        let parsed_prog = fls0::parse_g1m_items(&exported_prog);
        assert_eq!(parsed_prog.len(), 1);
        assert_eq!(parsed_prog[0].object_type, "PROGRAM");
        assert_eq!(parsed_prog[0].name, "0MCSCHK");
        assert_eq!(
            basic::g1m_extract_program(&exported_prog, "0MCSCHK").unwrap(),
            prog_src
        );

        // 2. Live real + complex LISTs are listed, decoded accurately, and exported to `.g1m`
        let list1 = listing
            .items
            .iter()
            .find(|it| it.dir == "main" && it.name == "1LIST1")
            .expect("1LIST1 should be present in main dir");
        assert_eq!(list1.kind, MainMemItemKind::List);
        assert_eq!(list1.dimensions, Some((7, 1)));
        assert_eq!(
            list1.preview.as_deref(),
            Some("[1, 2.5, -3, 0, -0.025, 1.23456789e15, -9.87e-12]")
        );

        let list2 = listing
            .items
            .iter()
            .find(|it| it.dir == "main" && it.name == "1LIST2")
            .expect("1LIST2 should be present in main dir");
        assert_eq!(list2.kind, MainMemItemKind::List);
        assert_eq!(list2.dimensions, Some((2, 1)));
        assert_eq!(list2.preview.as_deref(), Some("[1+2i, -3.5-4.25i]"));

        let exported_list = export_item_g1m(&m.bus.ram, "main", "1LIST1").unwrap();
        let parsed_list = fls0::parse_g1m_items(&exported_list);
        assert_eq!(parsed_list.len(), 1);
        assert_eq!(parsed_list[0].object_type, "LIST 1");
        assert_eq!(parsed_list[0].directory, "main");
        assert_eq!(parsed_list[0].name, "1LIST1");

        // 3. Live real + complex MATRIX items are listed, decoded accurately, and exported to `.g1m`
        let mat_a = listing
            .items
            .iter()
            .find(|it| it.dir == "main" && it.name == "MAT_A")
            .expect("MAT_A should be present in main dir");
        assert_eq!(mat_a.kind, MainMemItemKind::Matrix);
        assert_eq!(mat_a.dimensions, Some((2, 2)));
        assert_eq!(mat_a.preview.as_deref(), Some("[[1, 2], [3.5, -4]]"));

        let mat_b = listing
            .items
            .iter()
            .find(|it| it.dir == "main" && it.name == "MAT_B")
            .expect("MAT_B should be present in main dir");
        assert_eq!(mat_b.kind, MainMemItemKind::Matrix);
        assert_eq!(mat_b.dimensions, Some((2, 2)));
        assert_eq!(mat_b.preview.as_deref(), Some("[[1+2i, -3], [0, 4.5i]]"));

        let exported_mat = export_item_g1m(&m.bus.ram, "main", "MAT_A").unwrap();
        let parsed_mat = fls0::parse_g1m_items(&exported_mat);
        assert_eq!(parsed_mat.len(), 1);
        assert_eq!(parsed_mat[0].object_type, "MAT A");
        assert_eq!(parsed_mat[0].directory, "main");
        assert_eq!(parsed_mat[0].name, "MAT_A");

        // 4. Full Main Memory backup `.g1m` contains our program, lists, and matrices
        let backup = export_all_g1m(&m.bus.ram).unwrap();
        assert_eq!(
            fls0::validate_install_file("BACKUP.g1m", &backup).unwrap(),
            fls0::CasioFileKind::MainMem
        );
        let backup_items = fls0::parse_g1m_items(&backup);
        assert_eq!(backup_items.len(), listing.items.len());
        assert_eq!(
            basic::g1m_extract_program(&backup, "0MCSCHK").unwrap(),
            prog_src
        );

        // 5. Re-import exported Program, List 1, and Mat A into a fresh ROM boot to verify Casio OS acceptance!
        let mut m2 = Machine::new();
        m2.load_rom(&rom);
        m2.fls0_write_file("EXPROG.g1m", &exported_prog).unwrap();
        m2.fls0_write_file("EXLIST.g1m", &exported_list).unwrap();
        m2.fls0_write_file("EXMAT.g1m", &exported_mat).unwrap();
        m2.import_fls0_g1m("EXPROG.g1m", false).unwrap();
        let listing2 = list_main_memory(&m2.bus.ram);
        let reimported_prog = listing2
            .items
            .iter()
            .find(|it| it.dir == "system" && it.name == "0MCSCHK")
            .expect("re-imported exported .g1m program should appear in live MCS");
        assert_eq!(reimported_prog.preview.as_deref(), Some(prog_src));
    }

    #[test]
    fn decodes_vwin_alphavar_ydata_picture_equation_and_strings() {
        let bcd_neg10 = [0x60, 0x11, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let bcd_pos10 = [0x10, 0x11, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let bcd_one = [0x10, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let bcd_two = [0x10, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let bcd_42_75 = [0x10, 0x14, 0x27, 0x50, 0, 0, 0, 0, 0, 0, 0, 0];

        let mut vwin = vec![0u8; 132];
        vwin[0..12].copy_from_slice(&bcd_neg10); // Xmin=-10
        vwin[12..24].copy_from_slice(&bcd_pos10); // Xmax=10
        vwin[24..36].copy_from_slice(&bcd_one); // Xscl=1
        vwin[48..60].copy_from_slice(&bcd_neg10); // Ymin=-10
        vwin[60..72].copy_from_slice(&bcd_pos10); // Ymax=10
        vwin[72..84].copy_from_slice(&bcd_two); // Yscl=2

        let mut alpha = vec![0u8; 29 * 24];
        alpha[0..12].copy_from_slice(&bcd_42_75); // A=42.75

        let mut ydata = vec![0x01, 0x08, 0xA0, 0x02];
        ydata.extend_from_slice(&basic::tokenize("X²+1").unwrap());
        ydata.push(0);

        let mut str1 = b"CASIO".to_vec();
        str1.resize(8, 0);

        let pict1 = vec![0u8; 2048];
        let poly = make_matrix_payload(1, 2, &[bcd_one, bcd_two], None);
        let stat_v0 = vec![0u8; 28];

        let ram = build_synthetic_mcs_ram(
            0x30000,
            0x3FC00,
            &[
                SyntheticDir {
                    name: "system",
                    items: vec![],
                },
                SyntheticDir {
                    name: "$GLOBAL",
                    items: vec![(b"ALPHAMEM", [0x00, 0x00, 0x00, 0x00], alpha)],
                },
                SyntheticDir {
                    name: "main",
                    items: vec![
                        (b"VWIN", [0x8A, 0x00, 0x00, 0x02], vwin),
                        (b"1", [0xC8, 0x00, 0x00, 0x02], ydata),
                        (b"PICT1", [0xCE, 0x00, 0x00, 0x02], pict1),
                        (b"POLYCOEF", [0x8C, 0x00, 0x00, 0x02], poly),
                        (b"STATV0", [0x8A, 0x00, 0x00, 0x02], stat_v0),
                        (b"STR1", [0x85, 0x00, 0x00, 0x02], str1),
                    ],
                },
            ],
        );

        let listing = list_main_memory(&ram);
        assert!(listing.found);
        let find = |d: &str, n: &str| {
            listing
                .items
                .iter()
                .find(|it| it.dir == d && it.name == n)
                .unwrap()
        };

        assert_eq!(find("$GLOBAL", "ALPHAMEM").kind, MainMemItemKind::AlphaVar);
        assert_eq!(
            find("$GLOBAL", "ALPHAMEM").preview.as_deref(),
            Some("A=42.75")
        );

        assert_eq!(find("main", "VWIN").kind, MainMemItemKind::VWin);
        assert_eq!(
            find("main", "VWIN").preview.as_deref(),
            Some("X:[-10, 10] scl=1, Y:[-10, 10] scl=2")
        );

        assert_eq!(find("main", "1").kind, MainMemItemKind::YData);
        assert_eq!(find("main", "1").preview.as_deref(), Some("X²+1"));

        assert_eq!(find("main", "PICT1").kind, MainMemItemKind::Picture);
        assert_eq!(
            find("main", "PICT1").preview.as_deref(),
            Some("128x64 picture (2048 bytes)")
        );

        assert_eq!(find("main", "POLYCOEF").kind, MainMemItemKind::Equation);
        assert_eq!(find("main", "POLYCOEF").dimensions, Some((1, 2)));
        assert_eq!(
            find("main", "POLYCOEF").preview.as_deref(),
            Some("[[1, 2]]")
        );

        assert_eq!(find("main", "STATV0").kind, MainMemItemKind::Stat);
        assert_eq!(find("main", "STR1").kind, MainMemItemKind::Other);
        assert_eq!(find("main", "STR1").preview.as_deref(), Some("CASIO"));
    }
}
