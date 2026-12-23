//! Casio fx-9860GII `fls0` Storage Memory filesystem (`0x0027_0000..0x0040_0000`)
//! and `.g1a`/`.g1m`/`.g2m` container inspection.
//!
//! Layout verified directly against physical SH7305 fx-9860GII NOR flash dumps:
//! - 25 × 64 KiB sectors (`0x27_0000..=0x3F_0000`): 1 active control/metadata sector
//!   plus 24 data sectors (1.5 MiB total storage).
//! - Control sector starts with 25 × 32-byte block descriptors (`tag = 0x42`),
//!   followed by 32-byte folder (`0x51 0x10`), file (`0x51 0x20`), and fragment
//!   (`0x51 0x30`) records up to `0xFFE0`, and ends with footer `01 00 00 01` at `0xFFE0`.
//! - Deleted records have byte 0 cleared to `0x01` and ID bytes `[2..4]` zeroed.
//! - Add-in (`.g1a`/`.g2a`) fragments use class `0x0002` and 8 KiB (`0x2000`) alignment
//!   for SH-4A MMU page mapping; regular files use class `0x0001` and 16-byte alignment.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;

pub const FLS0_START: usize = 0x0027_0000;
pub const FLS0_END: usize = 0x0040_0000;
pub const SECTOR_SIZE: usize = 0x10000; // 64 KiB
pub const FLS0_SECTOR_COUNT: usize = (FLS0_END - FLS0_START) / SECTOR_SIZE; // 25
pub const FLS0_DATA_SECTORS: usize = FLS0_SECTOR_COUNT - 1; // 24
pub const FLS0_TOTAL_BYTES: usize = FLS0_DATA_SECTORS * SECTOR_SIZE; // 1.5 MiB

const RECORD_SIZE: usize = 32;
const BLOCK_TABLE_BYTES: usize = FLS0_SECTOR_COUNT * RECORD_SIZE; // 0x0320
const FOOTER_OFFSET: usize = 0xFFE0;
const MAX_DIR_RECORDS: usize = (FOOTER_OFFSET - BLOCK_TABLE_BYTES) / RECORD_SIZE; // 2022

const TAG_BLOCK: u8 = 0x42;
const STATUS_ACTIVE: u8 = 0x51;
const STATUS_DELETED: u8 = 0x01;
const STATUS_UNCOMMITTED: u8 = 0xD1;

const KIND_FOLDER: u8 = 0x10;
const KIND_FILE: u8 = 0x20;
const KIND_FRAG: u8 = 0x30;

const CLASS_DATA: u16 = 0x0001;
const CLASS_ADDIN: u16 = 0x0002;

const ALIGN_DATA: usize = 0x0010;
const ALIGN_ADDIN: usize = 0x2000;

const PARENT_ROOT: u32 = 0xFFFF_FFFF;
const BLK_STATUS_CONTROL: u16 = 0x00FF;
const BLK_STATUS_ALLOC: u16 = 0x0000;
const BLK_STATUS_FREE: u16 = 0xFFFF;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CasioFileKind {
    AddIn,
    MainMem,
    Other,
}

impl CasioFileKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AddIn => "g1a",
            Self::MainMem => "g1m",
            Self::Other => "file",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddInMetadata {
    pub internal_name: String,
    pub version: String,
    pub date: String,
    pub icon_rows: [u32; 18],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct G1mObjectSummary {
    pub object_type: String,
    pub directory: String,
    pub name: String,
    pub size: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fls0FileEntry {
    pub name: String,
    pub folder: Option<String>,
    pub size: usize,
    pub kind: CasioFileKind,
    pub addin: Option<AddInMetadata>,
    pub g1m_items: Vec<G1mObjectSummary>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fls0Listing {
    pub formatted: bool,
    pub total_bytes: usize,
    pub used_bytes: usize,
    pub free_bytes: usize,
    pub reclaimable_bytes: usize,
    pub root_folders: Vec<String>,
    pub files: Vec<Fls0FileEntry>,
}

#[derive(Clone, Copy, Debug)]
struct BlockDesc {
    phys_addr: u32,
    status: u16,
    erase_count: u32,
}

#[derive(Clone, Debug)]
struct FolderRec {
    id: u16,
    parent: u32,
    name: String,
}

#[derive(Clone, Debug)]
struct FileRec {
    slot: usize,
    id: u16,
    parent: u32,
    name: String,
}

#[derive(Clone, Copy, Debug)]
struct FragRec {
    slot: usize,
    status: u8,
    frag_id: u16,
    file_id: u16,
    class: u16,
    total_frags: u16,
    frag_index: u16,
    lblk: u16,
    offset: u16,
    size: usize,
}

struct ParsedVolume {
    control_phys: usize,
    blocks: [BlockDesc; FLS0_SECTOR_COUNT],
    lblk_to_phys: HashMap<u16, usize>,
    folders: Vec<FolderRec>,
    files: Vec<FileRec>,
    frags: Vec<FragRec>,
    has_uncommitted: bool,
    next_record_slot: usize,
}

fn align_up(v: usize, align: usize) -> usize {
    (v + align - 1) & !(align - 1)
}

fn read_be16(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}

fn read_be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn decode_utf16_name(bytes: &[u8]) -> String {
    let mut out = String::new();
    for &pair in bytes.as_chunks::<2>().0 {
        let ch = u16::from_be_bytes(pair);
        if ch == 0xFFFF || ch == 0x0000 {
            break;
        }
        if let Some(c) = char::from_u32(ch as u32) {
            out.push(c);
        }
    }
    out
}

fn encode_utf16_name(name: &str, out: &mut [u8; 24]) {
    out.fill(0xFF);
    for (i, ch) in name.chars().take(12).enumerate() {
        let code = ch as u32;
        let u = if code <= 0xFFFF {
            code as u16
        } else {
            b'?' as u16
        };
        let bytes = u.to_be_bytes();
        out[i * 2] = bytes[0];
        out[i * 2 + 1] = bytes[1];
    }
}

/// Normalizes a user-supplied filename into Casio `fls0` 8.3 format (max 12 UTF-16 chars).
///
/// Preserves Casio's lowercase extension convention for `.g1a`, `.g2a`, `.g1m`, `.g2m`,
/// `.g1r`, `.g2r`, `.g1e`, `.g2e` and uppercases the stem.
pub fn normalize_fls0_filename(raw: &str) -> Result<String, String> {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("").trim();
    if base.is_empty() {
        return Err("Filename is empty.".to_string());
    }

    let sanitize_char = |c: char| -> Option<char> {
        if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '@' | '$') {
            Some(c.to_ascii_uppercase())
        } else if c == ' ' {
            Some('_')
        } else {
            None
        }
    };

    let (stem_raw, ext_raw) = match base.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, Some(e)),
        _ => (base, None),
    };

    let stem: String = stem_raw.chars().filter_map(sanitize_char).take(8).collect();
    if stem.is_empty() {
        return Err(format!(
            "Filename '{raw}' contains no valid Casio characters."
        ));
    }

    if let Some(ext_raw) = ext_raw {
        let ext_upper: String = ext_raw.chars().filter_map(sanitize_char).take(3).collect();
        if ext_upper.is_empty() {
            return Ok(stem);
        }
        let ext_final = match ext_upper.as_str() {
            "G1A" | "G2A" | "G1M" | "G2M" | "G1R" | "G2R" | "G1E" | "G2E" | "G1S" | "G2S" => {
                ext_upper.to_ascii_lowercase()
            }
            _ => ext_upper,
        };
        Ok(format!("{stem}.{ext_final}"))
    } else {
        Ok(stem)
    }
}

