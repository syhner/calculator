//! Standalone GDB Remote Serial Protocol (RSP) server for the SH7305 emulator.
//!
//! Usage:
//!   cargo run --release -p sh7305 --example gdb_stub -- [OPTIONS]
//!
//! Options:
//!   --rom <path>          Load a calculator ROM binary (defaults to built-in test ROM)
//!   --test-rom            Use the built-in diagnostic SH-4A test ROM (default)
//!   --listen <host:port>  TCP address to listen on (default: 127.0.0.1:1234)
//!   --g1a <path>          Install a .g1a/.g1m file into fls0 before starting (repeatable)
//!   --run                 Run emulator while waiting for GDB to connect (default: start halted)
//!   --help, -h            Print this help message

use std::env;
use std::fs;
use std::net::TcpListener;
use std::path::Path;
use std::process;

use sh7305::Machine;
use sh7305::gdb::{GdbStub, SessionOutcome};

fn print_usage(prog: &str) {
    println!(
        concat!(
            "Usage: {prog} [OPTIONS]\n",
            "\n",
            "Options:\n",
            "  --rom <path>          Load a calculator ROM binary (defaults to built-in test ROM)\n",
            "  --test-rom            Use the built-in diagnostic SH-4A test ROM (default)\n",
            "  --listen <host:port>  TCP listen address (default: 127.0.0.1:1234)\n",
            "  --g1a <path>          Install a .g1a/.g1m file into fls0 before starting (repeatable)\n",
            "  --run                 Run emulator while waiting for GDB (default: start halted)\n",
            "  --help, -h            Show this help message"
        ),
        prog = prog
    );
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let prog = args.first().map(String::as_str).unwrap_or("gdb_stub");

    let mut rom_path: Option<String> = None;
    let mut use_test_rom = false;
    let mut listen_addr = String::from("127.0.0.1:1234");
    let mut g1a_paths: Vec<String> = Vec::new();
    let mut run_while_waiting = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => {
                print_usage(prog);
                return;
            }
            "--rom" => {
                i += 1;
                let Some(path) = args.get(i) else {
                    eprintln!("Error: --rom requires a <path> argument");
                    process::exit(2);
                };
                rom_path = Some(path.clone());
                use_test_rom = false;
            }
            "--test-rom" => {
                use_test_rom = true;
                rom_path = None;
            }
            "--listen" => {
                i += 1;
                let Some(addr) = args.get(i) else {
                    eprintln!("Error: --listen requires a <host:port> argument");
                    process::exit(2);
                };
                listen_addr = addr.clone();
            }
            "--g1a" => {
                i += 1;
                let Some(path) = args.get(i) else {
                    eprintln!("Error: --g1a requires a <path> argument");
                    process::exit(2);
                };
                g1a_paths.push(path.clone());
            }
            "--run" => {
                run_while_waiting = true;
            }
            other => {
                eprintln!("Error: unknown option '{other}'");
                print_usage(prog);
                process::exit(2);
            }
        }
        i += 1;
    }

    let mut machine = Machine::new();
    if let Some(ref path) = rom_path {
        let data = fs::read(path).unwrap_or_else(|e| {
            eprintln!("Failed to read ROM '{path}': {e}");
            process::exit(1);
        });
        machine.load_rom(&data);
        println!("Loaded ROM: {path} ({} bytes)", data.len());
    } else {
        let _ = use_test_rom;
        machine.load_test_rom();
        println!("Loaded built-in SH-4A diagnostic test ROM");
    }

    for path in &g1a_paths {
        let data = fs::read(path).unwrap_or_else(|e| {
            eprintln!("Failed to read '{path}': {e}");
            process::exit(1);
        });
        let name = Path::new(path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(path.as_str());
        match machine.fls0_write_file(name, &data) {
            Ok(res) => {
                println!(
                    "Installed '{name}' into fls0 ({} bytes, replaced={})",
                    res.size, res.replaced
                );
            }
            Err(e) => {
                eprintln!("Failed to install '{path}' into fls0: {e}");
                process::exit(1);
            }
        }
    }

    let listener = TcpListener::bind(&listen_addr).unwrap_or_else(|e| {
        eprintln!("Failed to bind TCP listener on '{listen_addr}': {e}");
        process::exit(1);
    });
    let bound_addr = listener
        .local_addr()
        .map(|a| a.to_string())
        .unwrap_or(listen_addr);

    println!();
    println!("SH7305 GDB RSP stub listening on {bound_addr}");
    if run_while_waiting {
        println!("Mode: running emulator until GDB connects (--run)");
    } else {
        println!(
            "Mode: halted at PC=0x{:08X}, waiting for GDB connection",
            machine.cpu.pc
        );
    }
    println!();
    println!("Connect with:");
    println!("  sh3eb-elf-gdb -ex \"target remote {bound_addr}\"");
    println!(
        "  gdb-multiarch -ex \"set architecture sh4\" -ex \"set endian big\" -ex \"target remote {bound_addr}\""
    );
    println!("Monitor commands: monitor info | monitor regs | monitor reset | monitor help");

    let mut stub = GdbStub::new();
    loop {
        let outcome = if run_while_waiting {
            stub.serve_listener_while_running(&mut machine, &listener)
        } else {
            stub.serve_listener(&mut machine, &listener)
        };

        match outcome {
            Ok(SessionOutcome::Detached) => {
                println!(
                    "GDB detached at PC=0x{:08X} (cycles={}). Waiting for next connection...",
                    machine.cpu.pc, machine.cpu.cycles
                );
            }
            Ok(SessionOutcome::Disconnected) => {
                println!(
                    "GDB disconnected at PC=0x{:08X} (cycles={}). Waiting for next connection...",
                    machine.cpu.pc, machine.cpu.cycles
                );
            }
            Ok(SessionOutcome::Killed) => {
                println!("GDB sent kill (k); exiting.");
                break;
            }
            Err(e) => {
                eprintln!("GDB server I/O error: {e}");
                process::exit(1);
            }
        }
    }
}
