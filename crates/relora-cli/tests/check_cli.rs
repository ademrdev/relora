//! Phase 4.4 `relora check` binary tests against a real
//! Postgres, gated by `RELORA_TEST_DATABASE_URL` (no-op pass
//! without it): exit codes 0/1/2, JSON stdout, and the
//! database URL never being echoed.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(feature = "postgres")]

use std::path::PathBuf;
use std::process::{Command, Output};

use relora_core::{
    AssertSqlSafe, ColumnFlags, ColumnType, ManifestColumn, ManifestTable, SchemaManifest,
};
use relora_postgres::Database;

fn manifest(extra_column: bool) -> SchemaManifest {
    let mut columns = vec![
        ManifestColumn::new("id", ColumnType::I64)
            .with_flags(ColumnFlags::PRIMARY_KEY | ColumnFlags::GENERATED),
        ManifestColumn::new("email", ColumnType::Text).with_flags(ColumnFlags::UNIQUE),
    ];
    if extra_column {
        columns.push(
            ManifestColumn::new("nickname", ColumnType::Text).with_flags(ColumnFlags::NULLABLE),
        );
    }
    SchemaManifest {
        version: 1,
        tables: vec![ManifestTable {
            name: "users".to_owned(),
            columns,
        }],
    }
}

fn run_check(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_relora"))
        .args(args)
        .env_remove("DATABASE_URL")
        .env_remove("RUST_LOG")
        .output()
        .unwrap()
}

/// Regression (audit MEDIUM): with `RUST_LOG=info`, tracing
/// goes to stderr and stdout stays pure JSON.
fn check_json_stdout_clean_with_info_logs(good: &str, url: &str, schema: &str) {
    let out = Command::new(env!("CARGO_BIN_EXE_relora"))
        .args([
            "check",
            "--manifest",
            good,
            "--database-url",
            url,
            "--schema",
            schema,
            "--format",
            "json",
        ])
        .env_remove("DATABASE_URL")
        .env("RUST_LOG", "info")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    let report: serde_json::Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("stdout not pure JSON ({e}): {stdout}"));
    assert_eq!(report["ok"], true);
}