fn is_addin_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".g1a") || lower.ends_with(".g2a")
}

fn is_mainmem_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".g1m")
        || lower.ends_with(".g2m")
        || lower.ends_with(".g1r")
        || lower.ends_with(".g2r")
}

fn decode_inverted_header(data: &[u8]) -> Option<[u8; 32]> {
    if data.len() < 32 {
        return None;
    }
    let mut hdr = [0u8; 32];
    for (i, &b) in data[..32].iter().enumerate() {
        hdr[i] = b ^ 0xFF;
    }
    if &hdr[0..8] == b"USBPower" {
        Some(hdr)
    } else {
        None
    }
}

fn trim_ascii(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    bytes[..end]
        .iter()
        .map(|&b| {
            if (0x20..=0x7E).contains(&b) {
                b as char
            } else {
                ' '
            }
        })
        .collect::<String>()
        .trim()
        .to_string()
}

/// Parses `.g1a`/`.g2a` metadata (internal name, version, date, 30×18 icon).
pub fn parse_g1a_metadata(data: &[u8]) -> Option<AddInMetadata> {
    if data.len() < 0x200 {
        return None;
    }
    let hdr = decode_inverted_header(data)?;
    if hdr[8] != 0xF3 {
        return None;
    }
    let internal_name = trim_ascii(&data[0x20..0x2B]);
    let version = trim_ascii(&data[0x30..0x3A]);
    let date = trim_ascii(&data[0x3C..0x4A]);
    let mut icon_rows = [0u32; 18];
    for (row, dst) in icon_rows.iter_mut().enumerate() {
        let off = 0x4C + row * 4;
        *dst = read_be32(&data[off..off + 4]);
    }
    Some(AddInMetadata {
        internal_name,
        version,
        date,
        icon_rows,
    })
}

/// Parses `.g1m`/`.g2m`/`.g1r` container sub-objects (PROGRAM, LIST, MATRIX, SETUP, etc.).
pub fn parse_g1m_items(data: &[u8]) -> Vec<G1mObjectSummary> {
    let Some(hdr) = decode_inverted_header(data) else {
        return Vec::new();
    };
    // 0x62 ('b') = G1M/G2M main memory container; 0x31/0x00 also appear in some variants.
    if hdr[8] == 0xF3 {
        return Vec::new();
    }
    let declared_count = read_be16(&hdr[0x1E..0x20]) as usize;
    let mut items = Vec::new();
    let mut off = 0x20usize;
    let limit = declared_count.min(256);
    while items.len() < limit && off + 0x2C <= data.len() {
        let oh = &data[off..off + 0x2C];
        let obj_type = trim_ascii(&oh[0..19]);
        if obj_type.is_empty() {
            break;
        }
        let directory = trim_ascii(&oh[20..28]);
        let name = trim_ascii(&oh[28..36]);
        let size = read_be32(&oh[37..41]) as usize;
        if off + 0x2C + size > data.len() {
            break;
        }
        items.push(G1mObjectSummary {
            object_type: obj_type,
            directory,
            name,
            size,
        });
        off += 0x2C + size;
    }
    items
}

/// Validates a file intended for `fls0` installation and classifies it.
pub fn validate_install_file(filename: &str, data: &[u8]) -> Result<CasioFileKind, String> {
    if data.is_empty() {
        return Err("File is empty.".to_string());
    }
    if data.len() > FLS0_TOTAL_BYTES {
        return Err(format!(
            "File is too large ({} bytes; max Storage Memory is {} bytes).",
            data.len(),
            FLS0_TOTAL_BYTES
        ));
    }

    if is_addin_filename(filename) {
        if data.len() < 0x200 {
            return Err("Invalid .g1a add-in: smaller than 512-byte header.".to_string());
        }
        let Some(hdr) = decode_inverted_header(data) else {
            return Err("Invalid .g1a add-in: missing Casio USBPower header.".to_string());
        };
        if hdr[8] != 0xF3 {
            return Err(format!(
                "Invalid .g1a add-in: expected type 0xF3, got 0x{:02X}.",
                hdr[8]
            ));
        }
        return Ok(CasioFileKind::AddIn);
    }

    if is_mainmem_filename(filename) {
        if decode_inverted_header(data).is_none() {
            return Err("Invalid .g1m/.g2m file: missing Casio USBPower header.".to_string());
        }
        return Ok(CasioFileKind::MainMem);
    }

    if parse_g1a_metadata(data).is_some() {
        Ok(CasioFileKind::AddIn)
    } else if !parse_g1m_items(data).is_empty() {
        Ok(CasioFileKind::MainMem)
    } else {
        Ok(CasioFileKind::Other)
    }
}

