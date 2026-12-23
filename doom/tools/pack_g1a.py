#!/usr/bin/env python3
"""Pack a raw SH-4A binary linked at 0x00300200 into a Casio fx-9860GII .g1a add-in."""

import argparse
import struct
import sys

# Iconic 1993 DOOM-silhouette 30x18 Casio Main Menu icon (30 bits left-aligned in 32-bit BE word per row).
DOOM_ICON_ART = [
    "..............................",
    "######...####...####..##...###",
    ".######.######.######.###.###.",
    ".##..##.##..##.##..##.###.###.",
    ".##..##.##..##.##..##.#######.",
    ".##..##.##..##.##..##.#######.",
    ".##..##.##..##.##..##.##.#.##.",
    ".##..##.##..##.##..##.##.#.##.",
    ".##..##.##..##.##..##.##.#.##.",
    ".##..##.##..##.##..##.##...##.",
    ".##.###.##..##.##..##.##...##.",
    ".######.##..##.##..##.##...##.",
    ".#####..######.######.##..###.",
    ".####....####...####..##.####.",
    ".###......##.....##...#...###.",
    ".##........................##.",
    ".#..........................#.",
    "..............................",
]


def icon_rows_from_art(art: list[str]) -> list[int]:
    rows = []
    for line in art[:18]:
        bits = 0
        for col, ch in enumerate(line[:30]):
            if ch != ".":
                bits |= 1 << (31 - col)
        rows.append(bits)
    while len(rows) < 18:
        rows.append(0)
    return rows


def pack_g1a(
    code: bytes,
    internal_name: bytes = b"@DOOM",
    menu_title: bytes = b"DOOM",
    version: bytes = b"01.00.0000",
) -> bytes:
    if len(internal_name) > 11:
        raise ValueError("G1A internal name max 11 bytes")
    if len(menu_title) > 8:
        raise ValueError("G1A Main Menu title max 8 bytes")
    # Pad code to at least 0x110 bytes so checksum range 0x300..0x310 exists, and 4-byte align
    padded_len = max(len(code), 0x110)
    padded_len = (padded_len + 3) & ~3
    total_size = 0x200 + padded_len

    g1a = bytearray(total_size)

    # First 0x20 bytes are inverted (XOR 0xFF) on disk
    hdr_inv = bytearray([0xFF] * 0x20)
    hdr_inv[0:8] = b"USBPower"
    hdr_inv[8:14] = bytes([0xF3, 0x00, 0x10, 0x00, 0x10, 0x00])
    hdr_inv[0x0E] = (total_size + 0x41) & 0xFF
    hdr_inv[0x0F] = 0x01
    hdr_inv[0x10:0x14] = struct.pack(">I", total_size)
    hdr_inv[0x14] = (total_size + 0xB8) & 0xFF
    for i in range(0x20):
        g1a[i] = hdr_inv[i] ^ 0xFF

    # Standard raw metadata fields
    g1a[0x20 : 0x20 + len(internal_name)] = internal_name
    g1a[0x2B] = 0x00  # 0 eActivity strips
    g1a[0x30 : 0x30 + len(version)] = version[:10]
    g1a[0x3C:0x4A] = b"2026.1223.0000"

    for idx, bits in enumerate(icon_rows_from_art(DOOM_ICON_ART)):
        struct.pack_into(">I", g1a, 0x4C + idx * 4, bits)

    # Casio OS Main Menu title label (up to 8 ASCII bytes at 0x1D4)
    g1a[0x1D4 : 0x1D4 + len(menu_title)] = menu_title

    struct.pack_into(">I", g1a, 0x1F0, total_size)
    g1a[0x200 : 0x200 + len(code)] = code

    # G1A header checksum at 0x16..0x18 (inverted 16-bit BE sum of 8 words at 0x300..0x310)
    csum = 0
    for off in range(0x300, 0x310, 2):
        csum = (csum + struct.unpack_from(">H", g1a, off)[0]) & 0xFFFF
    struct.pack_into(">H", g1a, 0x16, (~csum) & 0xFFFF)

    return bytes(g1a)


def main() -> None:
    ap = argparse.ArgumentParser(description="Pack SH-4A binary into Casio .g1a add-in")
    ap.add_argument("input_bin", help="Raw binary linked at 0x00300200")
    ap.add_argument("output_g1a", help="Destination .g1a path")
    ap.add_argument("--name", default="@DOOM", help="Internal G1A name (max 11 chars)")
    ap.add_argument("--title", default="DOOM", help="Casio Main Menu title (max 8 chars)")
    args = ap.parse_args()

    with open(args.input_bin, "rb") as f:
        code = f.read()

    g1a = pack_g1a(
        code,
        internal_name=args.name.encode("ascii"),
        menu_title=args.title.encode("ascii"),
    )
    with open(args.output_g1a, "wb") as f:
        f.write(g1a)
    print(f"Packed {args.output_g1a}: {len(g1a)} bytes ({len(g1a) / 1024:.1f} KiB)")


if __name__ == "__main__":
    main()
