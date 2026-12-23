# DOOM for Casio fx-9860GII (`DOOM.g1a`)

A standalone big-endian SH-4A `.g1a` port of DOOM (derived from id Software DOOM → PrBoom → GBADoom → [LoopyDOOM](https://github.com/ThroatyMumbo/LoopyDOOM)) targeting both:

- **Emulator (no-ROM HLE mode & real Casio OS `02.09.0201` ROM)**
- **Physical Casio fx-9860GII (SH7305, OS `02.09.0201`)**

The bundled `web/public/addins/doom.g1a` (765 KiB) embeds open-source [Freedoom Phase 1](https://github.com/freedoom/freedoom) E1M1 assets (BSD-3-Clause) and stays under Casio OS's 768 KiB (`0x00300000..0x003BFFFF`) virtual add-in mapping ceiling.

## Controls

| Calculator Key | Action |
| --- | --- |
| `▲` / `▼` / `◀` / `▶` | Move forward/back, turn left/right |
| `SHIFT` or `ALPHA` | Fire |
| `EXE` or `OPTN` | Use / open door / confirm menu |
| `F1` / `(` and `F2` / `)` | Strafe left / right |
| `F3` | Cycle weapon |
| `F4` | Automap |
| `F5` | Cycle render mode: Clear 3D (outlined) → Textured 2×2 → 5-shade Grayscale |
| `F6` | Toggle crisp 8-pixel bottom mini-HUD (`HP / AR / AM / Keys`) |
| `EXIT` | Doom in-game menu |
| `MENU` | Clean exit back to Casio OS Main Menu |

## Building from Source

Inside `nix develop` (which provides `sh3eb-elf-gcc`, `sh3eb-elf-ld`, and `python3`):

```sh
# Build with Freedoom Phase 1 (open source)
nix develop -c make -C doom WAD=/path/to/freedoom1.wad

# Or build with your own DOOM1.WAD (shareware / registered)
nix develop -c make -C doom WAD=/path/to/doom1.wad
```

Output: `doom/build/DOOM.g1a` (enforced `<= 768 KiB` at link time in `platform/fx9860g.ld`).

## Verifying in the Emulator

```sh
# HLE no-ROM mode only
nix develop -c cargo run --release -p sh7305 --example verify_doom -- web/public/addins/doom.g1a

# Both HLE and real Casio OS ROM (installs alongside existing fls0 apps, plays E1M1, exits cleanly)
nix develop -c cargo run --release -p sh7305 --example verify_doom -- web/public/addins/doom.g1a /path/to/fx-9860gii-02.09.0201.rom
```

## Installing on a Physical Casio fx-9860GII

Safety notes: runs at the stock 29.49 MHz clock (no CPG overclocking), uses Casio OS VRAM syscalls (`0x0135` / `0x0028` / `0x0143`), never writes raw NOR flash registers, and returns cleanly to Casio OS Main Menu on `MENU`. Back up your calculator data before transferring new add-ins.

1. Make sure at least **~770 KiB** of Storage Memory (`fls0`) is free (`SYSTEM` → `F2 MEM` → `F2 Storage`).
2. Transfer over USB using either:
   - **Casio LINK mode**: open **LINK** → **`F2` (RECV)** and run:
     ```sh
     nix develop -c p7 send -o DOOM.G1A web/public/addins/doom.g1a
     ```
   - **Live `@RPC` mode**: while `RPC.g1a` is running, stream via Casio OS's native `Bfile_*` syscalls with automatic on-device CRC-32 verification:
     ```sh
     nix develop -c cargo run --release -p sh7305 --example calc_rpc -- put-file web/public/addins/doom.g1a DOOM.G1A
     ```
3. Launch **DOOM** from the Casio Main Menu. Press `MENU` at any time to exit cleanly.

## License

- Engine (`doom/source/`, `doom/include/`, `doom/platform/`): **GNU General Public License v2.0** (`doom/LICENSE`, `doom/NOTICE`).
- Bundled WAD data (`web/public/addins/doom.g1a`): **Freedoom Phase 1**, **BSD-3-Clause** (`web/public/addins/LICENSES.md`).