fn find_control_sector(flash: &[u8]) -> Option<usize> {
    if flash.len() < FLS0_END {
        return None;
    }
    for sec_idx in 0..FLS0_SECTOR_COUNT {
        let base = FLS0_START + sec_idx * SECTOR_SIZE;
        let sec = &flash[base..base + SECTOR_SIZE];
        if sec[0..4] != [TAG_BLOCK, 0x00, 0x00, 0x01] {
            continue;
        }
        if sec[FOOTER_OFFSET..FOOTER_OFFSET + 4] != [0x01, 0x00, 0x00, 0x01] {
            continue;
        }
        // Verify this sector has a block descriptor pointing to itself with status 0x00FF
        let mut self_is_ctrl = false;
        for i in 0..FLS0_SECTOR_COUNT {
            let rec = &sec[i * RECORD_SIZE..(i + 1) * RECORD_SIZE];
            if rec[0] != TAG_BLOCK {
                self_is_ctrl = false;
                break;
            }
            let phys = read_be32(&rec[4..8]) as usize;
            let status = read_be16(&rec[8..10]);
            if phys == base && status == BLK_STATUS_CONTROL {
                self_is_ctrl = true;
            }
        }
        if self_is_ctrl {
            return Some(base);
        }
    }
    None
}

fn parse_volume(flash: &[u8]) -> Option<ParsedVolume> {
    let control_phys = find_control_sector(flash)?;
    let sec = &flash[control_phys..control_phys + SECTOR_SIZE];

    let mut blocks = [BlockDesc {
        phys_addr: 0,
        status: BLK_STATUS_FREE,
        erase_count: 1,
    }; FLS0_SECTOR_COUNT];
    let mut lblk_to_phys = HashMap::new();

    for (i, dst) in blocks.iter_mut().enumerate() {
        let rec = &sec[i * RECORD_SIZE..(i + 1) * RECORD_SIZE];
        let phys_addr = read_be32(&rec[4..8]);
        let status = read_be16(&rec[8..10]);
        let lblk = read_be16(&rec[10..12]);
        let erase_count = read_be32(&rec[16..20]);
        *dst = BlockDesc {
            phys_addr,
            status,
            erase_count,
        };
        if status == BLK_STATUS_ALLOC
            && (FLS0_START..FLS0_END).contains(&(phys_addr as usize))
            && (phys_addr as usize).is_multiple_of(SECTOR_SIZE)
        {
            lblk_to_phys.insert(lblk, phys_addr as usize);
        }
    }

    let mut folders = Vec::new();
    let mut files = Vec::new();
    let mut frags = Vec::new();
    let mut has_uncommitted = false;
    let mut next_record_slot = MAX_DIR_RECORDS;

    for slot in 0..MAX_DIR_RECORDS {
        let off = BLOCK_TABLE_BYTES + slot * RECORD_SIZE;
        let rec = &sec[off..off + RECORD_SIZE];
        if rec[0] == 0xFF {
            next_record_slot = slot;
            break;
        }
        let status = rec[0];
        if status == STATUS_UNCOMMITTED {
            has_uncommitted = true;
        }
        let kind = rec[1];
        match kind {
            KIND_FOLDER if status == STATUS_ACTIVE => {
                folders.push(FolderRec {
                    id: read_be16(&rec[2..4]),
                    parent: read_be32(&rec[4..8]),
                    name: decode_utf16_name(&rec[8..32]),
                });
            }
            KIND_FILE if status == STATUS_ACTIVE => {
                files.push(FileRec {
                    slot,
                    id: read_be16(&rec[2..4]),
                    parent: read_be32(&rec[4..8]),
                    name: decode_utf16_name(&rec[8..32]),
                });
            }
            KIND_FRAG if matches!(status, STATUS_ACTIVE | STATUS_DELETED | STATUS_UNCOMMITTED) => {
                frags.push(FragRec {
                    slot,
                    status,
                    frag_id: read_be16(&rec[2..4]),
                    file_id: read_be16(&rec[6..8]),
                    class: read_be16(&rec[8..10]),
                    total_frags: read_be16(&rec[10..12]),
                    frag_index: read_be16(&rec[12..14]),
                    lblk: read_be16(&rec[14..16]),
                    offset: read_be16(&rec[16..18]),
                    size: (read_be16(&rec[18..20]) as usize) + 1,
                });
            }
            _ => {}
        }
    }

    Some(ParsedVolume {
        control_phys,
        blocks,
        lblk_to_phys,
        folders,
        files,
        frags,
        has_uncommitted,
        next_record_slot,
    })
}

fn mark_sector_dirty(dirty_mask: &mut u64, phys_addr: usize) {
    let sector = phys_addr >> 16;
    if sector < 64 {
        *dirty_mask |= 1u64 << sector;
    }
}

fn init_empty_volume(flash: &mut [u8], dirty_mask: &mut u64) -> Result<(), String> {
    if flash.len() < FLS0_END {
        return Err("Flash image is smaller than 4 MiB.".to_string());
    }
    flash[FLS0_START..FLS0_END].fill(0xFF);
    write_control_header(flash, FLS0_START, None);
    for sec in 0..FLS0_SECTOR_COUNT {
        mark_sector_dirty(dirty_mask, FLS0_START + sec * SECTOR_SIZE);
    }
    Ok(())
}

/// Formats an empty `fls0` Storage Memory volume in flash if one is not already present.
pub fn ensure_formatted(flash: &mut [u8], dirty_mask: &mut u64) -> Result<(), String> {
    if parse_volume(flash).is_none() {
        init_empty_volume(flash, dirty_mask)?;
    }
    Ok(())
}

fn write_control_header(
    flash: &mut [u8],
    control_phys: usize,
    erase_counts: Option<&[u32; FLS0_SECTOR_COUNT]>,
) {
    let sec = &mut flash[control_phys..control_phys + SECTOR_SIZE];
    sec.fill(0xFF);

    for i in 0..FLS0_SECTOR_COUNT {
        let phys = (FLS0_START + i * SECTOR_SIZE) as u32;
        let rec = &mut sec[i * RECORD_SIZE..(i + 1) * RECORD_SIZE];
        rec.fill(0xFF);
        rec[0] = TAG_BLOCK;
        let rec_no = (i as u32) + 1;
        rec[1] = (rec_no >> 16) as u8;
        rec[2] = (rec_no >> 8) as u8;
        rec[3] = rec_no as u8;
        rec[4..8].copy_from_slice(&phys.to_be_bytes());
        if phys as usize == control_phys {
            rec[8..10].copy_from_slice(&BLK_STATUS_CONTROL.to_be_bytes());
            rec[10..12].copy_from_slice(&1u16.to_be_bytes());
        } else {
            rec[8..10].copy_from_slice(&BLK_STATUS_FREE.to_be_bytes());
            rec[10..12].copy_from_slice(&0xFFFFu16.to_be_bytes());
        }
        let ec = erase_counts.map_or(1, |c| c[i].max(1));
        rec[16..20].copy_from_slice(&ec.to_be_bytes());
    }

    // Committed clean control-sector footer (01 00 00 01; other values trigger recovery optimization)
    sec[FOOTER_OFFSET..FOOTER_OFFSET + 4].copy_from_slice(&[0x01, 0x00, 0x00, 0x01]);
}

