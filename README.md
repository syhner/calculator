# calculator

Clean-room SH-4A (`SH7305`) hardware emulator targeting the monochrome 128×64 graphing calculator (fx-9860GII Power Graphic 2 revision), compiled to WebAssembly for the browser and calibrated to 0-diff parity against physical SH7305 silicon.

No proprietary ROMs, fonts, icons, or branding are included. Load a ROM dumped from your own calculator locally in the browser (persisted only in `IndexedDB`), extract one directly over WebUSB, run `.g1a` add-ins directly via the clean-room HLE syscall layer, or run the built-in SH-4A test ROM.

This is an independent open-source project and is not affiliated with, endorsed by, or sponsored by Casio Computer Co., Ltd. or Renesas Electronics Corporation. All product names and trademarks are the property of their respective owners and are used solely to identify hardware compatibility.

## Features

- **SH7305 Core & Silicon Parity** — Clean-room Rust implementation of the SH-4A + SH4AL-DSP CPU, 32 KiB 4-way I/O-Caches, MMU (UTLB/ITLB), NOR flash/RAMs, DMAC, CPG, INTC, TMU/ETMU/CMT, RTC, T6K11/ML9801 128×64 LCD, KEYSC matrix, BCD unit, GPIO, SCIF0, USB 2.0 function controller, and versioned savestates — verified for 0-diff parity against real hardware via live USB probes and model-based fuzzing.
- **No-ROM `.g1a` HLE Runner, Built-in Add-ins & WebUSB ROM Extraction** — Boot bundled open-source `.g1a` games and utilities (ChessOS, fx-mines, Base-N, Physics, Chemistry, Electronics, Timer, ASCII, NetTools) or your own `.g1a` add-ins directly via clean-room HLE Casio OS syscalls (with full v7 savestate, rewind, save-slot, and IndexedDB resume parity), or dump your own calculator's ROM in Chrome/Edge/Brave using a read-only Protocol 7.00 RAM stub (never writes to flash; stays strictly local).
- **Virtual USB Host (Protocol 7.00 & Mass Storage)** — Attach virtual VBUS, enumerate the emulated calculator over SH7305 USB 2.0, query Protocol 7.00 device info, send files into `fls0` over emulated USB, and inspect USB Mass Storage (BOT/SCSI) sectors.
- **Web Worker Runtime & Time-Travel Rewind** — Runs WASM (`wasm-opt -O3`) and GIF encoding off the main thread for responsive `Max` speed mode, with a rolling savestate ring buffer for one-click rewind (`Alt+←`), timeline scrubbing, and debugger step-back.
- **Interactive Debugger** — Execution breakpoints, memory watchpoints, SH-4A + SH4AL-DSP disassembly with Casio fx-9860GII syscall name resolution, step-back rewind, hardware/MMIO/cache/MMU inspector, ELF and `.map` symbol loading, and a cycle/cache profiler.
- **Storage (`fls0`) & Main Memory (`MCS`) Manager** — Install, inspect, export, and optimize `.g1a` add-ins and `.g1m` files (including drag-and-drop), edit Casio BASIC programs, and inspect or directly export live Main Memory (programs, real/complex lists, matrices) as `.g1m`.
- **Serial Link, Macros & Web UX** — Virtual 3-pin serial link (`SCIF0`) across browser tabs or to real hardware via WebSerial, recordable/scriptable keystroke macros, PNG screenshots and animated GIF LCD recording, grayscale LCD rendering with backlight, speed control, save slots, keyboard shortcuts, and offline PWA support.

## Architecture

- `crates/sh7305` — Pure Rust emulator core, disassembler, HLE syscalls, virtual USB host, `fls0`/MCS filesystem tools, and hand-assembled test ROM.
- `crates/wasm` — Thin `wasm-bindgen` WebAssembly bridge.
- `web` — Vanilla TypeScript + Vite PWA frontend with dedicated Web Worker runtime and Vitest unit tests.

## Development

```bash
nix develop
cargo test --workspace
cargo kani -p sh7305 --lib --output-format=terse --jobs 4

cd web
npm ci
npm test
npm run build
npm run test:e2e
npm run dev
```

Integration tests in `crates/sh7305/tests/real_rom.rs` (plus real-ROM tests in `mainmem` and `usb_host`) run against a gitignored `roms/fx9860gii.rom` and skip cleanly when no ROM is present.

Production build (uses relative `./` asset paths by default; override with `VITE_BASE`):

```bash
cd web && npm run build
```

## CI & GitHub Pages

- `.github/workflows/ci.yml` — Runs `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, Vitest frontend tests (`npm test`), the full WASM (`wasm-opt -O3`) + TypeScript + Vite production build, and Playwright Chromium E2E smoke tests (`npm run test:e2e`) on pushes to `main` and pull requests.
- `.github/workflows/pages.yml` — Builds `web/dist` with `VITE_BASE=./` and deploys to GitHub Pages on pushes to `main` or manual `workflow_dispatch`. Enable **Settings → Pages → Source: GitHub Actions** in the repository to activate deployment.

## Hardware & Developer Tools

Examples in `crates/sh7305/examples/` (run via `cargo run --release -p sh7305 --example <name> -- ...`):

- `trace_rom` — Headless ROM tracer, disassembler, and MMIO logger.
- `probe_tool` — Hardware probe `.g1a` builder and silicon-vs-emulator diff tool.
- `calc_rpc` — Resident USB RPC add-in (`@RPC`) and `libusb` host client for live silicon testing.
- `gdb_stub` — GDB Remote Serial Protocol server for attaching `sh3eb-elf-gdb` / `gdb-multiarch`.
