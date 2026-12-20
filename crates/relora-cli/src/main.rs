//! `relora` command-line interface.
//!
//! Migration commands over the `relora-migrate` library:
//! `migrate new/run/revert/status/validate/repair`.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

mod args;
mod commands;

use std::env;
use std::process::ExitCode;

use args::ParseOutcome;

fn main() -> ExitCode {
    let argv: Vec<String> = env::args().skip(1).collect();
    let command = match args::parse(&argv) {
        ParseOutcome::Command(command) => command,
        ParseOutcome::Print(text) => {
            print!("{text}");
            return ExitCode::SUCCESS;
        }
        ParseOutcome::Error(message) => {
            eprintln!("error: {message}\n\n{}", args::HELP);
            return ExitCode::FAILURE;
        }
    };
    init_tracing();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("error: failed to start async runtime: {error}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(commands::execute(command)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

/// Installs a tracing subscriber honoring `RUST_LOG` (default `info`).
fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,sqlx=warn"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
}
