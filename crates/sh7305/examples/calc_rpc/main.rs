//! SH7305 / fx-9860GII Resident USB RPC Add-in (`RPC.g1a`) & Host `libusb` Client.
//!
//! Launches once on the physical calculator (`@RPC`), opens Casio's native USB bulk
//! interface (`Comm_Open(0x0020)` -> `0x07CF:0x6101` CESG502), and serves live
//! `PING` / `INFO` / `READ_MEM` / `WRITE_MEM` / `EXEC` / `QUIT` commands over USB
//! with a safe `VBR` exception catcher so arbitrary hardware probes can be uploaded
//! and executed in RAM without touching NOR flash or manually copying `.g1a` files.
//!
//! Usage:
//!   cargo run --release -p sh7305 --example calc_rpc -- build <out.g1a>
//!   cargo run --release -p sh7305 --example calc_rpc -- emu-test <rom.bin>
//!   cargo run --release -p sh7305 --example calc_rpc -- ping
//!   cargo run --release -p sh7305 --example calc_rpc -- info
//!   cargo run --release -p sh7305 --example calc_rpc -- peek <hex_addr> [width=4] [count=1]
//!   cargo run --release -p sh7305 --example calc_rpc -- poke <hex_addr> <hex_val> [width=4]
//!   cargo run --release -p sh7305 --example calc_rpc -- selftest
//!   cargo run --release -p sh7305 --example calc_rpc -- quit

use sh7305::asm;
mod emu_harness;
mod fuzz;
#[path = "../common/g1a.rs"]
mod g1a;
mod probes;
mod protocol;
mod put_file;
mod rpc_g1a;
mod usb_client;

use std::env;
use std::fs;
use std::process;

use asm::Asm;
use emu_harness::{build_demo_add_snippet, build_demo_fault_snippet, run_emu_test};
use fuzz::isa::{run_fuzz_cpu, run_fuzz_dsp};
use fuzz::mbt::{run_fuzz_cache, run_fuzz_ctrl, run_fuzz_dmac};
use probes::deep_parity::*;
use probes::dsp::*;
use probes::isa_sweep::*;
use probes::mmu_mbt::*;
use probes::periph::*;
use probes::{ProbeSpec, capture_silicon_fixtures, run_live_probe};
use protocol::*;
use rpc_g1a::build_rpc_g1a;
use usb_client::UsbRpcClient;

// ---------------------------------------------------------------------------
// CLI entry point
// ---------------------------------------------------------------------------

