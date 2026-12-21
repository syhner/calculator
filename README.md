# calculator

Clean-room SH-4A (`SH7305`) hardware emulator targeting the monochrome 128×64 graphing calculator (fx-9860GII Power Graphic 2 revision), compiled to WebAssembly for the browser.

No proprietary ROMs, fonts, icons, or branding are included. Load a ROM dumped from your own physical calculator locally in the browser, or use the built-in clean-room SH-4A test ROM.

## Architecture

- `crates/sh7305` — Pure Rust SH-4A CPU core, MMU/UTLB, NOR flash, RAM/on-chip RAMs, T6K11/ML9801 128×64 LCD, KEYSC matrix, TMU timers, RTC, INTC, disassembler, and a hand-assembled SH-4A test ROM.
- `crates/wasm` — Thin `wasm-bindgen` bridge.
- `web` — Vanilla TypeScript + Vite frontend (`<canvas>` LCD, interactive keypad + keyboard shortcuts, `IndexedDB` persistence, toggleable CPU/memory debugger).

## Development

```bash
nix develop
cargo test --workspace

cd web
npm install
npm run dev
```

Production build:

```bash
cd web && npm run build
```
