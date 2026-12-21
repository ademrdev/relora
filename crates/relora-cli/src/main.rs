//! `relora` command-line interface.
//!
//! Migration commands over the `relora-migrate` library
//! (`migrate new/run/revert/status/validate/repair`) and
//! schema-drift checking (`check --manifest <path>`; exit
//! `0` ok, `1` drift, `2` check failed).

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

mod args;
mod commands;
mod output;

use std::env;
use std::process::ExitCode;

use args::ParseOutcome;

fn main() -> ExitCode {
    let argv: Vec<String> = env::args().skip(1).collect();
    let check_invoked = argv.first().is_some_and(|arg| arg == "check");
    let command = match args::parse(&argv) {
        ParseOutcome::Command(command) => command,
        ParseOutcome::Print(text) => {
            // Broken pipe (`relora --help | head`) exits
            // successfully, never panics (see `output`).
            return match output::out_text(&text) {
                Ok(()) => ExitCode::SUCCESS,
                Err(message) => {
                    output::err_line(&format!("error: {message}"));
                    ExitCode::from(error_exit_code(check_invoked))
                }
            };
        }
        ParseOutcome::Error(message) => {
            output::err_text(&format!("error: {message}\n\n{}", args::HELP));
            return ExitCode::from(error_exit_code(check_invoked));
        }
    };
    let is_check = command.is_check();
    init_tracing(is_check);
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            output::err_line(&format!("error: failed to start async runtime: {error}"));
            return ExitCode::from(error_exit_code(is_check));
        }
    };
    match runtime.block_on(commands::execute(command)) {
        Ok(code) => ExitCode::from(code),
        Err(message) => {
            output::err_line(&format!("error: {message}"));
            ExitCode::from(error_exit_code(is_check))
        }
    }
}

/// Exit code when a command fails to run: `2` for `check`
/// (where `1` means drift was found), `1` for migrate.
const fn error_exit_code(is_check: bool) -> u8 {
    if is_check { 2 } else { 1 }
}

/// Installs a tracing subscriber honoring `RUST_LOG`,
/// writing to **stderr** (audit MEDIUM): stdout belongs to
/// command output — reports, applied-migration lists, and
/// especially `check --format json` — and must stay
/// machine-readable even when `RUST_LOG` enables info logs.
/// The default level is `info` for migrate; for `check` it
/// is `warn`.
fn init_tracing(is_check: bool) {
    let default = if is_check {
        "warn,sqlx=warn"
    } else {
        "info,sqlx=warn"
    };
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_errors_exit_2_migrate_errors_exit_1() {
        assert_eq!(error_exit_code(true), 2);
        assert_eq!(error_exit_code(false), 1);
    }
}