fn assemble_file_bytes(flash: &[u8], vol: &ParsedVolume, file_id: u16) -> Option<Vec<u8>> {
    let mut file_frags: Vec<&FragRec> = vol
        .frags
        .iter()
        .filter(|f| f.status == STATUS_ACTIVE && f.file_id == file_id)
        .collect();
    if file_frags.is_empty() {
        return Some(Vec::new());
    }
    file_frags.sort_by_key(|f| f.frag_index);
    let expected = file_frags[0].total_frags as usize;
    if file_frags.len() != expected {
        return None;
    }

    let total_len: usize = file_frags.iter().map(|f| f.size).sum();
    let mut out = Vec::with_capacity(total_len);
    for (i, frag) in file_frags.iter().enumerate() {
        if frag.frag_index as usize != i + 1 {
            return None;
        }
        let phys = *vol.lblk_to_phys.get(&frag.lblk)?;
        let start = phys + frag.offset as usize;
        let end = start + frag.size;
        if end > phys + SECTOR_SIZE || end > flash.len() {
            return None;
        }
        out.extend_from_slice(&flash[start..end]);
    }
    Some(out)
}

fn folder_name_for(vol: &ParsedVolume, parent: u32) -> Option<String> {
    if parent == PARENT_ROOT {
        return None;
    }
    let parent_id = (parent & 0xFFFF) as u16;
    vol.folders
        .iter()
        .find(|f| f.id == parent_id)
        .map(|f| f.name.clone())
}

/// Lists all active files and storage statistics in `fls0`.
pub fn list_files(flash: &[u8]) -> Fls0Listing {
    let Some(vol) = parse_volume(flash) else {
        return Fls0Listing {
            formatted: false,
            total_bytes: FLS0_TOTAL_BYTES,
            used_bytes: 0,
            free_bytes: FLS0_TOTAL_BYTES,
            reclaimable_bytes: 0,
            root_folders: Vec::new(),
            files: Vec::new(),
        };
    };

    let mut files = Vec::new();
    let mut live_bytes = 0usize;

    for f in &vol.files {
        let Some(data) = assemble_file_bytes(flash, &vol, f.id) else {
            continue;
        };
        let size = data.len();
        live_bytes += size;

        let addin = parse_g1a_metadata(&data);
        let g1m_items = if addin.is_none() {
            parse_g1m_items(&data)
        } else {
            Vec::new()
        };
        let kind = if addin.is_some() || is_addin_filename(&f.name) {
            CasioFileKind::AddIn
        } else if !g1m_items.is_empty() || is_mainmem_filename(&f.name) {
            CasioFileKind::MainMem
        } else {
            CasioFileKind::Other
        };

        files.push(Fls0FileEntry {
            name: f.name.clone(),
            folder: folder_name_for(&vol, f.parent),
            size,
            kind,
            addin,
            g1m_items,
        });
    }

    let free_sectors = vol
        .blocks
        .iter()
        .filter(|b| b.status == BLK_STATUS_FREE)
        .count();
    let tail_free = tail_block_free_bytes(flash, &vol);
    let immediate_free = free_sectors * SECTOR_SIZE + tail_free;
    let allocated_space = FLS0_TOTAL_BYTES.saturating_sub(immediate_free);
    let reclaimable_bytes = allocated_space.saturating_sub(live_bytes);

    let root_folders: Vec<String> = vol
        .folders
        .iter()
        .filter(|f| f.parent == PARENT_ROOT)
        .map(|f| f.name.clone())
        .collect();

    Fls0Listing {
        formatted: true,
        total_bytes: FLS0_TOTAL_BYTES,
        used_bytes: live_bytes,
        free_bytes: immediate_free,
        reclaimable_bytes,
        root_folders,
        files,
    }
}

fn block_high_water_mark(flash: &[u8], vol: &ParsedVolume, lblk: u16) -> usize {
    let mut end = 0usize;
    for f in &vol.frags {
        if f.lblk == lblk {
            end = end.max(f.offset as usize + f.size);
        }
    }
    if let Some(&phys) = vol.lblk_to_phys.get(&lblk) {
        let sec = &flash[phys..phys + SECTOR_SIZE];
        if let Some(last_non_ff) = sec.iter().rposition(|&b| b != 0xFF) {
            end = end.max(last_non_ff + 1);
        }
    }
    end.min(SECTOR_SIZE)
}

fn tail_block_free_bytes(flash: &[u8], vol: &ParsedVolume) -> usize {
    let Some(&max_lblk) = vol.lblk_to_phys.keys().max() else {
        return 0;
    };
    let used = block_high_water_mark(flash, vol, max_lblk);
    SECTOR_SIZE.saturating_sub(used)
}

/// Reads an active root file from `fls0` (case-insensitive match).
pub fn read_file(flash: &[u8], name: &str) -> Result<Vec<u8>, String> {
    let vol =
        parse_volume(flash).ok_or_else(|| "Storage Memory (fls0) is not formatted.".to_string())?;
    let target = name.trim();
    let file = vol
        .files
        .iter()
        .find(|f| f.parent == PARENT_ROOT && f.name.eq_ignore_ascii_case(target))
        .or_else(|| {
            vol.files
                .iter()
                .find(|f| f.name.eq_ignore_ascii_case(target))
        })
        .ok_or_else(|| format!("File '{target}' not found in Storage Memory."))?;
    assemble_file_bytes(flash, &vol, file.id)
        .ok_or_else(|| format!("File '{target}' has incomplete or corrupted fragments."))
}

fn mark_file_deleted(flash: &mut [u8], dirty_mask: &mut u64, vol: &ParsedVolume, file: &FileRec) {
    let ctrl = vol.control_phys;
    let file_off = ctrl + BLOCK_TABLE_BYTES + file.slot * RECORD_SIZE;
    flash[file_off] = STATUS_DELETED;
    flash[file_off + 2] = 0x00;
    flash[file_off + 3] = 0x00;

    for frag in &vol.frags {
        if frag.status == STATUS_ACTIVE && frag.file_id == file.id {
            let frag_off = ctrl + BLOCK_TABLE_BYTES + frag.slot * RECORD_SIZE;
            flash[frag_off] = STATUS_DELETED;
            flash[frag_off + 2] = 0x00;
            flash[frag_off + 3] = 0x00;
        }
    }
    mark_sector_dirty(dirty_mask, ctrl);
}

