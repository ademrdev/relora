//! Hand-rolled argument parsing for the `relora` CLI.
//!
//! Kept dependency-free and unit-tested; the surface is small and
//! stable enough not to need a parser framework.

use std::path::PathBuf;

/// Top-level help text.
pub const HELP: &str = "relora — Relora ORM command-line interface

USAGE:
    relora migrate <COMMAND> [OPTIONS]

COMMANDS:
    new <name>     Create a new paired migration in --dir
    run            Apply pending migrations
    revert         Revert applied migrations (--steps N, default 1)
    status         Show applied and pending migrations
    validate       Validate applied state against migration files
    repair         Repair checksum mismatches (requires --reason)

OPTIONS:
    --dir <path>            Migrations directory (default: ./migrations)
    --database-url <url>    Postgres URL (default: $DATABASE_URL)
    --allow-out-of-order    Allow pending migrations older than applied
    --steps <n>             Revert steps (default: 1)
    --reason <text>         Repair reason (required for repair)
    --version <version>     Repair only this migration version
    -h, --help              Print help
    -V, --version           Print version
";

/// Parsed migrate command with shared options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrateArgs {
    /// Migrations directory.
    pub dir: PathBuf,
    /// Database URL from flag, if given.
    pub database_url: Option<String>,
    /// Allow out-of-order pending migrations.
    pub allow_out_of_order: bool,
}

impl Default for MigrateArgs {
    fn default() -> Self {
        Self {
            dir: PathBuf::from("./migrations"),
            database_url: None,
            allow_out_of_order: false,
        }
    }
}

/// A parsed command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// `migrate new <name>`
    New {
        /// Shared options.
        args: MigrateArgs,
        /// Migration slug name.
        name: String,
    },
    /// `migrate run`
    Run {
        /// Shared options.
        args: MigrateArgs,
    },
    /// `migrate revert [--steps N]`
    Revert {
        /// Shared options.
        args: MigrateArgs,
        /// Number of migrations to revert.
        steps: usize,
    },
    /// `migrate status`
    Status {
        /// Shared options.
        args: MigrateArgs,
    },
    /// `migrate validate`
    Validate {
        /// Shared options.
        args: MigrateArgs,
    },
    /// `migrate repair --reason <text> [--version V]`
    Repair {
        /// Shared options.
        args: MigrateArgs,
        /// Required repair reason.
        reason: String,
        /// Optional single version to repair.
        version: Option<i64>,
    },
}

/// Result of parsing argv.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseOutcome {
    /// Run this command.
    Command(Command),
    /// Print this text and exit successfully (help/version).
    Print(String),
    /// Usage error message.
    Error(String),
}

/// Parses argv (without program name).
pub fn parse(argv: &[String]) -> ParseOutcome {
    match argv.first().map(String::as_str) {
        None | Some("-h" | "--help") => ParseOutcome::Print(HELP.to_owned()),
        Some("-V" | "--version") => {
            ParseOutcome::Print(format!("relora {}\n", env!("CARGO_PKG_VERSION")))
        }
        Some("migrate") => parse_migrate(&argv[1..]),
        Some(other) => ParseOutcome::Error(format!("unrecognized command '{other}'")),
    }
}

