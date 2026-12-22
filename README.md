# calculator

Clean-room SH-4A (`SH7305`) hardware emulator targeting the monochrome 128×64 graphing calculator (fx-9860GII Power Graphic 2 revision), compiled to WebAssembly for the browser and calibrated against physical SH7305 silicon.

No proprietary ROMs, fonts, icons, or branding are included. Load a ROM dumped from your own calculator locally in the browser (persisted only in `IndexedDB`), or use the built-in SH-4A test ROM.

## Architecture

- `crates/sh7305` — Pure Rust emulator core: SH-4A + SH4AL-DSP CPU, 32 KiB 4-way I/O-Caches, MMU (UTLB & ITLB), NOR flash/RAMs, DMAC, CPG, INTC, TMU/ETMU/CMT, RTC, T6K11/ML9801 128×64 LCD, KEYSC matrix, BCD unit, GPIO, SCIF0, USB, versioned savestates, disassembler, and a hand-assembled test ROM.
- `crates/wasm` — Thin `wasm-bindgen` bridge.
- `web` — Vanilla TypeScript + Vite frontend (`<canvas>` LCD with backlight, interactive keypad + keyboard shortcuts, `IndexedDB` persistence, and a live CPU/memory/MMIO debugger).

## Development

```bash
nix develop
cargo test --workspace
cargo kani -p sh7305 --lib --output-format=terse --jobs 4

cd web
npm install
npm run dev
```

Integration tests in `crates/sh7305/tests/real_rom.rs` run against a gitignored `roms/fx9860gii.rom` and skip cleanly when no ROM is present.

Production build:

```bash
cd web && npm run build
```

## Hardware Tools

Examples in `crates/sh7305/examples/` (run via `cargo run --release -p sh7305 --example <name> -- ...`):

- `trace_rom` — Headless ROM tracer, disassembler, and MMIO logger.
- `probe_tool` — Hardware probe `.g1a` builder and silicon-vs-emulator diff tool.
- `calc_rpc` — Resident USB RPC add-in (`@RPC`) and `libusb` host client for live silicon testing.
