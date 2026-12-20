//! `relora` command-line interface.
//!
//! Phase 0 scaffold: handles `--help` and `--version` only. Migration
//! commands (`migrate new/run/revert/status/validate/repair`) arrive in
//! Phase 1.

use std::env;
use std::process::ExitCode;

const HELP: &str = "relora — Relora ORM command-line interface

USAGE:
    relora <COMMAND>

COMMANDS:
    migrate    Manage SQL migrations (Phase 1, not yet implemented)

OPTIONS:
    -h, --help       Print help
    -V, --version    Print version
";

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("-h" | "--help") => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        Some("-V" | "--version") => {
            println!("relora {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("error: unrecognized command '{other}'\n\n{HELP}");
            ExitCode::FAILURE
        }
    }
}
