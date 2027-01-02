# calculator

A clean-room SH7305 emulator for the monochrome 128×64 fx-9860GII (Power Graphic 2) graphing calculator, written in Rust and compiled to WebAssembly.

No proprietary ROMs, fonts, or assets are included. Out of the box you can run bundled open-source `.g1a` add-ins via clean-room HLE syscalls, load your own ROM (stored locally in IndexedDB), or dump one from your calculator over WebUSB.

## Features

- **SH7305 hardware core** — SH-4A + DSP CPU, MMU, caches, flash/RAM, timers, LCD, keypad, serial (`SCIF0`), and USB 2.0, calibrated against real silicon.
- **ROM-free `.g1a` runner** — Boot bundled open-source add-ins or your own `.g1a` binaries without an OS ROM.
- **USB & storage** — Read-only WebUSB ROM dumper, virtual USB host (Protocol 7.00 / Mass Storage), `fls0` and Main Memory manager, and Casio BASIC editor.
- **Debugging & rewind** — Disassembler with syscall names, breakpoints, watchpoints, symbol loading, profiler, savestates, and rewind.
- **Web app** — Off-main-thread Web Worker runtime, offline PWA, cross-tab/WebSerial link, macros, and PNG/GIF capture.

## Layout

- `crates/sh7305` — Emulator core, HLE runtime, filesystem tools, and test ROM
- `crates/wasm` — WebAssembly bridge (`wasm-bindgen`)
- `web` — Browser frontend (TypeScript + Vite)

## Development

```bash
nix develop
cargo test --workspace
cd web && pnpm install --frozen-lockfile && pnpm run dev
```

Additional checks:

```bash
cargo kani -p sh7305 --lib --output-format=terse --jobs 4
cd web && pnpm test && pnpm run build && pnpm run test:e2e
```

Real-ROM integration tests use a gitignored `roms/fx9860gii.rom` and skip automatically if absent.

## CLI tools

Run examples from `crates/sh7305/examples/` with `cargo run --release -p sh7305 --example <name> -- ...`:

- `trace_rom` — Headless ROM tracer and MMIO logger
- `probe_tool` — Hardware probe builder and silicon-vs-emulator diff tool
- `calc_rpc` — USB RPC add-in and `libusb` client for live hardware testing
- `gdb_stub` — GDB Remote Serial Protocol server

## Disclaimer & license

Independent open-source project, not affiliated with or endorsed by Casio Computer Co., Ltd. or Renesas Electronics Corporation. Trademarks belong to their respective owners and are used solely to identify hardware compatibility.

Licensed under [GPL-3.0-or-later](LICENSE) (DOOM port in `doom/` under [GPL-2.0-or-later](doom/LICENSE); bundled add-in licenses in [LICENSES.md](web/public/addins/LICENSES.md)).