/// Deletes an active file from `fls0` (case-insensitive match).
pub fn delete_file(flash: &mut [u8], dirty_mask: &mut u64, name: &str) -> Result<bool, String> {
    let Some(vol) = parse_volume(flash) else {
        return Ok(false);
    };
    let target = name.trim();
    let Some(file) = vol
        .files
        .iter()
        .find(|f| f.parent == PARENT_ROOT && f.name.eq_ignore_ascii_case(target))
        .or_else(|| {
            vol.files
                .iter()
                .find(|f| f.name.eq_ignore_ascii_case(target))
        })
    else {
        return Ok(false);
    };
    mark_file_deleted(flash, dirty_mask, &vol, file);
    Ok(true)
}

/// Compacts all live folders and files cleanly onto fresh sectors, reclaiming deleted space.
pub fn optimize(flash: &mut [u8], dirty_mask: &mut u64) -> Result<(), String> {
    let Some(vol) = parse_volume(flash) else {
        return init_empty_volume(flash, dirty_mask);
    };

    // Snapshot live folders and files before erasing
    let live_folders: Vec<(u16, u32, String)> = vol
        .folders
        .iter()
        .map(|f| (f.id, f.parent, f.name.clone()))
        .collect();

    let mut live_files: Vec<(u32, String, u16, Vec<u8>)> = Vec::new();
    for f in &vol.files {
        let Some(bytes) = assemble_file_bytes(flash, &vol, f.id) else {
            continue;
        };
        let class = vol
            .frags
            .iter()
            .find(|fr| fr.status == STATUS_ACTIVE && fr.file_id == f.id)
            .map_or_else(
                || {
                    if is_addin_filename(&f.name) {
                        CLASS_ADDIN
                    } else {
                        CLASS_DATA
                    }
                },
                |fr| fr.class,
            );
        live_files.push((f.parent, f.name.clone(), class, bytes));
    }

    let mut erase_counts = [1u32; FLS0_SECTOR_COUNT];
    for (i, b) in vol.blocks.iter().enumerate() {
        erase_counts[i] = b.erase_count.saturating_add(1);
    }

    let new_ctrl_phys = FLS0_START;

    flash[FLS0_START..FLS0_END].fill(0xFF);
    write_control_header(flash, new_ctrl_phys, Some(&erase_counts));

    // Re-insert folders first, then files tightly packed
    let mut slot = 0usize;
    let mut folder_id_map: BTreeMap<u16, u16> = BTreeMap::new();
    for (idx, (old_id, _, _)) in live_folders.iter().enumerate() {
        folder_id_map.insert(*old_id, (idx as u16) + 1);
    }
    for (old_id, parent, name) in &live_folders {
        if slot >= MAX_DIR_RECORDS {
            return Err("Storage Memory directory table full during optimize.".to_string());
        }
        let new_id = folder_id_map[old_id];
        let new_parent = if *parent == PARENT_ROOT {
            PARENT_ROOT
        } else {
            let pid = (*parent & 0xFFFF) as u16;
            let mapped = folder_id_map.get(&pid).copied().unwrap_or(pid);
            0x0110_0000 | (mapped as u32)
        };
        write_name_record(
            flash,
            new_ctrl_phys,
            slot,
            KIND_FOLDER,
            new_id,
            new_parent,
            name,
        );
        slot += 1;
    }

    // Allocate data blocks from 0x3F_0000 downward (matching factory Casio layout)
    let mut next_block_idx = FLS0_SECTOR_COUNT - 1; // 24 -> 0x3F_0000
    let mut cur_lblk: u16 = 0;
    let mut cur_phys: usize = 0;
    let mut cur_cursor: usize = SECTOR_SIZE;
    let mut next_frag_id: u16 = 1;

    for (fid, (parent, name, class, bytes)) in (1u16..).zip(live_files.iter()) {
        let new_parent = if *parent == PARENT_ROOT {
            PARENT_ROOT
        } else {
            let pid = (*parent & 0xFFFF) as u16;
            let mapped = folder_id_map.get(&pid).copied().unwrap_or(pid);
            0x0110_0000 | (mapped as u32)
        };
        let align = if *class == CLASS_ADDIN {
            ALIGN_ADDIN
        } else {
            ALIGN_DATA
        };

        let mut chunks: Vec<(u16, u16, usize)> = Vec::new();
        let mut remaining = bytes.as_slice();
        while !remaining.is_empty() {
            let aligned = align_up(cur_cursor, align);
            if aligned >= SECTOR_SIZE {
                if next_block_idx == 0 {
                    return Err("Storage Memory full during optimize.".to_string());
                }
                cur_lblk += 1;
                cur_phys = FLS0_START + next_block_idx * SECTOR_SIZE;
                set_block_allocated(flash, new_ctrl_phys, next_block_idx, cur_lblk);
                next_block_idx -= 1;
                cur_cursor = 0;
            } else {
                cur_cursor = aligned;
            }
            let take = remaining.len().min(SECTOR_SIZE - cur_cursor);
            flash[cur_phys + cur_cursor..cur_phys + cur_cursor + take]
                .copy_from_slice(&remaining[..take]);
            chunks.push((cur_lblk, cur_cursor as u16, take));
            cur_cursor += take;
            remaining = &remaining[take..];
        }

        if slot + 1 + chunks.len() > MAX_DIR_RECORDS {
            return Err("Storage Memory directory table full during optimize.".to_string());
        }
        write_name_record(flash, new_ctrl_phys, slot, KIND_FILE, fid, new_parent, name);
        slot += 1;

        let total_frags = chunks.len() as u16;
        for (i, &(lblk, off, size)) in chunks.iter().enumerate() {
            let frid = next_frag_id;
            next_frag_id += 1;
            write_frag_record(
                flash,
                new_ctrl_phys,
                slot,
                frid,
                fid,
                *class,
                total_frags,
                (i as u16) + 1,
                lblk,
                off,
                size,
            );
            slot += 1;
        }
    }

    for sec in 0..FLS0_SECTOR_COUNT {
        mark_sector_dirty(dirty_mask, FLS0_START + sec * SECTOR_SIZE);
    }
    Ok(())
}

