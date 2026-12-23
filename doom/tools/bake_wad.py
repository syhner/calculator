#!/usr/bin/env python3
"""bake_wad.py — GBADoom-style build-time WAD preprocessor for the big-endian SH-1.

GBADoom's GbaWadUtil pre-converts an IWAD so the rendering-critical map lumps already
match the engine's *runtime* structs — the engine then casts a ROM pointer straight to
the struct (zero copy, zero alloc, zero swap per level). We replicate that here, but
emit NATIVE BIG-ENDIAN records for the SH-1.

Per map we repack four lumps into their runtime layouts (native BE):
  VERTEXES -> vertex_t   (8B)   mapvertex short -> fixed_t (<<16)
  SIDEDEFS -> mapsidedef (12B)  texture NAMES -> texture indices (TEXTURE1/2 order)
  LINEDEFS -> line_t     (56B)  inlined fixed vertices + dx/dy/bbox/slopetype
  SEGS     -> seg_t      (32B)  inlined fixed vertices + resolved side/line/sector nums
Every other lump (SECTORS/SUBSECTORS/NODES/THINGS/BLOCKMAP/REJECT/graphics/directory)
stays verbatim little-endian; the engine keeps its runtime SHORT()/LONG() swaps for those.

The output C array is 4-byte aligned and every lump filepos is padded to 4, because the
SH-1 traps unaligned 32-bit loads and the engine casts these lumps in place.

Usage: bake_wad.py <in.wad> <out.c> [--name doom_iwad]
"""
import sys, struct, argparse

FRACBITS = 16
NO_INDEX = 0xFFFF
NO_TEXTURE = 0
ML_TWOSIDED = 0x0004

# Fixed sub-lump offsets from a map marker (see doomdata.h ML_* enum).
ML_THINGS, ML_LINEDEFS, ML_SIDEDEFS, ML_VERTEXES = 1, 2, 3, 4
ML_SEGS, ML_SSECTORS, ML_NODES, ML_SECTORS = 5, 6, 7, 8
ML_REJECT, ML_BLOCKMAP = 9, 10

# slopetype_t
ST_HORIZONTAL, ST_VERTICAL, ST_POSITIVE, ST_NEGATIVE = 0, 1, 2, 3
# m_bbox.h indices
BOXTOP, BOXBOTTOM, BOXLEFT, BOXRIGHT = 0, 1, 2, 3


def to_int32(v):
    """Wrap to signed 32-bit, matching C fixed_t arithmetic overflow."""
    v &= 0xFFFFFFFF
    return v - (1 << 32) if v >= (1 << 31) else v


def read_dir(data):
    magic, numlumps, infotableofs = struct.unpack_from('<4sii', data, 0)
    lumps = []
    off = infotableofs
    for _ in range(numlumps):
        filepos, size = struct.unpack_from('<ii', data, off)
        name = data[off + 8:off + 16].split(b'\x00', 1)[0].decode('latin1')
        lumps.append((filepos, size, name))
        off += 16
    return magic, lumps


def is_map_marker(name):
    if len(name) == 4 and name[0] == 'E' and name[2] == 'M' and name[1].isdigit() and name[3].isdigit():
        return True
    if len(name) == 5 and name.startswith('MAP') and name[3:].isdigit():
        return True
    return False


MAP_SUBLUMPS = {'THINGS', 'LINEDEFS', 'SIDEDEFS', 'VERTEXES', 'SEGS', 'SSECTORS',
                'NODES', 'SECTORS', 'REJECT', 'BLOCKMAP'}


def is_audio(name):
    # sound is stubbed on the Loopy, so all sfx/music lumps are dead weight in ROM.
    return (name.startswith('DS') or name.startswith('DP') or name.startswith('D_')
            or name in ('GENMIDI', 'DMXGUS'))


def filter_lumps(lumps, drop_audio, drop_demos, keep_maps):
    """Trim to fit the 4 MB Floopy flash. Drops whole maps not in keep_maps
    (marker + its sub-lump run), plus optionally audio and demo lumps."""
    out = []
    in_dropped_map = False
    for (fp, sz, nm) in lumps:
        if is_map_marker(nm):
            in_dropped_map = keep_maps is not None and nm not in keep_maps
            if in_dropped_map:
                continue
            out.append((fp, sz, nm)); continue
        if in_dropped_map and nm in MAP_SUBLUMPS:
            continue
        in_dropped_map = False
        if drop_audio and is_audio(nm):
            continue
        if drop_demos and nm.startswith('DEMO'):
            continue
        out.append((fp, sz, nm))
    return out


def lump_index(lumps, name):
    for i, (_, _, nm) in enumerate(lumps):
        if nm == name:
            return i
    return -1


# ---- texture name -> index (mirrors r_data.c R_GetTextureNumForName) ----
def build_texture_map(data, lumps):
    """Return (name->index, index-ordered names, name->set(patch names)).
    Index order and count must stay stable — sidedefs are baked as indices into it."""
    tex = {}
    order = []            # idx -> texture name (with duplicates, TEXTURE1 then TEXTURE2)
    patches = {}          # texture name -> set of patch (PNAMES) names it composites
    pnames = read_pnames(data, lumps)
    idx = 0
    for name in ('TEXTURE1', 'TEXTURE2'):
        li = lump_index(lumps, name)
        if li < 0:
            continue
        base, size, _ = lumps[li]
        numtex = struct.unpack_from('<i', data, base)[0]
        for t in range(numtex):
            offset = struct.unpack_from('<i', data, base + 4 + 4 * t)[0]
            o = base + offset
            tname = data[o:o + 8].split(b'\x00', 1)[0].decode('latin1').upper()
            # forward scan: first definition of a name wins (matches R_GetTextureNumForName)
            if tname not in tex:
                tex[tname] = idx
            order.append(tname)
            npatch = struct.unpack_from('<h', data, o + 20)[0]
            ps = patches.setdefault(tname, set())
            for p in range(npatch):
                pi = struct.unpack_from('<h', data, o + 22 + p * 10 + 4)[0]  # mappatch.patch
                if 0 <= pi < len(pnames):
                    ps.add(pnames[pi])
            idx += 1
    return tex, order, patches


