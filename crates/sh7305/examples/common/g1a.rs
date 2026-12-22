//! Casio fx-9860GII `.g1a` add-in container builder (512-byte header + SH-4A code).

/// Virtual base where Casio OS maps a `.g1a` add-in's executable code (header at `0x0030_0000`).
pub const G1A_CODE_VADDR: u32 = 0x0030_0200;

/// Wraps assembled SH-4A code in a valid 512-byte Casio `.g1a` header with checksum.
pub fn pack_g1a(internal_name: &[u8], icon_rows: &[u32; 18], code: &[u8]) -> Vec<u8> {
    assert!(internal_name.len() <= 11, "G1A internal name max 11 bytes");
    let total_size = (0x200 + code.len()) as u32;
    let mut g1a = vec![0u8; 0x200 + code.len()];

    // First 0x20 bytes are inverted (XOR 0xFF) on disk
    let mut hdr_inv = [0xFFu8; 0x20];
    hdr_inv[0..8].copy_from_slice(b"USBPower");
    hdr_inv[8..14].copy_from_slice(&[0xF3, 0x00, 0x10, 0x00, 0x10, 0x00]);
    hdr_inv[0x0E] = total_size.wrapping_add(0x41) as u8;
    hdr_inv[0x0F] = 0x01;
    hdr_inv[0x10..0x14].copy_from_slice(&total_size.to_be_bytes());
    hdr_inv[0x14] = total_size.wrapping_add(0xB8) as u8;
    for i in 0..0x20 {
        g1a[i] = hdr_inv[i] ^ 0xFF;
    }

    // Standard raw metadata fields
    g1a[0x20..0x20 + internal_name.len()].copy_from_slice(internal_name);
    g1a[0x2B] = 0x01;
    g1a[0x30..0x3A].copy_from_slice(b"01.00.0000");
    g1a[0x3C..0x4A].copy_from_slice(b"2026.1221.0000");
    for (row, &bits) in icon_rows.iter().enumerate() {
        let off = 0x4C + row * 4;
        g1a[off..off + 4].copy_from_slice(&bits.to_be_bytes());
    }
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