fn set_block_allocated(flash: &mut [u8], ctrl_phys: usize, desc_index: usize, lblk: u16) {
    let off = ctrl_phys + desc_index * RECORD_SIZE;
    flash[off + 8..off + 10].copy_from_slice(&BLK_STATUS_ALLOC.to_be_bytes());
    flash[off + 10..off + 12].copy_from_slice(&lblk.to_be_bytes());
}

fn write_name_record(
    flash: &mut [u8],
    ctrl_phys: usize,
    slot: usize,
    kind: u8,
    id: u16,
    parent: u32,
    name: &str,
) {
    let off = ctrl_phys + BLOCK_TABLE_BYTES + slot * RECORD_SIZE;
    let rec = &mut flash[off..off + RECORD_SIZE];
    rec.fill(0xFF);
    rec[0] = STATUS_ACTIVE;
    rec[1] = kind;
    rec[2..4].copy_from_slice(&id.to_be_bytes());
    rec[4..8].copy_from_slice(&parent.to_be_bytes());
    let mut name_buf = [0xFFu8; 24];
    encode_utf16_name(name, &mut name_buf);
    rec[8..32].copy_from_slice(&name_buf);
}

#[allow(clippy::too_many_arguments)]
fn write_frag_record(
    flash: &mut [u8],
    ctrl_phys: usize,
    slot: usize,
    frag_id: u16,
    file_id: u16,
    class: u16,
    total_frags: u16,
    frag_index: u16,
    lblk: u16,
    offset: u16,
    size: usize,
) {
    let off = ctrl_phys + BLOCK_TABLE_BYTES + slot * RECORD_SIZE;
    let rec = &mut flash[off..off + RECORD_SIZE];
    rec.fill(0xFF);
    rec[0] = STATUS_ACTIVE;
    rec[1] = KIND_FRAG;
    rec[2..4].copy_from_slice(&frag_id.to_be_bytes());
    rec[4] = 0x01;
    rec[5] = KIND_FILE;
    rec[6..8].copy_from_slice(&file_id.to_be_bytes());
    rec[8..10].copy_from_slice(&class.to_be_bytes());
    rec[10..12].copy_from_slice(&total_frags.to_be_bytes());
    rec[12..14].copy_from_slice(&frag_index.to_be_bytes());
    rec[14..16].copy_from_slice(&lblk.to_be_bytes());
    rec[16..18].copy_from_slice(&offset.to_be_bytes());
    let sz_m1 = (size - 1) as u16;
    rec[18..20].copy_from_slice(&sz_m1.to_be_bytes());
}

struct PlannedChunk {
    desc_idx: Option<usize>,
    lblk: u16,
    phys: usize,
    offset: u16,
    size: usize,
}

fn plan_allocation(
    flash: &[u8],
    vol: &ParsedVolume,
    len: usize,
    align: usize,
) -> Option<Vec<PlannedChunk>> {
    let mut free_descs: Vec<(usize, usize)> = vol
        .blocks
        .iter()
        .enumerate()
        .filter(|(_, b)| b.status == BLK_STATUS_FREE)
        .map(|(idx, b)| (idx, b.phys_addr as usize))
        .collect();
    // Prefer higher physical sectors first if available, or sequential
    free_descs.reverse();

    let mut max_lblk = vol.lblk_to_phys.keys().copied().max().unwrap_or(0);
    let mut plan = Vec::new();
    let mut rem = len;

    // Try appending into the tail allocated block first
    if max_lblk > 0
        && let Some(&tail_phys) = vol.lblk_to_phys.get(&max_lblk)
    {
        let start = align_up(block_high_water_mark(flash, vol, max_lblk), align);
        if start < SECTOR_SIZE {
            let take = rem.min(SECTOR_SIZE - start);
            plan.push(PlannedChunk {
                desc_idx: None,
                lblk: max_lblk,
                phys: tail_phys,
                offset: start as u16,
                size: take,
            });
            rem -= take;
        }
    }

    while rem > 0 {
        let (desc_idx, phys) = free_descs.pop()?;
        max_lblk = max_lblk.checked_add(1)?;
        let take = rem.min(SECTOR_SIZE);
        plan.push(PlannedChunk {
            desc_idx: Some(desc_idx),
            lblk: max_lblk,
            phys,
            offset: 0,
            size: take,
        });
        rem -= take;
    }

    let needed_slots = 1 + plan.len();
    if vol.next_record_slot + needed_slots > MAX_DIR_RECORDS {
        return None;
    }
    Some(plan)
}

