//! Hand-rolled argument parsing for the `relora` CLI.
//!
//! Kept dependency-free and unit-tested; the surface is small and
//! stable enough not to need a parser framework.

use std::path::PathBuf;

/// Top-level help text.
pub const HELP: &str = "relora — Relora ORM command-line interface

USAGE:
    relora migrate <COMMAND> [OPTIONS]
    relora check --manifest <path> [OPTIONS]

MIGRATE COMMANDS:
    new <name>     Create a new paired migration in --dir
    run            Apply pending migrations
    revert         Revert applied migrations (--steps N, default 1)
    status         Show applied and pending migrations (read-only)
    validate       Validate applied state against migration files (read-only)
    repair         Repair checksum mismatches (requires --reason)

CHECK:
    Compare a schema manifest (JSON built from model metadata,
    e.g. SchemaManifest::builder().model::<User>().build())
    against the live database. Exit codes: 0 no drift,
    1 drift found, 2 the check itself failed.

OPTIONS:
    --dir <path>            Migrations directory (default: ./migrations)
    --database-url <url>    Postgres or SQLite URL (sqlite:app.db;
                            default: $DATABASE_URL). check is
                            Postgres-only
    --allow-out-of-order    Allow pending migrations older than applied
    --steps <n>             Revert steps (default: 1)
    --reason <text>         Repair reason (required for repair)
    --version <version>     Repair only this migration version
    --manifest <path>       Schema manifest JSON (required for check)
    --schema <name>         Postgres schema to check (default: public;
                            search_path is not consulted)
    --format <text|json>    Check report format (default: text)
    -h, --help              Print help
    -V, --version           Print version
";

/// Parsed migrate command with shared options.
///
/// `Debug` is manual: `database_url` may carry credentials
/// and is always redacted (audit MEDIUM).
#[derive(Clone, PartialEq, Eq)]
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

/// Report format for `relora check`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CheckFormat {
    /// Human-readable text (default).
    #[default]
    Text,
    /// Machine-readable JSON.
    Json,
}

/// Parsed `relora check` options. `Debug` redacts
/// `database_url` (see [`MigrateArgs`]).
#[derive(Clone, PartialEq, Eq)]
pub struct CheckArgs {
    /// Schema manifest JSON path.
    pub manifest: PathBuf,
    /// Database URL from flag, if given.
    pub database_url: Option<String>,
    /// Postgres schema to check (default `public`).
    pub schema: String,
    /// Report format.
    pub format: CheckFormat,
}

/// Redacted rendering of an optional database URL for
/// `Debug`: presence only, never the value.
fn redacted_url(url: Option<&String>) -> &'static str {
    if url.is_some() {
        "<redacted>"
    } else {
        "<none>"
    }
}

impl std::fmt::Debug for MigrateArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MigrateArgs")
            .field("dir", &self.dir)
            .field("database_url", &redacted_url(self.database_url.as_ref()))
            .field("allow_out_of_order", &self.allow_out_of_order)
            .finish()
    }
}

impl std::fmt::Debug for CheckArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CheckArgs")
            .field("manifest", &self.manifest)
            .field("database_url", &redacted_url(self.database_url.as_ref()))
            .field("schema", &self.schema)
            .field("format", &self.format)
            .finish()
    }
}

/// A parsed command. `Debug` redacts any embedded
/// `database_url` via the args types' manual impls.
#[derive(Clone, PartialEq, Eq)]
pub enum Command {
    /// `check --manifest <path> [--schema S] [--format F]`
    Check {
        /// Check options.
        args: CheckArgs,
    },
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

impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Check { args } => f.debug_struct("Check").field("args", args).finish(),
            Self::New { args, name } => f
                .debug_struct("New")
                .field("args", args)
                .field("name", name)
                .finish(),
            Self::Run { args } => f.debug_struct("Run").field("args", args).finish(),
            Self::Revert { args, steps } => f
                .debug_struct("Revert")
                .field("args", args)
                .field("steps", steps)
                .finish(),
            Self::Status { args } => f.debug_struct("Status").field("args", args).finish(),
            Self::Validate { args } => f.debug_struct("Validate").field("args", args).finish(),
            Self::Repair {
                args,
                reason,
                version,
            } => f
                .debug_struct("Repair")
                .field("args", args)
                .field("reason", reason)
                .field("version", version)
                .finish(),
        }
    }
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
        Some("check") => parse_check(&argv[1..]),
        Some(_) => {
            ParseOutcome::Error("unrecognized command (expected 'migrate' or 'check')".to_owned())
        }
    }
}

impl Command {
    /// `true` for `relora check` (its errors exit `2`, other
    /// commands' errors exit `1`).
    pub fn is_check(&self) -> bool {
        matches!(self, Self::Check { .. })
    }
}

/// Expands `--flag=value` into `--flag value`.
fn expand(rest: &[String]) -> Vec<String> {
    rest.iter()
        .flat_map(|arg| match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => {
                vec![flag.to_owned(), value.to_owned()]
            }
            _ => vec![arg.clone()],
        })
        .collect()
}