fn parse_migrate(rest: &[String]) -> ParseOutcome {
    let Some(sub) = rest.first().map(String::as_str) else {
        return ParseOutcome::Error("missing migrate subcommand".to_owned());
    };
    if matches!(sub, "-h" | "--help") {
        return ParseOutcome::Print(HELP.to_owned());
    }
    let mut args = MigrateArgs::default();
    let mut positional: Vec<String> = Vec::new();
    let mut steps: usize = 1;
    let mut reason: Option<String> = None;
    let mut version: Option<i64> = None;
    let mut iter = rest[1..].iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--dir" => match iter.next() {
                Some(value) => args.dir = PathBuf::from(value),
                None => return ParseOutcome::Error("--dir requires a value".to_owned()),
            },
            "--database-url" => match iter.next() {
                Some(value) => args.database_url = Some(value.clone()),
                None => {
                    return ParseOutcome::Error("--database-url requires a value".to_owned());
                }
            },
            "--allow-out-of-order" => args.allow_out_of_order = true,
            "--steps" => match iter.next().and_then(|v| v.parse::<usize>().ok()) {
                Some(value) if value > 0 => steps = value,
                _ => {
                    return ParseOutcome::Error("--steps requires a positive integer".to_owned());
                }
            },
            "--reason" => match iter.next() {
                Some(value) => reason = Some(value.clone()),
                None => return ParseOutcome::Error("--reason requires a value".to_owned()),
            },
            "--version" => match iter.next().and_then(|v| v.parse::<i64>().ok()) {
                Some(value) => version = Some(value),
                None => {
                    return ParseOutcome::Error("--version requires an integer version".to_owned());
                }
            },
            flag if flag.starts_with('-') => {
                return ParseOutcome::Error(format!("unrecognized option '{flag}'"));
            }
            value => positional.push(value.to_owned()),
        }
    }
    match sub {
        "new" => match positional.as_slice() {
            [name] => ParseOutcome::Command(Command::New {
                args,
                name: name.clone(),
            }),
            _ => ParseOutcome::Error("migrate new requires exactly one <name>".to_owned()),
        },
        "run" | "status" | "validate" if !positional.is_empty() => {
            ParseOutcome::Error(format!("migrate {sub} takes no arguments"))
        }
        "run" => ParseOutcome::Command(Command::Run { args }),
        "status" => ParseOutcome::Command(Command::Status { args }),
        "validate" => ParseOutcome::Command(Command::Validate { args }),
        "revert" if positional.is_empty() => ParseOutcome::Command(Command::Revert { args, steps }),
        "revert" => ParseOutcome::Error("migrate revert takes no arguments".to_owned()),
        "repair" => match reason {
            Some(reason) if positional.is_empty() => ParseOutcome::Command(Command::Repair {
                args,
                reason,
                version,
            }),
            _ => ParseOutcome::Error("migrate repair requires --reason <text>".to_owned()),
        },
        other => ParseOutcome::Error(format!("unrecognized migrate subcommand '{other}'")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parses_new_with_dir() {
        let outcome = parse(&argv(&["migrate", "new", "create_users", "--dir", "db/m"]));
        assert_eq!(
            outcome,
            ParseOutcome::Command(Command::New {
                args: MigrateArgs {
                    dir: PathBuf::from("db/m"),
                    ..MigrateArgs::default()
                },
                name: "create_users".to_owned(),
            })
        );
    }

    #[test]
    fn parses_run_flags() {
        let outcome = parse(&argv(&[
            "migrate",
            "run",
            "--database-url",
            "postgres://x",
            "--allow-out-of-order",
        ]));
        match outcome {
            ParseOutcome::Command(Command::Run { args }) => {
                assert_eq!(args.database_url.as_deref(), Some("postgres://x"));
                assert!(args.allow_out_of_order);
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
    }

    #[test]
    fn repair_requires_reason() {
        assert!(matches!(
            parse(&argv(&["migrate", "repair"])),
            ParseOutcome::Error(_)
        ));
        assert!(matches!(
            parse(&argv(&["migrate", "repair", "--reason", "typo fix"])),
            ParseOutcome::Command(Command::Repair { .. })
        ));
    }

    #[test]
    fn rejects_bad_input() {
        for bad in [
            vec!["bogus"],
            vec!["migrate"],
            vec!["migrate", "bogus"],
            vec!["migrate", "new"],
            vec!["migrate", "run", "extra"],
            vec!["migrate", "revert", "--steps", "0"],
            vec!["migrate", "run", "--nope"],
        ] {
            assert!(
                matches!(parse(&argv(&bad)), ParseOutcome::Error(_)),
                "expected error for {bad:?}"
            );
        }
    }
}