fn next_unique_id<I: Iterator<Item = u16>>(used: I) -> u16 {
    let mut max_id = 0u16;
    for id in used {
        if id != 0xFFFF {
            max_id = max_id.max(id);
        }
    }
    max_id.saturating_add(1).max(1)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallResult {
    pub filename: String,
    pub kind: CasioFileKind,
    pub size: usize,
    pub replaced: bool,
    pub optimized: bool,
}

/// Installs (or replaces) a file in `fls0` Storage Memory root directory.
/// Automatically compacts `fls0` if deleted/fragmented space is blocking allocation.
pub fn write_file(
    flash: &mut [u8],
    dirty_mask: &mut u64,
    raw_name: &str,
    data: &[u8],
) -> Result<InstallResult, String> {
    let filename = normalize_fls0_filename(raw_name)?;
    let kind = validate_install_file(&filename, data)?;

    if parse_volume(flash).is_none() {
        init_empty_volume(flash, dirty_mask)?;
    }

    let mut replaced = false;
    if let Some(vol) = parse_volume(flash)
        && let Some(existing) = vol
            .files
            .iter()
            .find(|f| f.parent == PARENT_ROOT && f.name.eq_ignore_ascii_case(&filename))
    {
        mark_file_deleted(flash, dirty_mask, &vol, existing);
        replaced = true;
    }

    let class = if kind == CasioFileKind::AddIn {
        CLASS_ADDIN
    } else {
        CLASS_DATA
    };
    let align = if kind == CasioFileKind::AddIn {
        ALIGN_ADDIN
    } else {
        ALIGN_DATA
    };

    let mut optimized = false;
    let mut vol = parse_volume(flash)
        .ok_or_else(|| "Failed to parse Storage Memory after initialization.".to_string())?;
    // If flash contains uncommitted (0xD1) records (e.g. from an interrupted ROM dump),
    // compact first so Casio OS sees a clean control table and never truncates after 0xD1.
    if vol.has_uncommitted {
        optimize(flash, dirty_mask)?;
        optimized = true;
        vol = parse_volume(flash)
            .ok_or_else(|| "Failed to parse Storage Memory after optimize.".to_string())?;
    }
    let plan = match plan_allocation(flash, &vol, data.len(), align) {
        Some(p) => p,
        None => {
            optimize(flash, dirty_mask)?;
            optimized = true;
            vol = parse_volume(flash)
                .ok_or_else(|| "Failed to parse Storage Memory after optimize.".to_string())?;
            plan_allocation(flash, &vol, data.len(), align).ok_or_else(|| {
                format!(
                    "Not enough free Storage Memory for '{}' ({} bytes).",
                    filename,
                    data.len()
                )
            })?
        }
    };

    let fid = next_unique_id(vol.files.iter().map(|f| f.id));
    let mut next_frid = next_unique_id(
        vol.frags
            .iter()
            .filter(|f| f.status == STATUS_ACTIVE)
            .map(|f| f.frag_id),
    );
    let ctrl = vol.control_phys;
    let mut slot = vol.next_record_slot;

    // Program data chunks first
    let mut src_off = 0usize;
    for chunk in &plan {
        if let Some(desc_idx) = chunk.desc_idx {
            flash[chunk.phys..chunk.phys + SECTOR_SIZE].fill(0xFF);
            set_block_allocated(flash, ctrl, desc_idx, chunk.lblk);
        }
        let dst = chunk.phys + chunk.offset as usize;
        flash[dst..dst + chunk.size].copy_from_slice(&data[src_off..src_off + chunk.size]);
        mark_sector_dirty(dirty_mask, chunk.phys);
        src_off += chunk.size;
    }

    // Write file header and fragment records
    write_name_record(flash, ctrl, slot, KIND_FILE, fid, PARENT_ROOT, &filename);
    slot += 1;

    let total_frags = plan.len() as u16;
    for (i, chunk) in plan.iter().enumerate() {
        write_frag_record(
            flash,
            ctrl,
            slot,
            next_frid,
            fid,
            class,
            total_frags,
            (i as u16) + 1,
            chunk.lblk,
            chunk.offset,
            chunk.size,
        );
        next_frid = next_frid.saturating_add(1);
        slot += 1;
    }
    mark_sector_dirty(dirty_mask, ctrl);

    Ok(InstallResult {
        filename,
        kind,
        size: data.len(),
        replaced,
        optimized,
    })
}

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

/// Serializes an `Fls0Listing` to JSON without external dependencies.
pub fn listing_to_json(listing: &Fls0Listing) -> String {
    let mut s = String::with_capacity(512 + listing.files.len() * 256);
    let _ = write!(
        s,
        "{{\"formatted\":{},\"total_bytes\":{},\"used_bytes\":{},\"free_bytes\":{},\"reclaimable_bytes\":{},\"files\":[",
        listing.formatted,
        listing.total_bytes,
        listing.used_bytes,
        listing.free_bytes,
        listing.reclaimable_bytes,
    );
    for (i, f) in listing.files.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str("{\"name\":");
        push_json_str(&mut s, &f.name);
        s.push_str(",\"folder\":");
        match &f.folder {
            Some(dir) => push_json_str(&mut s, dir),
            None => s.push_str("null"),
        }
        let _ = write!(s, ",\"size\":{},\"kind\":", f.size);
        push_json_str(&mut s, f.kind.as_str());

        s.push_str(",\"addin\":");
        match &f.addin {
            Some(a) => {
                s.push_str("{\"internal_name\":");
                push_json_str(&mut s, &a.internal_name);
                s.push_str(",\"version\":");
                push_json_str(&mut s, &a.version);
                s.push_str(",\"date\":");
                push_json_str(&mut s, &a.date);
                s.push_str(",\"icon\":[");
                for (r, &row) in a.icon_rows.iter().enumerate() {
                    if r > 0 {
                        s.push(',');
                    }
                    let _ = write!(s, "{row}");
                }
                s.push_str("]}");
            }
            None => s.push_str("null"),
        }

        s.push_str(",\"items\":[");
        for (j, item) in f.g1m_items.iter().enumerate() {
            if j > 0 {
                s.push(',');
            }
            s.push_str("{\"type\":");
            push_json_str(&mut s, &item.object_type);
            s.push_str(",\"dir\":");
            push_json_str(&mut s, &item.directory);
            s.push_str(",\"name\":");
            push_json_str(&mut s, &item.name);
            let _ = write!(s, ",\"size\":{}}}", item.size);
        }
        s.push_str("]}");
    }
    s.push_str("]}");
    s
}