fn parse_hex(s: &str) -> u32 {
    let s = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    u32::from_str_radix(s, 16).unwrap_or_else(|e| {
        eprintln!("Invalid hex '{s}': {e}");
        process::exit(1);
    })
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        eprintln!(
            "Usage:\n  calc_rpc build <out.g1a>\n  calc_rpc emu-test <rom.bin>\n  calc_rpc ping\n  calc_rpc info\n  calc_rpc peek <hex_addr> [width=4] [count=1]\n  calc_rpc poke <hex_addr> <hex_val> [width=4]\n  calc_rpc selftest\n  calc_rpc quit"
        );
        process::exit(1);
    }

    match args[1].as_str() {
        "build" => {
            let out = args.get(2).map(String::as_str).unwrap_or("roms/RPC.g1a");
            let g1a = build_rpc_g1a();
            fs::write(out, &g1a).unwrap_or_else(|e| panic!("write {out}: {e}"));
            println!("Wrote {} bytes -> {out}", g1a.len());
        }
        "emu-test" => {
            let rom = args
                .get(2)
                .map(String::as_str)
                .unwrap_or("roms/fx9860gii.rom");
            run_emu_test(rom);
        }
        "ping" => {
            let mut c = UsbRpcClient::open().unwrap_or_else(|e| {
                eprintln!("Error: {e}");
                process::exit(1);
            });
            let v = c.ping().unwrap_or_else(|e| {
                eprintln!("Error: {e}");
                process::exit(1);
            });
            println!("PONG (0x{v:08X})");
        }
        "info" => {
            let mut c = UsbRpcClient::open().unwrap_or_else(|e| {
                eprintln!("Error: {e}");
                process::exit(1);
            });
            let info = c.info().unwrap_or_else(|e| {
                eprintln!("Error: {e}");
                process::exit(1);
            });
            println!(
                "RPC v{}  code_buf=0x{:08X}  out_buf=0x{:08X}  scratch=0x{:08X}  sp=0x{:08X}  vbr=0x{:08X}",
                info[0], info[1], info[2], info[3], info[4], info[5]
            );
        }
        "peek" => {
            if args.len() < 3 {
                eprintln!("Usage: calc_rpc peek <hex_addr> [width=4] [count=1]");
                process::exit(1);
            }
            let addr = parse_hex(&args[2]);
            let width: u16 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(4);
            let count: u16 = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(1);
            let mut c = UsbRpcClient::open().unwrap_or_else(|e| {
                eprintln!("Error: {e}");
                process::exit(1);
            });
            let bytes = c.read_mem(addr, width, count).unwrap_or_else(|e| {
                eprintln!("Error: {e}");
                process::exit(1);
            });
            for i in 0..count as usize {
                let a = addr.wrapping_add((i * width as usize) as u32);
                match width {
                    1 => println!("0x{a:08X}: 0x{:02X}", bytes[i]),
                    2 => println!(
                        "0x{a:08X}: 0x{:04X}",
                        u16::from_be_bytes([bytes[i * 2], bytes[i * 2 + 1]])
                    ),
                    4 => println!(
                        "0x{a:08X}: 0x{:08X}",
                        u32::from_be_bytes([
                            bytes[i * 4],
                            bytes[i * 4 + 1],
                            bytes[i * 4 + 2],
                            bytes[i * 4 + 3]
                        ])
                    ),
                    _ => {}
                }
            }
        }
        "poke" => {
            if args.len() < 4 {
                eprintln!("Usage: calc_rpc poke <hex_addr> <hex_val> [width=4]");
                process::exit(1);
            }
            let addr = parse_hex(&args[2]);
            let val = parse_hex(&args[3]);
            let width: u16 = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(4);
            let data: Vec<u8> = match width {
                1 => vec![val as u8],
                2 => (val as u16).to_be_bytes().to_vec(),
                4 => val.to_be_bytes().to_vec(),
                _ => {
                    eprintln!("width must be 1, 2, or 4");
                    process::exit(1);
                }
            };
            let mut c = UsbRpcClient::open().unwrap_or_else(|e| {
                eprintln!("Error: {e}");
                process::exit(1);
            });
            c.write_mem(addr, width, &data).unwrap_or_else(|e| {
                eprintln!("Error: {e}");
                process::exit(1);
            });
            println!("Wrote 0x{val:X} ({width}B) -> 0x{addr:08X}");
        }
        "selftest" => {
            let mut c = UsbRpcClient::open().unwrap_or_else(|e| {
                eprintln!("Error: {e}");
                process::exit(1);
            });
            let pong = c.ping().expect("PING");
            println!("1. PING -> 0x{pong:08X} OK");
            let info = c.info().expect("INFO");
            println!(
                "2. INFO -> v{} code_buf=0x{:08X} out_buf=0x{:08X} scratch=0x{:08X} sp=0x{:08X} vbr=0x{:08X}",
                info[0], info[1], info[2], info[3], info[4], info[5]
            );
            let pvr_bytes = c.read_mem(0xFF00_0030, 4, 1).expect("READ PVR");
            let pvr = u32::from_be_bytes(pvr_bytes.try_into().unwrap());
            println!("3. PEEK PVR (0xFF000030) -> 0x{pvr:08X}");

            let r_exec = c
                .exec(EXEC_FLAG_CATCH_EXC, 8, &build_demo_add_snippet())
                .expect("EXEC add");
            assert_eq!(r_exec.status, STATUS_OK);
            assert_eq!(r_exec.ret_val, 0xCAFE_BABE);
            let w0 = u32::from_be_bytes(r_exec.payload[0..4].try_into().unwrap());
            let w1 = u32::from_be_bytes(r_exec.payload[4..8].try_into().unwrap());
            println!(
                "4. EXEC add -> ret=0x{:08X} out=[0x{w0:08X}, 0x{w1:08X}] OK",
                r_exec.ret_val
            );

            let r_fault = c
                .exec(EXEC_FLAG_CATCH_EXC, 8, &build_demo_fault_snippet())
                .expect("EXEC fault");
            assert_eq!(r_fault.status, STATUS_EXEC_EXCEPTION);
            let expevt = u32::from_be_bytes(r_fault.payload[0..4].try_into().unwrap());
            let spc = u32::from_be_bytes(r_fault.payload[8..12].try_into().unwrap());
            println!(
                "5. EXEC illegal-opcode catch -> EXPEVT=0x{expevt:X} SPC=0x{spc:08X} RECOVERED!"
            );

            let pong2 = c.ping().expect("PING post-fault");
            println!("6. Post-fault PING -> 0x{pong2:08X} OK! Live USB RPC is 100% operational.");
        }
        "quit" => {
            let mut c = UsbRpcClient::open().unwrap_or_else(|e| {
                eprintln!("Error: {e}");
                process::exit(1);
            });
            c.quit().expect("QUIT");
            println!("Sent QUIT to @RPC.");
        }
        "put-file" => {
            if args.len() < 4 {
                eprintln!(
                    "Usage: calc_rpc put-file <local_path> <REMOTE.G1A> [--emu-rom <rom.bin>]"
                );
                process::exit(1);
            }
            let local_path = &args[2];
            let remote_name = &args[3];
            let emu_rom = args
                .windows(2)
                .find(|w| w[0] == "--emu-rom")
                .map(|w| w[1].as_str());
            if let Some(rom) = emu_rom {
                put_file::run_put_file_emu(local_path, remote_name, rom);
            } else {
                put_file::run_put_file_usb(local_path, remote_name);
            }
        }
        "probe" => {
            let suite = args.get(2).map(String::as_str).unwrap_or("cmt-gpio");
            let emu_only = args.iter().any(|a| a == "--emu-only");
            match suite {
                "cmt-gpio" => {
                    let (code, names) = build_probe_cmt_gpio_wdt_scif();
                    run_live_probe(suite, EXEC_FLAG_CATCH_EXC, &code, &names, emu_only);
                }
                "dsp" => {
                    let (code, names) = build_probe_dsp_basic();
                    run_live_probe(suite, EXEC_FLAG_CATCH_EXC, &code, &names, emu_only);
                }
                "dsp-explore" => {
                    let (code, names) = build_probe_dsp_explore();
                    run_live_probe(suite, EXEC_FLAG_CATCH_EXC, &code, &names, emu_only);
                }
                "dsp-enc" => {
                    let (code, names) = build_probe_dsp_enc();
                    run_live_probe(suite, EXEC_FLAG_CATCH_EXC, &code, &names, emu_only);
                }
                "dsp-disabled" => {
                    // Test what EXPEVT is raised when executing 0xF800_B005 with SR.DSP = 0!
                    let mut a = Asm::new();
                    a.emit(0xF800);
                    a.emit(0xB005);
                    a.rts();
                    a.nop();
                    let code = a.finish(0);
                    let names = vec!["DUMMY".to_string()];
                    run_live_probe(suite, EXEC_FLAG_CATCH_EXC, &code, &names, emu_only);
                }
                "cache" => {
                    let (code, names) = build_probe_cache();
                    run_live_probe(
                        suite,
                        EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED,
                        &code,
                        &names,
                        emu_only,
                    );
                }
                "wdt-scif-lcd" => {
                    let (code, names) = build_probe_wdt_scif_lcd();
                    run_live_probe(suite, EXEC_FLAG_CATCH_EXC, &code, &names, emu_only);
                }
                "dsp-ops" => {
                    let (code, names) = build_probe_dsp_ops();
                    run_live_probe(suite, EXEC_FLAG_CATCH_EXC, &code, &names, emu_only);
                }
                "dsp-ops2" => {
                    let (code, names) = build_probe_dsp_ops2();
                    run_live_probe(suite, EXEC_FLAG_CATCH_EXC, &code, &names, emu_only);
                }
                "dsp-dual-mod" => {
                    let (code, names) = build_probe_dsp_dual_mod();
                    run_live_probe(suite, EXEC_FLAG_CATCH_EXC, &code, &names, emu_only);
                }
                "dsp-regs" => {
                    let (code, names) = build_probe_dsp_regs();
                    run_live_probe(suite, EXEC_FLAG_CATCH_EXC, &code, &names, emu_only);
                }
                "dsp-dsr" => {
                    let (code, names) = build_probe_dsp_dsr();
                    run_live_probe(suite, EXEC_FLAG_CATCH_EXC, &code, &names, emu_only);
                }
                "dsp-edge" => {
                    let (code, names) = build_probe_dsp_edge();
                    run_live_probe(suite, EXEC_FLAG_CATCH_EXC, &code, &names, emu_only);
                }
                "mmu-exc" => {
                    let (code, names) = build_probe_mmu_exc();
                    run_live_probe(
                        suite,
                        EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED,
                        &code,
                        &names,
                        emu_only,
                    );
                }
                "dmac-periph" => {
                    let (code, names) = build_probe_dmac_periph();
                    run_live_probe(
                        suite,
                        EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED,
                        &code,
                        &names,
                        emu_only,
                    );
                }
                "silicon-mbt" => {
                    let (code, names) = build_probe_silicon_mbt();
                    run_live_probe(
                        suite,
                        EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED,
                        &code,
                        &names,
                        emu_only,
                    );
                }
                "sweep-decode-0" => {
                    let (code, names) = build_sweep_decode_0();
                    run_live_probe(
                        suite,
                        EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED,
                        &code,
                        &names,
                        emu_only,
                    );
                }
                "sweep-decode-4-8" => {
                    let (code, names) = build_sweep_decode_4_8();
                    run_live_probe(
                        suite,
                        EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED,
                        &code,
                        &names,
                        emu_only,
                    );
                }
                "sweep-decode-f" => {
                    let (code, names) = build_sweep_decode_f();
                    run_live_probe(
                        suite,
                        EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED,
                        &code,
                        &names,
                        emu_only,
                    );
                }
                "sweep-slot" => {
                    let (code, names) = build_sweep_slot();
                    run_live_probe(
                        suite,
                        EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED,
                        &code,
                        &names,
                        emu_only,
                    );
                }
                "sweep-user" => {
                    let (code, names) = build_sweep_user();
                    run_live_probe(
                        suite,
                        EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED,
                        &code,
                        &names,
                        emu_only,
                    );
                }
                "sweep-edges" => {
                    let (code, names) = build_sweep_edges();
                    run_live_probe(
                        suite,
                        EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED,
                        &code,
                        &names,
                        emu_only,
                    );
                }
                "mystery-ops" => {
                    let (code, names) = build_probe_mystery_ops();
                    run_live_probe(
                        suite,
                        EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED,
                        &code,
                        &names,
                        emu_only,
                    );
                }
                "mystery-ops2" => {
                    let (code, names) = build_probe_mystery_ops2();
                    run_live_probe(
                        suite,
                        EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED,
                        &code,
                        &names,
                        emu_only,
                    );
                }
                "repeat-re" => {
                    let (code, names) = build_probe_repeat_re();
                    run_live_probe(
                        suite,
                        EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED,
                        &code,
                        &names,
                        emu_only,
                    );
                }
                "mmu-cache-deep" => {
                    let (code, names) = build_probe_mmu_cache_deep();
                    run_live_probe(
                        suite,
                        EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED,
                        &code,
                        &names,
                        emu_only,
                    );
                }
                "periph-deep" => {
                    let (code, names) = build_probe_periph_deep();
                    run_live_probe(
                        suite,
                        EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED,
                        &code,
                        &names,
                        emu_only,
                    );
                }
                "deep-parity2" => {
                    let (code, names) = build_probe_deep_parity2();
                    run_live_probe(
                        suite,
                        EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED,
                        &code,
                        &names,
                        emu_only,
                    );
                }
                "lrui-ocache" => {
                    let (code, names) = build_probe_lrui_ocache();
                    run_live_probe(
                        suite,
                        EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED,
                        &code,
                        &names,
                        emu_only,
                    );
                }
                "parity3" => {
                    let (code, names) = build_probe_parity3();
                    run_live_probe(
                        suite,
                        EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED,
                        &code,
                        &names,
                        emu_only,
                    );
                }
                "parity4" => {
                    let (code, names) = build_probe_parity4();
                    run_live_probe(
                        suite,
                        EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED,
                        &code,
                        &names,
                        emu_only,
                    );
                }
                "lrui-itlb" => {
                    let (code, names) = build_probe_lrui_itlb();
                    run_live_probe(
                        suite,
                        EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED,
                        &code,
                        &names,
                        emu_only,
                    );
                }
                _ => {
                    eprintln!(
                        "Unknown probe suite '{suite}'. Available: cmt-gpio, dsp, dsp-explore, dsp-enc, dsp-disabled, dsp-ops, cache, wdt-scif-lcd"
                    );
                    process::exit(1);
                }
            }
        }
        "capture-fixtures" => {
            let out = args
                .get(2)
                .map(String::as_str)
                .unwrap_or("crates/sh7305/tests/fixtures/silicon_probes.sh73fix");
            let mut dsp_disabled = Asm::new();
            dsp_disabled.emit(0xF800);
            dsp_disabled.emit(0xB005);
            dsp_disabled.rts();
            dsp_disabled.nop();
            let dsp_disabled_code = dsp_disabled.finish(0);

            let make = |name: &'static str, flags: u32, (code, fields): (Vec<u8>, Vec<String>)| {
                ProbeSpec {
                    name,
                    flags,
                    code,
                    fields,
                }
            };
            let u = EXEC_FLAG_CATCH_EXC | EXEC_FLAG_UNCACHED;
            let c = EXEC_FLAG_CATCH_EXC;
            let specs = vec![
                make("cmt-gpio", c, build_probe_cmt_gpio_wdt_scif()),
                make("dsp", c, build_probe_dsp_basic()),
                make("dsp-enc", c, build_probe_dsp_enc()),
                ProbeSpec {
                    name: "dsp-disabled",
                    flags: c,
                    code: dsp_disabled_code,
                    fields: vec!["DUMMY".to_string()],
                },
                make("dsp-ops", c, build_probe_dsp_ops()),
                make("dsp-ops2", c, build_probe_dsp_ops2()),
                make("dsp-dual-mod", c, build_probe_dsp_dual_mod()),
                make("dsp-regs", c, build_probe_dsp_regs()),
                make("dsp-dsr", c, build_probe_dsp_dsr()),
                make("dsp-edge", c, build_probe_dsp_edge()),
                make("cache", u, build_probe_cache()),
                make("wdt-scif-lcd", c, build_probe_wdt_scif_lcd()),
                make("mmu-exc", u, build_probe_mmu_exc()),
                make("dmac-periph", u, build_probe_dmac_periph()),
                make("silicon-mbt", u, build_probe_silicon_mbt()),
                make("sweep-decode-0", u, build_sweep_decode_0()),
                make("sweep-decode-4-8", u, build_sweep_decode_4_8()),
                make("sweep-decode-f", u, build_sweep_decode_f()),
                make("sweep-slot", u, build_sweep_slot()),
                make("sweep-user", u, build_sweep_user()),
                make("sweep-edges", u, build_sweep_edges()),
                make("mystery-ops", u, build_probe_mystery_ops()),
                make("mystery-ops2", u, build_probe_mystery_ops2()),
                make("repeat-re", u, build_probe_repeat_re()),
                make("periph-deep", u, build_probe_periph_deep()),
                make("parity3", u, build_probe_parity3()),
                make("parity4", u, build_probe_parity4()),
            ];
            capture_silicon_fixtures(&specs, std::path::Path::new(out));
        }
        "fuzz" => {
            let mode = args.get(2).map(String::as_str).unwrap_or("cpu");
            let batches: usize = args
                .get(3)
                .filter(|s| !s.starts_with("--"))
                .and_then(|s| s.parse().ok())
                .unwrap_or(10);
            let seed: u64 = args
                .get(4)
                .filter(|s| !s.starts_with("--"))
                .and_then(|s| s.parse().ok())
                .unwrap_or(1);
            let emu_only = args.iter().any(|a| a == "--emu-only");
            match mode {
                "cpu" => run_fuzz_cpu(batches, seed, emu_only),
                "dsp" => run_fuzz_dsp(batches, seed, emu_only),
                "dmac" => run_fuzz_dmac(batches, seed, emu_only),
                "cache" => run_fuzz_cache(batches, seed, emu_only),
                "ctrl" => run_fuzz_ctrl(batches, seed, emu_only),
                "stateful" => {
                    run_fuzz_dmac(batches, seed, emu_only);
                    run_fuzz_cache(batches, seed, emu_only);
                    run_fuzz_ctrl(batches, seed, emu_only);
                }
                _ => {
                    eprintln!(
                        "Unknown fuzz mode '{mode}'. Available: cpu, dsp, dmac, cache, ctrl, stateful"
                    );
                    process::exit(1);
                }
            }
        }
        other => {
            eprintln!("Unknown command: {other}");
            process::exit(1);
        }
    }
}