def read_pnames(data, lumps):
    li = lump_index(lumps, 'PNAMES')
    if li < 0:
        return []
    base, _, _ = lumps[li]
    n = struct.unpack_from('<i', data, base)[0]
    return [data[base + 4 + 8 * i:base + 4 + 8 * i + 8].split(b'\x00', 1)[0].decode('latin1').upper()
            for i in range(n)]


# ---- unreferenced graphics cull -----------------------------------------------
# These tables MIRROR the engine's hardcoded lists; keep them in sync if the C
# changes. The cull keeps whole animation ranges (the engine cycles a contiguous
# start..end run, so a partial range would crash) and both textures of a switch
# pair (a wall showing SW1x can be toggled to SW2x at runtime).
FLAT_ANIMS = [   # source/p_spec.c animdefs[] (istexture=false); start,end by name
    ('NUKAGE1', 'NUKAGE3'), ('FWATER1', 'FWATER4'), ('SWATER1', 'SWATER4'),
    ('LAVA1', 'LAVA4'), ('BLOOD1', 'BLOOD3'),
    ('SLIME01', 'SLIME04'), ('SLIME05', 'SLIME08'), ('SLIME09', 'SLIME12'),
]
TEX_ANIMS = [    # source/p_spec.c animdefs[] (istexture=true); start,end by name
    ('BLODGR1', 'BLODGR4'), ('BLODRIP1', 'BLODRIP4'), ('FIREWALA', 'FIREWALL'),
    ('GSTFONT1', 'GSTFONT3'), ('FIRELAV3', 'FIRELAVA'), ('FIREMAG1', 'FIREMAG3'),
    ('FIREBLU1', 'FIREBLU2'), ('ROCKRED1', 'ROCKRED3'), ('SFALL1', 'SFALL4'),
    ('WFALL1', 'WFALL4'),
]
# source/g_game.c (sky per episode) + source/f_finale.c (episode-end backdrop flat).
# No sidedef/sector names these, so they must be force-kept.
KEEP_TEXTURES = {'SKY1', 'SKY2', 'SKY3', 'SKY4'}
KEEP_FLATS = {'F_SKY1', 'FLOOR4_8', 'SFLR6_1', 'MFLR8_4', 'MFLR8_3'}
# source/p_switch.c alphSwitchList[] — SW1x<->SW2x toggle pairs (all episodes;
# only the ones present in this WAD's TEXTURE1 can match, the rest are harmless).
SWITCH_PAIRS = [('SW1' + s, 'SW2' + s) for s in (
    'BRCOM', 'BRN1', 'BRN2', 'BRNGN', 'BROWN', 'COMM', 'COMP', 'DIRT', 'EXIT',
    'GRAY', 'GRAY1', 'METAL', 'PIPE', 'SLAD', 'STARG', 'STON1', 'STON2', 'STONE',
    'STRTN', 'BLUE', 'CMT', 'GARG', 'GSTON', 'HOT', 'LION', 'SATYR', 'SKIN',
    'VINE', 'WOOD', 'PANEL', 'ROCK', 'MET2', 'WDMET', 'BRIK', 'MOD1', 'ZIM', 'STON6')]


def _range_between(names_in_order, start, end):
    """Directory-ordered names inclusive between start and end (empty if absent)."""
    try:
        i, j = names_in_order.index(start), names_in_order.index(end)
    except ValueError:
        return []
    return names_in_order[i:j + 1] if i <= j else []


