# calculator

Clean-room SH-4A (`SH7305`) hardware emulator targeting the monochrome 128×64 graphing calculator (fx-9860GII Power Graphic 2 revision), compiled to WebAssembly for the browser and calibrated to 0-diff parity against physical SH7305 silicon.

No proprietary ROMs, fonts, icons, or branding are included. Load a ROM dumped from your own calculator locally in the browser (persisted only in `IndexedDB`), extract one directly over WebUSB, or run the built-in SH-4A test ROM.

## Features

- **SH7305 Core & Silicon Parity** — Clean-room Rust implementation of the SH-4A + SH4AL-DSP CPU, 32 KiB 4-way I/O-Caches, MMU (UTLB/ITLB), NOR flash/RAMs, DMAC, CPG, INTC, TMU/ETMU/CMT, RTC, T6K11/ML9801 128×64 LCD, KEYSC matrix, BCD unit, GPIO, SCIF0, USB, and versioned savestates — verified for 0-diff parity against real hardware via live USB probes and model-based fuzzing.
- **WebUSB ROM Extraction** — Dump your own calculator's ROM directly in Chrome/Edge/Brave using a read-only Protocol 7.00 RAM stub; never writes to flash and keeps ROM data strictly local.
- **Interactive Debugger** — Execution breakpoints, memory watchpoints, SH-4A + SH4AL-DSP disassembly, hardware/MMIO/cache/MMU inspector, ELF and `.map` symbol loading, and a cycle/cache profiler.
- **Storage Memory (`fls0`) Manager** — Install, inspect, export, and optimize `.g1a` add-ins and `.g1m` files (including drag-and-drop), plus an integrated Casio BASIC editor.
- **Virtual Serial Link & Web UX** — Virtual 3-pin serial link (`SCIF0`) across browser tabs, grayscale LCD rendering with backlight, execution speed control, multiple save slots, keyboard shortcuts, and offline PWA support.

## Architecture

- `crates/sh7305` — Pure Rust emulator core, disassembler, filesystem tools, and hand-assembled test ROM.
- `crates/wasm` — Thin `wasm-bindgen` WebAssembly bridge.
- `web` — Vanilla TypeScript + Vite PWA frontend.

## Development

```bash
nix develop
cargo test --workspace
cargo kani -p sh7305 --lib --output-format=terse --jobs 4

cd web
npm ci
npm run dev
```

Integration tests in `crates/sh7305/tests/real_rom.rs` run against a gitignored `roms/fx9860gii.rom` and skip cleanly when no ROM is present.

Production build (uses relative `./` asset paths by default; override with `VITE_BASE`):

```bash
cd web && npm run build
```

## CI & GitHub Pages

- `.github/workflows/ci.yml` — Runs `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and the full WASM + TypeScript + Vite production build on pushes to `main` and pull requests.
- `.github/workflows/pages.yml` — Builds `web/dist` with `VITE_BASE=./` and deploys to GitHub Pages on pushes to `main` or manual `workflow_dispatch`. Enable **Settings → Pages → Source: GitHub Actions** in the repository to activate deployment.

## Hardware & Developer Tools

Examples in `crates/sh7305/examples/` (run via `cargo run --release -p sh7305 --example <name> -- ...`):

- `trace_rom` — Headless ROM tracer, disassembler, and MMIO logger.
- `probe_tool` — Hardware probe `.g1a` builder and silicon-vs-emulator diff tool.
- `calc_rpc` — Resident USB RPC add-in (`@RPC`) and `libusb` host client for live silicon testing.
- `gdb_stub` — GDB Remote Serial Protocol server for attaching `sh3eb-elf-gdb` / `gdb-multiarch`.
