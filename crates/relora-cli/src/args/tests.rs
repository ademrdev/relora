//! Argument parsing tests.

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
fn parses_flag_equals_value() {
    let outcome = parse(&argv(&["migrate", "revert", "--steps=3"]));
    assert!(matches!(
        outcome,
        ParseOutcome::Command(Command::Revert { steps: 3, .. })
    ));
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
fn parses_check_defaults_and_flags() {
    let outcome = parse(&argv(&["check", "--manifest", "schema.json"]));
    assert_eq!(
        outcome,
        ParseOutcome::Command(Command::Check {
            args: CheckArgs {
                manifest: PathBuf::from("schema.json"),
                database_url: None,
                schema: "public".to_owned(),
                format: CheckFormat::Text,
            },
        })
    );
    let outcome = parse(&argv(&[
        "check",
        "--manifest=schema.json",
        "--database-url",
        "postgres://x",
        "--schema",
        "tenant_1",
        "--format",
        "json",
    ]));
    match outcome {
        ParseOutcome::Command(Command::Check { args }) => {
            assert_eq!(args.database_url.as_deref(), Some("postgres://x"));
            assert_eq!(args.schema, "tenant_1");
            assert_eq!(args.format, CheckFormat::Json);
        }
        other => panic!("unexpected outcome: {other:?}"),
    }
    assert!(matches!(
        parse(&argv(&["check", "--help"])),
        ParseOutcome::Print(_)
    ));
}

#[test]
fn rejects_bad_check_input() {
    for bad in [
        vec!["check"],
        vec!["check", "schema.json"],
        vec!["check", "--manifest"],
        vec!["check", "--manifest", "s.json", "--format", "yaml"],
        vec!["check", "--manifest", "s.json", "--format"],
        vec!["check", "--manifest", "s.json", "--schema", ""],
        vec!["check", "--manifest", "s.json", "--dir", "m"],
        vec!["check", "--manifest", "s.json", "--nope"],
    ] {
        assert!(
            matches!(parse(&argv(&bad)), ParseOutcome::Error(_)),
            "expected error for {bad:?}"
        );
    }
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
        vec!["migrate", "status", "--steps", "2"],
        vec!["migrate", "new", "x", "--database-url", "postgres://x"],
        vec!["migrate", "run", "--reason", "x"],
    ] {
        assert!(
            matches!(parse(&argv(&bad)), ParseOutcome::Error(_)),
            "expected error for {bad:?}"
        );
    }
}

/// Regression (audit MEDIUM): Debug of every args type
/// redacts the database URL.
#[test]
fn debug_redacts_database_url() {
    let secret = "postgres://user:secretpw@host/db";
    for outcome in [
        parse(&argv(&["migrate", "run", "--database-url", secret])),
        parse(&argv(&[
            "check",
            "--manifest",
            "s.json",
            "--database-url",
            secret,
        ])),
    ] {
        let debug = format!("{outcome:?}");
        assert!(!debug.contains("secretpw"), "{debug}");
        assert!(debug.contains("<redacted>"), "{debug}");
    }
    let args = MigrateArgs {
        database_url: Some(secret.to_owned()),
        ..MigrateArgs::default()
    };
    assert!(!format!("{args:?}").contains("secretpw"));
    let check = CheckArgs {
        manifest: PathBuf::from("s.json"),
        database_url: Some(secret.to_owned()),
        schema: "public".to_owned(),
        format: CheckFormat::Text,
    };
    assert!(!format!("{check:?}").contains("secretpw"));
    // Absence is distinguishable from presence.
    assert!(format!("{:?}", MigrateArgs::default()).contains("<none>"));
}

/// Regression (audit LOW): duplicate flags are errors,
/// in both `--flag value` and `--flag=value` forms.
#[test]
fn duplicate_flags_are_errors() {
    for bad in [
        vec!["migrate", "run", "--dir", "a", "--dir", "b"],
        vec!["migrate", "run", "--dir=a", "--dir", "b"],
        vec![
            "migrate",
            "run",
            "--allow-out-of-order",
            "--allow-out-of-order",
        ],
        vec!["migrate", "revert", "--steps", "1", "--steps", "2"],
        vec!["check", "--manifest", "a.json", "--manifest", "b.json"],
        vec![
            "check",
            "--manifest",
            "a.json",
            "--format",
            "json",
            "--format",
            "text",
        ],
        vec![
            "check",
            "--manifest",
            "a.json",
            "--schema",
            "x",
            "--schema",
            "y",
        ],
    ] {
        match parse(&argv(&bad)) {
            ParseOutcome::Error(message) => {
                assert!(message.contains("more than once"), "{bad:?}: {message}");
            }
            other => panic!("expected duplicate error for {bad:?}, got {other:?}"),
        }
    }
}

/// Regression (audit LOW): `--help`/`-h` works in any
/// position in a subcommand, not only first.
#[test]
fn help_anywhere_in_subcommand() {
    for argv_parts in [
        vec!["migrate", "run", "--help"],
        vec!["migrate", "run", "-h"],
        vec!["migrate", "new", "--help"],
        vec!["migrate", "--help"],
        vec!["check", "--manifest", "s.json", "--help"],
        vec!["check", "--help"],
        vec!["--help"],
    ] {
        assert!(
            matches!(parse(&argv(&argv_parts)), ParseOutcome::Print(_)),
            "{argv_parts:?}"
        );
    }
    // A flag value that happens to be --help is a value.
    assert!(matches!(
        parse(&argv(&["migrate", "repair", "--reason", "--help"])),
        ParseOutcome::Command(Command::Repair { .. })
    ));
}

/// Regression (audit LOW): parse errors never echo argv
/// values — a database URL pasted in the wrong position
/// must not land in error output / CI logs.
#[test]
fn parse_errors_do_not_echo_values() {
    let secret = "postgres://user:secretpw@host/db";
    for bad in [
        vec![secret],
        vec!["migrate", secret],
        vec!["check", secret],
        vec!["check", "--manifest", "s.json", secret],
        vec!["migrate", "run", secret],
        vec!["migrate", "run", "--nope"],
        vec!["check", "--manifest", "s.json", "--nope"],
        // Unknown flag repeated: duplicate error must not
        // echo it either.
        vec!["migrate", "run", "--secretpw", "x", "--secretpw", "y"],
        vec!["check", "--manifest", "s.json", "--format", secret],
        vec!["migrate", "revert", "--steps", secret],
        vec!["migrate", "repair", "--version", secret],
    ] {
        match parse(&argv(&bad)) {
            ParseOutcome::Error(message) => {
                assert!(!message.contains("secretpw"), "{bad:?}: {message}");
                assert!(!message.contains(secret), "{bad:?}: {message}");
            }
            other => panic!("expected error for {bad:?}, got {other:?}"),
        }
    }
    // Known flags may still be named (usability).
    match parse(&argv(&["migrate", "run", "--dir", "a", "--dir", "b"])) {
        ParseOutcome::Error(message) => assert!(message.contains("--dir"), "{message}"),
        other => panic!("expected error, got {other:?}"),
    }
}