/// Writes good/drifted/bad manifests to a temp dir,
/// returning `(dir, good, drifted, bad)` paths as strings.
fn write_manifests() -> (PathBuf, String, String, String) {
    let dir: PathBuf =
        std::env::temp_dir().join(format!("relora-cli-check-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (good, drifted, bad) = (
        dir.join("good.json"),
        dir.join("drifted.json"),
        dir.join("bad.json"),
    );
    std::fs::write(&good, manifest(false).to_json()).unwrap();
    std::fs::write(&drifted, manifest(true).to_json()).unwrap();
    std::fs::write(&bad, "{\"version\": 99}").unwrap();
    let good = good.to_string_lossy().into_owned();
    let drifted = drifted.to_string_lossy().into_owned();
    let bad = bad.to_string_lossy().into_owned();
    (dir, good, drifted, bad)
}

#[tokio::test]
async fn check_exit_codes_and_json_output() {
    let Ok(url) = std::env::var("RELORA_TEST_DATABASE_URL") else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    let schema = format!("relora_cli_check_{}", std::process::id());
    for sql in [
        format!("DROP SCHEMA IF EXISTS {schema} CASCADE"),
        format!("CREATE SCHEMA {schema}"),
        format!(
            "CREATE TABLE {schema}.users (\
                 id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, \
                 email TEXT NOT NULL UNIQUE)"
        ),
    ] {
        db.raw_execute(AssertSqlSafe(&sql), vec![]).await.unwrap();
    }

    let (dir, good, drifted, bad) = write_manifests();

    // 0: matching schema, JSON report is clean stdout.
    let out = run_check(&[
        "check",
        "--manifest",
        &good,
        "--database-url",
        &url,
        "--schema",
        &schema,
        "--format",
        "json",
    ]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["ok"], true);
    assert_eq!(report["schema"], schema);
    assert!(!stdout.contains(&url), "database URL echoed: {stdout}");

    check_json_stdout_clean_with_info_logs(&good, &url, &schema);

    // 1: drift (manifest column missing in the database).
    let out = run_check(&[
        "check",
        "--manifest",
        &drifted,
        "--database-url",
        &url,
        "--schema",
        &schema,
    ]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("users.nickname is missing"), "{stdout}");
    assert!(!stdout.contains(&url), "database URL echoed: {stdout}");

    // 2: bad manifest, missing --manifest, unknown schema,
    // unreachable database — and the URL is never echoed.
    for args in [
        vec![
            "check",
            "--manifest",
            bad.as_str(),
            "--database-url",
            url.as_str(),
            "--schema",
            schema.as_str(),
        ],
        vec!["check", "--database-url", url.as_str()],
        vec![
            "check",
            "--manifest",
            good.as_str(),
            "--database-url",
            url.as_str(),
            "--schema",
            "relora_no_such_schema",
        ],
        vec![
            "check",
            "--manifest",
            good.as_str(),
            "--database-url",
            // Malformed (fails fast, unlike an unreachable host
            // which waits out the pool acquire timeout).
            "postgres://postgres:secretpw@[::1/nope",
        ],
    ] {
        let out = run_check(&args);
        assert_eq!(out.status.code(), Some(2), "{args:?} -> {out:?}");
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!combined.contains("secretpw"), "URL echoed: {combined}");
        assert!(!combined.contains(&url), "URL echoed: {combined}");
    }

    let drop = format!("DROP SCHEMA IF EXISTS {schema} CASCADE");
    db.raw_execute(AssertSqlSafe(&drop), vec![]).await.unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Audit LOW/MEDIUM regressions that need no database:
/// duplicate flags and an oversized manifest fail with
/// exit 2, `--help` after a subcommand exits 0.
#[test]
fn cli_argument_regressions_without_database() {
    // Duplicate flag.
    let out = run_check(&["check", "--manifest", "a.json", "--manifest", "b.json"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("more than once"),
        "{out:?}"
    );

    // Help after subcommand/flags.
    for args in [
        vec!["migrate", "run", "--help"],
        vec!["check", "--manifest", "a.json", "--help"],
    ] {
        let out = run_check(&args);
        assert_eq!(out.status.code(), Some(0), "{args:?} -> {out:?}");
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("USAGE"),
            "{out:?}"
        );
    }

    // Oversized manifest: rejected by size before parsing
    // or connecting (no database URL needed).
    let dir: PathBuf =
        std::env::temp_dir().join(format!("relora-cli-oversized-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let big = dir.join("big.json");
    std::fs::write(&big, vec![b' '; relora_core::MAX_MANIFEST_BYTES + 1]).unwrap();
    let big = big.to_string_lossy().into_owned();
    let out = run_check(&["check", "--manifest", &big]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("limit"),
        "{out:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Regression (audit LOW): output to a closed pipe or a
/// full device never panics (exit 101 / "failed printing
/// to stdout"). No database needed: `--help` output.
#[test]
fn broken_pipe_and_full_device_do_not_panic() {
    use std::process::Stdio;

    // Closed pipe: spawn, drop the read end immediately.
    // Help text is small enough to fit the pipe buffer, so
    // the write may still succeed; either way the exit
    // must be graceful (0), never a panic.
    let mut child = Command::new(env!("CARGO_BIN_EXE_relora"))
        .arg("--help")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("panic"),
        "{out:?}"
    );

    // /dev/full: every write fails with ENOSPC; the CLI
    // reports a generic error and exits 1, not 101.
    #[cfg(unix)]
    {
        let full = std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/full")
            .unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_relora"))
            .arg("--help")
            .stdout(full)
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("failed to write output"), "{out:?}");
        assert!(!stderr.contains("panic"), "{out:?}");
    }
}