/// Serializes an `InstallResult` to JSON.
pub fn install_result_to_json(res: &InstallResult) -> String {
    let mut s = String::with_capacity(128);
    s.push_str("{\"filename\":");
    push_json_str(&mut s, &res.filename);
    s.push_str(",\"kind\":");
    push_json_str(&mut s, res.kind.as_str());
    let _ = write!(
        s,
        ",\"size\":{},\"replaced\":{},\"optimized\":{}}}",
        res.size, res.replaced, res.optimized
    );
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_test_g1a(internal_name: &[u8], code_len: usize) -> Vec<u8> {
        let total = 0x200 + code_len;
        let mut buf = vec![0u8; total];
        let mut hdr = [0xFFu8; 32];
        hdr[0..8].copy_from_slice(b"USBPower");
        hdr[8..14].copy_from_slice(&[0xF3, 0x00, 0x10, 0x00, 0x10, 0x00]);
        hdr[0x0E] = (total as u32).wrapping_add(0x41) as u8;
        hdr[0x0F] = 0x01;
        hdr[0x10..0x14].copy_from_slice(&(total as u32).to_be_bytes());
        hdr[0x14] = (total as u32).wrapping_add(0xB8) as u8;
        for i in 0..32 {
            buf[i] = hdr[i] ^ 0xFF;
        }
        buf[0x20..0x20 + internal_name.len()].copy_from_slice(internal_name);
        buf[0x30..0x3A].copy_from_slice(b"01.00.0000");
        buf[0x3C..0x4A].copy_from_slice(b"2026.1222.0000");
        buf[0x4C..0x50].copy_from_slice(&0xFFFF_FFFCu32.to_be_bytes());
        buf[0x1F0..0x1F4].copy_from_slice(&(total as u32).to_be_bytes());
        for (i, b) in buf[0x200..].iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(37).wrapping_add(0x5A);
        }
        buf
    }

    fn make_test_g1m(prog_name: &str, body: &[u8]) -> Vec<u8> {
        let total = 0x20 + 0x2C + body.len();
        let mut buf = vec![0u8; total];
        let mut hdr = [0xFFu8; 32];
        hdr[0..8].copy_from_slice(b"USBPower");
        hdr[8..14].copy_from_slice(&[0x62, 0x00, 0x10, 0x00, 0x10, 0x00]);
        hdr[0x0E] = (total as u32).wrapping_add(0x41) as u8;
        hdr[0x0F] = 0x01;
        hdr[0x10..0x14].copy_from_slice(&(total as u32).to_be_bytes());
        hdr[0x14] = (total as u32).wrapping_add(0xB8) as u8;
        hdr[0x1E..0x20].copy_from_slice(&1u16.to_be_bytes());
        for i in 0..32 {
            buf[i] = hdr[i] ^ 0xFF;
        }
        let oh = &mut buf[0x20..0x4C];
        oh[0..7].copy_from_slice(b"PROGRAM");
        oh[19] = 0x01;
        oh[20..26].copy_from_slice(b"system");
        let nb = prog_name.as_bytes();
        oh[28..28 + nb.len().min(8)].copy_from_slice(&nb[..nb.len().min(8)]);
        oh[36] = 0x01;
        oh[37..41].copy_from_slice(&(body.len() as u32).to_be_bytes());
        buf[0x4C..].copy_from_slice(body);
        buf
    }

    #[test]
    fn normalize_filenames_matches_casio_8_3_conventions() {
        assert_eq!(
            normalize_fls0_filename("my_game.G1A").unwrap(),
            "MY_GAME.g1a"
        );
        assert_eq!(
            normalize_fls0_filename("/tmp/LongAddinName.g1a").unwrap(),
            "LONGADDI.g1a"
        );
        assert_eq!(
            normalize_fls0_filename("hello world.g1m").unwrap(),
            "HELLO_WO.g1m"
        );
        assert_eq!(normalize_fls0_filename("data.bin").unwrap(), "DATA.BIN");
        assert!(normalize_fls0_filename("   ").is_err());
    }

    #[test]
    fn write_read_replace_delete_and_optimize_roundtrip() {
        let mut flash = vec![0xFFu8; FLS0_END];
        let mut dirty = 0u64;

        let g1a_small = make_test_g1a(b"@HELLO", 0x1000);
        let g1a_big = make_test_g1a(b"@BIGAPP", 0x15000); // > 64 KiB, spans 2 sectors
        let g1m = make_test_g1m("HELLO", b"\"HI\"");

        let r1 = write_file(&mut flash, &mut dirty, "hello.g1a", &g1a_small).unwrap();
        assert_eq!(r1.filename, "HELLO.g1a");
        assert_eq!(r1.kind, CasioFileKind::AddIn);
        assert!(!r1.replaced);
        assert_ne!(dirty, 0);

        let r2 = write_file(&mut flash, &mut dirty, "big.g1a", &g1a_big).unwrap();
        assert_eq!(r2.filename, "BIG.g1a");

        let r3 = write_file(&mut flash, &mut dirty, "prog.g1m", &g1m).unwrap();
        assert_eq!(r3.filename, "PROG.g1m");
        assert_eq!(r3.kind, CasioFileKind::MainMem);

        assert_eq!(read_file(&flash, "HELLO.g1a").unwrap(), g1a_small);
        assert_eq!(read_file(&flash, "BIG.g1a").unwrap(), g1a_big);
        assert_eq!(read_file(&flash, "PROG.g1m").unwrap(), g1m);

        let listing = list_files(&flash);
        assert!(listing.formatted);
        assert_eq!(listing.files.len(), 3);
        assert_eq!(
            listing.files[0].addin.as_ref().unwrap().internal_name,
            "@HELLO"
        );
        assert_eq!(listing.files[2].g1m_items.len(), 1);
        assert_eq!(listing.files[2].g1m_items[0].object_type, "PROGRAM");
        assert_eq!(listing.files[2].g1m_items[0].name, "HELLO");

        // Replace HELLO.g1a with a different size
        let g1a_v2 = make_test_g1a(b"@HELLO2", 0x2400);
        let r_rep = write_file(&mut flash, &mut dirty, "hello.g1a", &g1a_v2).unwrap();
        assert!(r_rep.replaced);
        assert_eq!(read_file(&flash, "HELLO.g1a").unwrap(), g1a_v2);

        // Delete BIG.g1a, optimize, and confirm remaining files survive intact and space is reclaimed
        assert!(delete_file(&mut flash, &mut dirty, "big.g1a").unwrap());
        assert!(read_file(&flash, "BIG.g1a").is_err());

        let before_opt = list_files(&flash);
        assert!(before_opt.reclaimable_bytes > 0);
        optimize(&mut flash, &mut dirty).unwrap();
        let after_opt = list_files(&flash);
        assert_eq!(after_opt.files.len(), 2);
        assert!(after_opt.free_bytes > before_opt.free_bytes);
        assert_eq!(read_file(&flash, "HELLO.g1a").unwrap(), g1a_v2);
        assert_eq!(read_file(&flash, "PROG.g1m").unwrap(), g1m);
    }

    #[test]
    fn repeated_overwrites_auto_compact_instead_of_running_out_of_space() {
        let mut flash = vec![0xFFu8; FLS0_END];
        let mut dirty = 0u64;
        // Write a 300 KiB add-in 8 times (2.4 MiB cumulative > 1.5 MiB flash capacity)
        let mut saw_optimize = false;
        for i in 0..8u8 {
            let mut app = make_test_g1a(b"@ITER", 300 * 1024);
            app[0x250] = i;
            let res = write_file(&mut flash, &mut dirty, "ITER.g1a", &app).unwrap();
            if res.optimized {
                saw_optimize = true;
            }
            assert_eq!(read_file(&flash, "ITER.g1a").unwrap()[0x250], i);
        }
        assert!(
            saw_optimize,
            "expected automatic compaction during repeated overwrites"
        );
    }

    #[test]
    fn rejects_invalid_g1a_and_g1m_headers() {
        let mut flash = vec![0xFFu8; FLS0_END];
        let mut dirty = 0u64;
        assert!(write_file(&mut flash, &mut dirty, "bad.g1a", &[0u8; 600]).is_err());
        assert!(write_file(&mut flash, &mut dirty, "bad.g1m", &[0u8; 100]).is_err());
    }
}