def collect_map_refs(data, lumps):
    """Texture + flat names actually named by the kept maps' sidedefs/sectors (raw LE)."""
    used_tex, used_flat = set(), set()
    def nm8(off):
        return data[off:off + 8].split(b'\x00', 1)[0].decode('latin1').upper()
    for i, (fp, sz, name) in enumerate(lumps):
        if not is_map_marker(name):
            continue
        sfp, ssz, _ = lumps[i + ML_SIDEDEFS]           # raw sidedef 30B
        for k in range(ssz // 30):
            for toff in (4, 12, 20):                    # top/bottom/mid texture names
                t = nm8(sfp + k * 30 + toff)
                if t and t != '-':
                    used_tex.add(t)
        cfp, csz, _ = lumps[i + ML_SECTORS]            # raw sector 26B
        for k in range(csz // 26):
            for foff in (4, 12):                        # floorpic/ceilingpic
                used_flat.add(nm8(cfp + k * 26 + foff))
    return used_tex, used_flat


def _section_names(lumps, start, end):
    """Content-lump names strictly between markers start..end (excludes *_START/_END)."""
    out, inside = [], False
    for _, _, nm in lumps:
        if nm == start:
            inside = True; continue
        if nm == end:
            break
        if inside and not (nm.endswith('_START') or nm.endswith('_END')):
            out.append(nm)
    return out


def compute_keep_sets(data, lumps, texorder, texpatches):
    used_tex, used_flat = collect_map_refs(data, lumps)
    used_tex |= KEEP_TEXTURES
    if texorder:
        used_tex.add(texorder[0])
    used_flat |= KEEP_FLATS

    # Texture-animation closure: if any frame is on a wall, every frame in the
    # index range gets composited as the wall cycles -> keep all their patches.
    for start, end in TEX_ANIMS:
        fam = _range_between(texorder, start, end)
        if used_tex & set(fam):
            used_tex |= set(fam)

    # Switch closure: either half referenced -> keep both textures' patches.
    for a, b in SWITCH_PAIRS:
        if a in used_tex or b in used_tex:
            used_tex |= {a, b}

    keep_patches = set()
    for t in used_tex:
        keep_patches |= texpatches.get(t, set())

    # Flat-animation closure: any frame referenced -> keep the whole contiguous
    # family (its start frame drives the animation and needs all frames present).
    flat_order = _section_names(lumps, 'F_START', 'F_END')
    for start, end in FLAT_ANIMS:
        fam = _range_between(flat_order, start, end)
        if used_flat & set(fam):
            used_flat |= set(fam)

    # Safety net (emulator can't validate rendering): every directly-referenced
    # flat and every referenced texture's patches MUST survive the cull.
    keep_flats = set(used_flat)
    return used_tex, keep_patches, keep_flats


def cull_unreferenced(data, lumps, texorder, texpatches):
    used_tex, keep_patches, keep_flats = compute_keep_sets(data, lumps, texorder, texpatches)
    patch_lumps = set(_section_names(lumps, 'P_START', 'P_END'))
    flat_lumps = set(_section_names(lumps, 'F_START', 'F_END'))

    out, dropped_p, dropped_f, kb = [], 0, 0, 0
    for fp, sz, nm in lumps:
        if nm in patch_lumps and nm not in keep_patches:
            dropped_p += 1; kb += sz; continue
        if nm in flat_lumps and nm not in keep_flats:
            dropped_f += 1; kb += sz; continue
        out.append((fp, sz, nm))
    kept_p = sorted(n for n in patch_lumps if n in keep_patches)
    kept_f = sorted(n for n in flat_lumps if n in keep_flats)
    # Assert the closure actually survived — a missing referenced lump = hard fail.
    missing = [n for n in keep_flats if n in flat_lumps and n not in set(n2 for _, _, n2 in out)]
    if missing:
        sys.exit(f'cull bug: referenced flats dropped: {missing}')
    print(f'  cull: dropped {dropped_p} patches + {dropped_f} flats = {kb/1024:.0f} KB '
          f'(kept {len(kept_p)}/{len(patch_lumps)} patches, {len(kept_f)}/{len(flat_lumps)} flats)')
    return out, used_tex


def build_compact_textures(data, lumps, used_tex):
    """Rebuild TEXTURE1 + PNAMES containing only textures in used_tex (and drop TEXTURE2).
    Preserves texture 0 and contiguous animation order, saving ~55 KiB flash + ~11 KiB RAM."""
    old_pnames = read_pnames(data, lumps)
    kept_tex_defs = []   # list of (tname, masked, width, height, coldir, [(ox, oy, pname, stepdir, cmap), ...])
    new_pnames = []
    pname_to_idx = {}

    for lname in ('TEXTURE1', 'TEXTURE2'):
        li = lump_index(lumps, lname)
        if li < 0:
            continue
        base, _, _ = lumps[li]
        numtex = struct.unpack_from('<i', data, base)[0]
        for t in range(numtex):
            offset = struct.unpack_from('<i', data, base + 4 + 4 * t)[0]
            o = base + offset
            tname = data[o:o + 8].split(b'\x00', 1)[0].decode('latin1').upper()
            if tname not in used_tex:
                continue
            masked, width, height, coldir, npatch = struct.unpack_from('<ihhih', data, o + 8)
            plist = []
            for p in range(npatch):
                ox, oy, pi, stepdir, cmap = struct.unpack_from('<hhhhh', data, o + 22 + p * 10)
                pname = old_pnames[pi] if 0 <= pi < len(old_pnames) else ''
                if pname not in pname_to_idx:
                    pname_to_idx[pname] = len(new_pnames)
                    new_pnames.append(pname)
                plist.append((ox, oy, pname_to_idx[pname], stepdir, cmap))
            kept_tex_defs.append((tname, masked, width, height, coldir, plist))

    # Build new PNAMES lump
    pnames_out = bytearray(struct.pack('<i', len(new_pnames)))
    for pn in new_pnames:
        pnames_out += pn.encode('latin1')[:8].ljust(8, b'\x00')

    # Build new TEXTURE1 lump and new texmap
    nt = len(kept_tex_defs)
    tex_body = bytearray()
    offsets = []
    header_size = 4 + 4 * nt
    new_texmap = {}
    for idx, (tname, masked, width, height, coldir, plist) in enumerate(kept_tex_defs):
        if tname not in new_texmap:
            new_texmap[tname] = idx
        offsets.append(header_size + len(tex_body))
        tex_body += tname.encode('latin1')[:8].ljust(8, b'\x00')
        tex_body += struct.pack('<ihhih', masked, width, height, coldir, len(plist))
        for ox, oy, npi, stepdir, cmap in plist:
            tex_body += struct.pack('<hhhhh', ox, oy, npi, stepdir, cmap)

    tex1_out = bytearray(struct.pack('<i', nt))
    for off in offsets:
        tex1_out += struct.pack('<i', off)
    tex1_out += tex_body
    print(f'  compact textures: {nt} textures ({len(tex1_out)/1024:.1f} KiB), '
          f'{len(new_pnames)} pnames ({len(pnames_out)/1024:.1f} KiB)')
    return new_texmap, bytes(tex1_out), bytes(pnames_out)


def tex_index(name_bytes, texmap):
    name = name_bytes.split(b'\x00', 1)[0].decode('latin1').upper()
    if name == '-' or name == '':
        return NO_TEXTURE
    return texmap.get(name, NO_TEXTURE)


# ---- per-map repack ----
def repack_map(data, lumps, marker_idx, texmap):
    """Return {lump_index: new_payload_bytes} for the four repacked sub-lumps."""
    def sub(off):
        fp, sz, _ = lumps[marker_idx + off]
        return data[fp:fp + sz]

    vraw = sub(ML_VERTEXES)   # mapvertex_t[4B]
    lraw = sub(ML_LINEDEFS)   # maplinedef_t[14B]
    sraw = sub(ML_SIDEDEFS)   # raw sidedef[30B]
    graw = sub(ML_SEGS)       # mapseg_t[12B]
    braw = sub(ML_BLOCKMAP)   # array of int16 (header + offsets + lists)
    _, sec_sz, _ = lumps[marker_idx + ML_SECTORS]
    numsectors = sec_sz // 26

    # BLOCKMAP is all 16-bit values; flip the whole lump to native BE so the
    # engine (P_BlockLinesIterator) reads it raw. Read raw, no swap on hardware.
    nshort = len(braw) // 2
    out_blockmap = struct.pack('>%dH' % nshort, *struct.unpack('<%dH' % nshort, braw[:nshort * 2]))

    # fixed vertices
    nverts = len(vraw) // 4
    fverts = []
    for i in range(nverts):
        x, y = struct.unpack_from('<hh', vraw, i * 4)
        fverts.append((x << FRACBITS, y << FRACBITS))

    # raw sidedefs: sector (offset +28) + texture names, per side
    nsides = len(sraw) // 30
    side_sector = []
    out_sidedefs = bytearray()
    for i in range(nsides):
        b = i * 30
        toff, roff = struct.unpack_from('<hh', sraw, b)
        top = sraw[b + 4:b + 12]
        bot = sraw[b + 12:b + 20]
        mid = sraw[b + 20:b + 28]
        sector = struct.unpack_from('<h', sraw, b + 28)[0]
        if sector < 0 or sector >= numsectors:
            sector = 0
        side_sector.append(sector)
        out_sidedefs += struct.pack('>hhhhhh', toff, roff,
                                    tex_index(top, texmap),
                                    tex_index(bot, texmap),
                                    tex_index(mid, texmap),
                                    sector)

    # raw linedefs
    nlines = len(lraw) // 14
    lines = []           # (v1,v2,flags,special,tag,s0,s1)
    out_linedefs = bytearray()
    for i in range(nlines):
        v1, v2, flags, special, tag, s0, s1 = struct.unpack_from('<HHHhhHH', lraw, i * 14)
        lines.append((v1, v2, flags, special, tag, s0, s1))
        v1x, v1y = fverts[v1]
        v2x, v2y = fverts[v2]
        dx = to_int32(v2x - v1x)
        dy = to_int32(v2y - v1y)
        if dx == 0:
            slope = ST_VERTICAL
        elif dy == 0:
            slope = ST_HORIZONTAL
        else:
            slope = ST_POSITIVE if ((dx < 0) == (dy < 0)) else ST_NEGATIVE
        bbox = [0, 0, 0, 0]
        bbox[BOXTOP] = max(v1y, v2y)
        bbox[BOXBOTTOM] = min(v1y, v2y)
        bbox[BOXLEFT] = min(v1x, v2x)
        bbox[BOXRIGHT] = max(v1x, v2x)
        out_linedefs += struct.pack('>iiiiIiiHHiiiiHhhh',
                                    v1x, v1y, v2x, v2y, i, dx, dy, s0, s1,
                                    bbox[0], bbox[1], bbox[2], bbox[3],
                                    flags, special, tag, slope)

    # vertexes out
    out_vertexes = bytearray()
    for (fx, fy) in fverts:
        out_vertexes += struct.pack('>ii', fx, fy)

    # segs
    nsegs = len(graw) // 12
    out_segs = bytearray()
    for i in range(nsegs):
        rv1, rv2, angle, ldnum, side, offset = struct.unpack_from('<HHhHhh', graw, i * 12)
        v1x, v1y = fverts[rv1]
        v2x, v2y = fverts[rv2]
        ld = lines[ldnum]
        s0, s1 = ld[5], ld[6]
        sidenum = s0 if side == 0 else s1
        frontsec = side_sector[sidenum] if sidenum != NO_INDEX else NO_INDEX
        other = s1 if side == 0 else s0
        if (ld[2] & ML_TWOSIDED) and other != NO_INDEX:
            backsec = side_sector[other]
        else:
            backsec = NO_INDEX
        out_segs += struct.pack('>iiiiiIHHHH',
                                v1x, v1y, v2x, v2y,
                                to_int32(offset << FRACBITS),
                                (angle & 0xFFFF) << FRACBITS,
                                sidenum, ldnum, frontsec, backsec)

    # sanity: record sizes must divide cleanly
    assert len(out_vertexes) == nverts * 8
    assert len(out_segs) == nsegs * 32
    assert len(out_linedefs) == nlines * 56
    assert len(out_sidedefs) == nsides * 12

    return {
        marker_idx + ML_VERTEXES: bytes(out_vertexes),
        marker_idx + ML_SIDEDEFS: bytes(out_sidedefs),
        marker_idx + ML_LINEDEFS: bytes(out_linedefs),
        marker_idx + ML_SEGS:     bytes(out_segs),
        marker_idx + ML_BLOCKMAP: bytes(out_blockmap),
    }


def make_dummy_patch():
    """Valid 4x4 transparent Doom patch_t (28 bytes, LE header)."""
    # width=4, height=4, leftoffset=0, topoffset=0, 4 columnofs all pointing to 0xFF at offset 24
    return struct.pack('<hhhhiiiiBxxx', 4, 4, 0, 0, 24, 24, 24, 24, 0xFF)


def compact_patch_columns(raw, horiz_step=2):
    """Deduplicate (and optionally 2x horizontally share) columns inside a Doom patch_t.
    Returns smaller 100% standard Doom patch_t bytes, or original `raw` if not a valid patch."""
    if len(raw) < 12:
        return raw
    w, h, loff, toff = struct.unpack_from('<hhhh', raw, 0)
    if w <= 0 or h <= 0 or w > 1024 or h > 512:
        return raw
    if 8 + w * 4 > len(raw):
        return raw
    col_ofs = struct.unpack_from(f'<{w}I', raw, 8)
    for ofs in col_ofs:
        if ofs < 8 + w * 4 or ofs >= len(raw):
            return raw

    # Extract each column's exact post stream (terminated by 0xFF)
    cols = []
    for x in range(w):
        pos = col_ofs[x]
        start = pos
        while pos < len(raw):
            td = raw[pos]
            if td == 0xFF:
                pos += 1
                break
            if pos + 2 >= len(raw):
                return raw
            plen = raw[pos + 1]
            pos += 4 + plen
            if pos > len(raw):
                return raw
        cols.append(raw[start:pos])

    # Optionally share adjacent columns (horiz_step=2 -> col 2k+1 reuses col 2k)
    if horiz_step > 1 and w >= 16:
        cols = [cols[(x // horiz_step) * horiz_step] for x in range(w)]

    # Deduplicate identical column post streams
    out_data = bytearray()
    base = 8 + w * 4
    seen = {}
    new_ofs = []
    for c in cols:
        o = seen.get(c)
        if o is None:
            o = base + len(out_data)
            seen[c] = o
            out_data += c
        new_ofs.append(o)

    rebuilt = struct.pack('<hhhh', w, h, loff, toff) + struct.pack(f'<{w}I', *new_ofs) + bytes(out_data)
    return rebuilt if len(rebuilt) < len(raw) else raw


# Map Doom thing doomednum -> required sprite 4-char prefixes (Doom 1 / Freedoom 1)
DOOMED_TO_SPRITES = {
    3004: ('POSS',),          # Zombieman
    9:    ('SPOS',),          # Shotgun Guy
    3001: ('TROO', 'BAL1'),   # Imp + fireball
    3002: ('SARG',),          # Demon
    58:   ('SARG',),          # Spectre
    3005: ('HEAD', 'BAL2'),   # Cacodemon
    3003: ('BOSS', 'BAL7'),   # Baron of Hell
    3006: ('SKUL',),          # Lost Soul
    16:   ('CYBR', 'MISL'),   # Cyberdemon
    7:    ('SPID',),          # Spider Mastermind
    2035: ('BAR1', 'BEXP'),   # Explosive barrel
    2001: ('SHOT', 'SHTG', 'SHTF'),
    2002: ('MGUN', 'CHGG', 'CHGF'),
    2003: ('LAUN', 'MISG', 'MISF', 'MISL'),
    2004: ('PLAS', 'PLSG', 'PLSF', 'PLSS', 'PLSE'),
    2005: ('CSAW', 'SAWG'),
    2006: ('BFUG', 'BFGG', 'BFGF', 'BFS1', 'BFE1', 'BFE2'),
    2007: ('CLIP',), 2008: ('SHEL',), 2010: ('ROCK',), 2047: ('CELL',),
    2048: ('AMMO',), 2049: ('SBOX',), 2046: ('BROK',), 17:   ('CELP',),
    2011: ('STIM',), 2012: ('MEDI',), 2014: ('BON1',), 2015: ('BON2',),
    2018: ('ARM1',), 2019: ('ARM2',), 2013: ('SOUL',), 2022: ('PINV',),
    2023: ('PSTR',), 2024: ('PINS',), 2025: ('SUIT',), 2026: ('PMAP',),
    2045: ('PVIS',), 8:    ('BPAK',),
    5: ('BKEY',), 6: ('YKEY',), 13: ('RKEY',),
    40: ('BSKU',), 39: ('YSKU',), 38: ('RSKU',),
    2028: ('COLU',), 85: ('TLMP',), 86: ('TLP2',), 34: ('CAND',), 35: ('CBRA',),
    48: ('ELEC',), 44: ('TBLU',), 45: ('TGRN',), 46: ('TRED',),
    55: ('SMBT',), 56: ('SMGT',), 57: ('SMRT',), 30: ('COL1',), 31: ('COL2',),
    32: ('COL3',), 33: ('COL4',), 36: ('COL5',), 37: ('COL6',), 41: ('CEYE',),
    42: ('FSKU',), 43: ('TRE1',), 47: ('SMIT',), 54: ('TRE2',),
    10: ('PLAY',), 12: ('PLAY',), 15: ('PLAY',), 18: ('POSS',), 19: ('SPOS',),
    20: ('TROO',), 21: ('SARG',), 22: ('HEAD',), 23: ('SKUL',), 24: ('POL5',),
    25: ('POL1',), 26: ('POL6',), 27: ('POL4',), 28: ('POL2',), 29: ('POL3',),
    49: ('GOR1',), 50: ('GOR2',), 51: ('GOR3',), 52: ('GOR4',), 53: ('GOR5',),
    59: ('GOR2',), 60: ('GOR4',), 61: ('GOR3',), 62: ('GOR5',), 63: ('GOR1',),
    79: ('POB1',), 80: ('POB2',), 81: ('BRS1',),
}

# Player's starting weapons + combat FX always needed
BASE_SPRITES = {'PUNG', 'PISG', 'PISF', 'SHTG', 'SHTF', 'PUFF', 'BLUD'}
# Player weapons rendered at crispest quality (horiz_step=2)
WEAPON_SPRITES = {'PUNG', 'PISG', 'PISF', 'SHTG', 'SHTF', 'CHGG', 'CHGF', 'SAWG', 'MISG', 'MISF'}
# Core enemies & barrels rendered cleanly (horiz_step=3)
ENEMY_SPRITES = {'POSS', 'SPOS', 'TROO', 'SARG', 'BAR1', 'BEXP', 'BAL1', 'SHOT', 'CLIP', 'SHEL', 'STIM', 'MEDI'}

DROP_SCREENS = {
    'WIMAP0', 'WIMAP1', 'WIMAP2', 'VICTORY2', 'PFUB1', 'PFUB2',
    'HELP1', 'HELP2', 'ENDPIC', 'CREDIT', 'BOSSBACK', 'INTERPIC', 'TITLEPIC',
    'DEHACKED', 'ENDOOM', 'DMXGUS', 'GENMIDI', 'STBAR', 'STARMS',
    'DBIGFONT', 'WIBP1', 'WIBP2', 'WIBP3', 'WIBP4',
}

KEEP_OTHER_EXACT = {
    'PLAYPAL', 'COLORMAP', 'PNAMES', 'TEXTURE1', 'F_SKY1',
}


def collect_map_sprites(data, lumps):
    """Collect sprite prefixes referenced by single-player THINGS in the kept maps."""
    used = set(BASE_SPRITES)
    for i, (fp, sz, name) in enumerate(lumps):
        if not is_map_marker(name):
            continue
        tfp, tsz, _ = lumps[i + ML_THINGS]
        for k in range(tsz // 10):
            tnum, flags = struct.unpack_from('<hh', data, tfp + k * 10 + 6)
            if flags & 0x0010:  # MTF_NOTSINGLE (multiplayer-only thing)
                continue
            for sp in DOOMED_TO_SPRITES.get(tnum, ()):
                used.add(sp)
    return used


def extract_playpal_luma(data, lumps):
    li = lump_index(lumps, 'PLAYPAL')
    if li < 0:
        return list(range(256))
    fp, sz, _ = lumps[li]
    pal = data[fp:fp + 768]
    return [(pal[i * 3] * 77 + pal[i * 3 + 1] * 150 + pal[i * 3 + 2] * 29) >> 8 for i in range(256)]


def keep_other_lump(name):
    if name in KEEP_OTHER_EXACT:
        return True
    if name.startswith(('STCFN', 'STTNUM')):
        return True
    return False


def canonical_sprite_frame(pref, frame_ch):
    """Collapse redundant animation/gib frames in compact mode so kept sprites stay sharp (h=2..3)
    while fitting comfortably in <768 KiB."""
    if pref in ('POSS', 'SPOS', 'TROO', 'SARG'):
        # Walk A/B/C/D -> A/B/A/B; normal death H..L -> H/J/L; gib M..U -> L (corpse)
        if frame_ch == 'C': return 'A'
        if frame_ch == 'D': return 'B'
        if frame_ch in ('I', 'K'): return 'J'
        if frame_ch >= 'M': return 'L'
    elif pref == 'PLAY':
        # Single-player only ever sees dead marine corpses (frames N/W)
        return 'N'
    elif pref == 'SAWG':
        if frame_ch in ('B', 'D'): return 'C'
    elif pref == 'PUNG':
        if frame_ch == 'D': return 'B'
    return frame_ch


def cluster_flats(flats_dict, luma_lut, max_flats=12):
    """Group flats by perceptual luminance mean & contrast so dark/mid/light surfaces stay faithful."""
    if len(flats_dict) <= max_flats:
        return flats_dict
    feats = []
    for name, raw in flats_dict.items():
        if len(raw) != 4096:
            feats.append((0, 0, name, raw))
            continue
        vals = [luma_lut[b] for b in raw[::8]]
        mean = sum(vals) // len(vals)
        var = sum(abs(v - mean) for v in vals) // len(vals)
        feats.append((mean, var, name, raw))
    feats.sort(key=lambda x: (x[0], x[1]))
    out = {}
    n = len(feats)
    for b in range(max_flats):
        lo = (b * n) // max_flats
        hi = ((b + 1) * n) // max_flats
        if lo >= hi:
            continue
        rep = feats[(lo + hi) // 2][3]
        for k in range(lo, hi):
            out[feats[k][2]] = rep
    return out


def patch_luma_stats(raw, luma_lut):
    """Compute perceptual luminance mean & contrast of a Doom patch_t's pixel data."""
    if len(raw) < 12:
        return (0, 0)
    w, h = struct.unpack_from('<hh', raw, 0)
    if w <= 0 or h <= 0 or 8 + w * 4 >= len(raw):
        return (0, 0)
    col_ofs = struct.unpack_from(f'<{w}I', raw, 8)
    samples = []
    step = max(1, w // 16)
    for x in range(0, w, step):
        pos = col_ofs[x]
        while pos < len(raw):
            td = raw[pos]
            if td == 0xFF or pos + 3 >= len(raw):
                break
            plen = raw[pos + 1]
            p0 = pos + 3
            p1 = min(len(raw), p0 + plen)
            for b in raw[p0:p1:4]:
                samples.append(luma_lut[b])
            pos += 4 + plen
    if not samples:
        return (0, 0)
    mean = sum(samples) // len(samples)
    var = sum(abs(v - mean) for v in samples) // len(samples)
    return (mean, var)


def cluster_patches(patches_dict, luma_lut, max_per_dim=4):
    """Cluster same-(w,h) wall patches by perceptual luminance so distinct dark/mid/light walls survive cleanly."""
    by_dim = {}
    for name, raw in patches_dict.items():
        if name.startswith('SKY') or len(raw) < 12:
            continue
        w, h = struct.unpack_from('<hh', raw, 0)
        if w <= 0 or h <= 0 or w > 1024 or h > 512:
            continue
        by_dim.setdefault((w, h), []).append((name, raw))

    out = dict(patches_dict)
    for dim, items in by_dim.items():
        if dim[0] >= 128:
            limit = 2
        elif dim[0] >= 64:
            limit = max_per_dim
        else:
            limit = max_per_dim + 1
        if len(items) <= limit:
            continue
        scored = []
        for name, raw in items:
            mean, var = patch_luma_stats(raw, luma_lut)
            scored.append((mean, var, name, raw))
        scored.sort(key=lambda x: (x[0], x[1]))
        n = len(scored)
        for b in range(limit):
            lo = (b * n) // limit
            hi = ((b + 1) * n) // limit
            if lo >= hi:
                continue
            rep = scored[(lo + hi) // 2][3]
            for k in range(lo, hi):
                out[scored[k][2]] = rep
    return out


def build(data, lumps, texmap, extra=(), compact=False, overrides=None, drop_lumps=()):
    replace = {}
    nmaps = 0
    for i, (_, _, name) in enumerate(lumps):
        if is_map_marker(name):
            replace.update(repack_map(data, lumps, i, texmap))
            nmaps += 1

    overrides = overrides or {}
    drop_set = set(drop_lumps)

    # (name, raw_bytes) payloads
    entries = []
    for i, (filepos, size, name) in enumerate(lumps):
        if name in drop_set:
            continue
        if name in overrides:
            entries.append((name, overrides[name]))
        else:
            entries.append((name, replace.get(i, data[filepos:filepos + size])))
    entries += list(extra)

    if compact:
        dummy_patch = make_dummy_patch()
        luma_lut = extract_playpal_luma(data, lumps)
        kept_sprites = collect_map_sprites(data, lumps)
        # Drop death/multiplayer-only weapon sprites that bloat ROM on single-map E1M1
        # Collect flats & wall patches first so we can cluster them by perceptual luminance
        raw_flats = {}
        raw_patches = {}
        in_f = in_p = False
        for name, payload in entries:
            if name in ('F_START', 'FF_START', 'F1_START', 'F2_START', 'F3_START'):
                in_f = True; continue
            if name in ('F_END', 'FF_END', 'F1_END', 'F2_END', 'F3_END'):
                in_f = False; continue
            if name in ('P_START', 'PP_START', 'P1_START', 'P2_START', 'P3_START'):
                in_p = True; continue
            if name in ('P_END', 'PP_END', 'P1_END', 'P2_END', 'P3_END'):
                in_p = False; continue
            if in_f and len(payload) == 4096:
                raw_flats[name] = payload
            elif in_p and len(payload) > 0:
                if name in ('SKY2', 'SKY3', 'SKY4'):
                    raw_patches[name] = dummy_patch
                else:
                    pw = struct.unpack_from('<h', payload, 0)[0] if len(payload) >= 4 else 64
                    step = 4 if pw >= 128 else (3 if pw >= 64 else 2)
                    raw_patches[name] = compact_patch_columns(payload, horiz_step=step)
        clustered_flats = cluster_flats(raw_flats, luma_lut, max_flats=7)
        clustered_patches = cluster_patches(raw_patches, luma_lut, max_per_dim=3)

        in_s = in_p = in_f = False
        sprite_frame_canon = {}  # (prefix, frame_letter) -> compacted bytes
        compacted_entries = []

        for name, payload in entries:
            if name in ('S_START', 'SS_START'):
                in_s = True; compacted_entries.append((name, payload)); continue
            if name in ('S_END', 'SS_END'):
                in_s = False; compacted_entries.append((name, payload)); continue
            if name in ('P_START', 'PP_START', 'P1_START', 'P2_START', 'P3_START'):
                in_p = True; compacted_entries.append((name, payload)); continue
            if name in ('P_END', 'PP_END', 'P1_END', 'P2_END', 'P3_END'):
                in_p = False; compacted_entries.append((name, payload)); continue
            if name in ('F_START', 'FF_START', 'F1_START', 'F2_START', 'F3_START'):
                in_f = True; compacted_entries.append((name, payload)); continue
            if name in ('F_END', 'FF_END', 'F1_END', 'F2_END', 'F3_END'):
                in_f = False; compacted_entries.append((name, payload)); continue

            if len(payload) == 0:
                compacted_entries.append((name, payload))
                continue

            if in_s:
                pref = name[:4]
                if pref not in kept_sprites:
                    continue  # drop unused sprite directory entry completely
                # Share angles & redundant animation frames while keeping sprites sharp (h=2..3)
                frame_ch = canonical_sprite_frame(pref, name[4:5])
                frame_key = pref + frame_ch
                if frame_key not in sprite_frame_canon:
                    if pref in WEAPON_SPRITES:
                        step = 2
                    elif pref in ENEMY_SPRITES:
                        step = 3
                    else:
                        step = 4
                    sprite_frame_canon[frame_key] = compact_patch_columns(payload, horiz_step=step)
                compacted_entries.append((name, sprite_frame_canon[frame_key]))
            elif in_p:
                compacted_entries.append((name, clustered_patches.get(name, payload)))
            elif in_f:
                compacted_entries.append((name, clustered_flats.get(name, payload)))
            elif name in MAP_SUBLUMPS or is_map_marker(name):
                compacted_entries.append((name, payload))
            elif name in ('PLAYPAL', 'COLORMAP', 'PNAMES', 'TEXTURE1', 'TEXTURE2'):
                compacted_entries.append((name, payload))
            elif name in DROP_SCREENS or not keep_other_lump(name):
                compacted_entries.append((name, dummy_patch))
            elif name.startswith(('STCFN', 'STTNUM', 'STYSNUM', 'STGNUM', 'STKEYS')):
                compacted_entries.append((name, compact_patch_columns(payload, horiz_step=1)))
            else:
                compacted_entries.append((name, compact_patch_columns(payload, horiz_step=2)))
        entries = compacted_entries

    out = bytearray(b'IWAD' + struct.pack('<ii', 0, 0))   # header patched later
    directory = bytearray()
    dedup_pos = {}
    for name, payload in entries:
        if compact and len(payload) > 0 and payload in dedup_pos:
            newpos = dedup_pos[payload]
        else:
            while len(out) & 3:                               # 4-byte align every lump filepos
                out += b'\x00'
            newpos = len(out)
            out += payload
            if compact and len(payload) > 0:
                dedup_pos[payload] = newpos
        directory += struct.pack('<ii', newpos, len(payload))
        directory += name.encode('latin1')[:8].ljust(8, b'\x00')
    while len(out) & 3:
        out += b'\x00'
    infotableofs = len(out)
    out += directory
    struct.pack_into('<ii', out, 4, len(entries), infotableofs)   # numlumps, infotableofs (LE)
    return bytes(out), nmaps


def emit_c(out_path, name, blob):
    with open(out_path, 'w') as f:
        f.write('#pragma GCC optimize ("-O0")\n')
        f.write(f'const unsigned char {name}[] __attribute__((aligned(4))) = {{\n')
        for i in range(0, len(blob), 16):
            f.write(','.join(str(b) for b in blob[i:i + 16]) + ',\n')
        f.write('};\n')


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('wad')
    ap.add_argument('out')
    ap.add_argument('--name', default='doom_iwad')
    ap.add_argument('--drop-audio', action='store_true',
                    help='drop sfx/music lumps (safe: sound is stubbed) to fit the 4 MB flash')
    ap.add_argument('--drop-demos', action='store_true',
                    help='drop DEMO* lumps (attract demo must be disabled in d_main.c)')
    ap.add_argument('--keep-maps', default=None,
                    help='comma list of maps to keep (e.g. E1M1); others are dropped')
    ap.add_argument('--cull-graphics', action='store_true',
                    help='drop wall patches + flats not referenced by the kept maps '
                         '(keeps animation ranges, switch pairs, sky/finale lumps)')
    ap.add_argument('--merge', default=None, metavar='WAD:LUMP1,LUMP2,...',
                    help='append named graphic lumps from a second WAD verbatim '
                         '(e.g. gbadoom.wad:STGANUM0,...,STGANUM9 for the small HUD font)')
    ap.add_argument('--compact', action='store_true',
                    help='compact patches/sprites/screens and deduplicate lumps for <=1.5 MiB fls0')
    ap.add_argument('--bin', dest='bin_out', default=None,
                    help='also write raw baked .wad bytes to this path')
    a = ap.parse_args()

    with open(a.wad, 'rb') as f:
        data = f.read()
    magic, lumps = read_dir(data)
    if magic != b'IWAD':
        sys.exit(f'{a.wad}: not an IWAD (magic={magic!r})')

    keep_maps = set(a.keep_maps.split(',')) if a.keep_maps else None
    lumps = filter_lumps(lumps, a.drop_audio, a.drop_demos, keep_maps)

    extra = []
    if a.merge:
        mpath, _, mnames = a.merge.partition(':')
        with open(mpath, 'rb') as f:
            mdata = f.read()
        mmagic, mlumps = read_dir(mdata)
        if mmagic not in (b'IWAD', b'PWAD'):
            sys.exit(f'{mpath}: not a WAD (magic={mmagic!r})')
        mdir = {name: (fp, sz) for fp, sz, name in mlumps}
        for name in mnames.split(','):
            if name not in mdir:
                sys.exit(f'{mpath}: missing merge lump {name!r}')
            fp, sz = mdir[name]
            extra.append((name, mdata[fp:fp + sz]))

    texmap, texorder, texpatches = build_texture_map(data, lumps)
    used_tex = None
    if a.cull_graphics:
        lumps, used_tex = cull_unreferenced(data, lumps, texorder, texpatches)
    overrides = {}
    drop_lumps = ()
    if a.compact and used_tex is not None:
        texmap, tex1_bytes, pnames_bytes = build_compact_textures(data, lumps, used_tex)
        overrides['TEXTURE1'] = tex1_bytes
        overrides['PNAMES'] = pnames_bytes
        drop_lumps = ('TEXTURE2',)
    blob, nmaps = build(data, lumps, texmap, extra, compact=a.compact,
                        overrides=overrides, drop_lumps=drop_lumps)
    emit_c(a.out, a.name, blob)
    if a.bin_out:
        with open(a.bin_out, 'wb') as f:
            f.write(blob)
    print(f'preprocessed: {len(lumps)} lumps (+{len(extra)} merged), {nmaps} maps, '
          f'{len(texmap)} textures, {len(blob)} bytes ({len(blob)/1024:.1f} KiB) -> {a.out}')


if __name__ == '__main__':
    main()