/// Every recognized `--flag`. Parse errors may name one of
/// these, but never echo arbitrary argv text (audit LOW):
/// a mistyped invocation can put a database URL (with
/// credentials) where a command/flag/positional belongs,
/// and error output lands in CI logs.
const KNOWN_FLAGS: &[&str] = &[
    "--allow-out-of-order",
    "--database-url",
    "--dir",
    "--format",
    "--help",
    "--manifest",
    "--reason",
    "--schema",
    "--steps",
    "--version",
];

/// Records a flag occurrence, erroring on duplicates
/// (audit LOW: silently taking the last value hides typos
/// and ambiguous invocations in scripts).
fn note_flag<'a>(seen: &mut Vec<&'a str>, flag: &'a str) -> Option<ParseOutcome> {
    if seen.contains(&flag) {
        return Some(ParseOutcome::Error(if KNOWN_FLAGS.contains(&flag) {
            format!("option '{flag}' given more than once")
        } else {
            "an option was given more than once".to_owned()
        }));
    }
    seen.push(flag);
    None
}

fn parse_check(rest: &[String]) -> ParseOutcome {
    if matches!(rest.first().map(String::as_str), Some("-h" | "--help")) {
        return ParseOutcome::Print(HELP.to_owned());
    }
    let mut manifest: Option<PathBuf> = None;
    let mut database_url: Option<String> = None;
    let mut schema = "public".to_owned();
    let mut format = CheckFormat::Text;
    let expanded = expand(rest);
    let mut seen: Vec<&str> = Vec::new();
    let mut iter = expanded.iter();
    while let Some(arg) = iter.next() {
        if arg.starts_with("--")
            && let Some(error) = note_flag(&mut seen, arg.as_str())
        {
            return error;
        }
        match arg.as_str() {
            "-h" | "--help" => return ParseOutcome::Print(HELP.to_owned()),
            "--manifest" => match iter.next() {
                Some(value) => manifest = Some(PathBuf::from(value)),
                None => return ParseOutcome::Error("--manifest requires a value".to_owned()),
            },
            "--database-url" => match iter.next() {
                Some(value) => database_url = Some(value.clone()),
                None => {
                    return ParseOutcome::Error("--database-url requires a value".to_owned());
                }
            },
            "--schema" => match iter.next() {
                Some(value) if !value.is_empty() => schema.clone_from(value),
                _ => return ParseOutcome::Error("--schema requires a non-empty value".to_owned()),
            },
            "--format" => match iter.next().map(String::as_str) {
                Some("text") => format = CheckFormat::Text,
                Some("json") => format = CheckFormat::Json,
                _ => return ParseOutcome::Error("--format requires text or json".to_owned()),
            },
            flag if flag.starts_with('-') => {
                return ParseOutcome::Error("unrecognized option".to_owned());
            }
            _value => {
                return ParseOutcome::Error(
                    "check takes no arguments; pass the manifest with --manifest".to_owned(),
                );
            }
        }
    }
    match manifest {
        Some(manifest) => ParseOutcome::Command(Command::Check {
            args: CheckArgs {
                manifest,
                database_url,
                schema,
                format,
            },
        }),
        None => ParseOutcome::Error(
            "check requires --manifest <path> (schema manifest JSON built \
             from model metadata)"
                .to_owned(),
        ),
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
    let expanded = expand(&rest[1..]);
    let mut seen: Vec<&str> = Vec::new();
    let mut iter = expanded.iter();
    while let Some(arg) = iter.next() {
        if arg.starts_with("--")
            && arg != "--help"
            && let Some(error) = note_flag(&mut seen, arg.as_str())
        {
            return error;
        }
        match arg.as_str() {
            "-h" | "--help" => return ParseOutcome::Print(HELP.to_owned()),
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
                return ParseOutcome::Error("unrecognized option".to_owned());
            }
            value => positional.push(value.to_owned()),
        }
    }
    if let Some(error) = validate_flags(sub, &seen) {
        return ParseOutcome::Error(error);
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
        _ => ParseOutcome::Error(
            "unrecognized migrate subcommand (expected new, run, revert, \
             status, validate, or repair)"
                .to_owned(),
        ),
    }
}

/// Rejects flags that do not apply to the subcommand.
fn validate_flags(sub: &str, seen: &[&str]) -> Option<String> {
    let allowed: &[&str] = match sub {
        "new" => &["--dir"],
        "run" | "revert" | "validate" => {
            &["--dir", "--database-url", "--allow-out-of-order", "--steps"]
        }
        "status" => &["--dir", "--database-url"],
        "repair" => &["--dir", "--database-url", "--reason", "--version"],
        _ => &[],
    };
    // `flag` reached here only by being a recognized flag
    // (unknown options error earlier) and `sub` is not
    // echoed: it is arbitrary argv text.
    seen.iter()
        .find(|flag| !allowed.contains(flag) || (**flag == "--steps" && sub != "revert"))
        .map(|flag| {
            if KNOWN_FLAGS.contains(flag) {
                format!("option '{flag}' does not apply to this migrate subcommand")
            } else {
                "an option does not apply to this migrate subcommand".to_owned()
            }
        })
}

#[cfg(test)]
mod tests;
