//! `relora migrate` against a SQLite file (no service):
//! run/status/validate/revert through the binary, and `check`
//! rejecting SQLite URLs with a clear Postgres-only message.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(feature = "sqlite")]

use std::path::PathBuf;
use std::process::{Command, Output};

fn run_cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_relora"))
        .args(args)
        .env_remove("DATABASE_URL")
        .env_remove("RUST_LOG")
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn migrate_sqlite_file_round_trip() {
    let dir: PathBuf =
        std::env::temp_dir().join(format!("relora-cli-sqlite-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let migrations = dir.join("migrations");
    std::fs::create_dir_all(&migrations).unwrap();
    std::fs::write(
        migrations.join("20261221000001_create_users.up.sql"),
        "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT NOT NULL);\n",
    )
    .unwrap();
    std::fs::write(
        migrations.join("20261221000001_create_users.down.sql"),
        "DROP TABLE users;\n",
    )
    .unwrap();
    let db_path = dir.join("app.db");
    let url = format!("sqlite:{}", db_path.display());
    let dir_arg = migrations.to_string_lossy().into_owned();

    let out = run_cli(&["migrate", "run", "--dir", &dir_arg, "--database-url", &url]);
    assert!(out.status.success(), "{}", stdout(&out));
    assert!(stdout(&out).contains("applied 20261221000001_create_users"));
    assert!(db_path.exists());

    let out = run_cli(&[
        "migrate",
        "status",
        "--dir",
        &dir_arg,
        "--database-url",
        &url,
    ]);
    assert!(out.status.success());
    assert!(stdout(&out).contains("applied  20261221000001_create_users"));

    let out = run_cli(&[
        "migrate",
        "validate",
        "--dir",
        &dir_arg,
        "--database-url",
        &url,
    ]);
    assert!(out.status.success());
    assert!(stdout(&out).contains("valid: 1 applied, 0 pending"));

    // Bare path (no scheme) also routes to SQLite.
    let bare = db_path.to_string_lossy().into_owned();
    let out = run_cli(&[
        "migrate",
        "revert",
        "--dir",
        &dir_arg,
        "--database-url",
        &bare,
    ]);
    assert!(out.status.success(), "{}", stdout(&out));
    assert!(stdout(&out).contains("reverted 20261221000001_create_users"));

    // check is Postgres-only and says so without echoing the URL.
    let manifest = dir.join("manifest.json");
    let manifest_json = relora_core::SchemaManifest {
        version: 1,
        tables: vec![relora_core::ManifestTable {
            name: "users".to_owned(),
            columns: vec![relora_core::ManifestColumn::new(
                "id",
                relora_core::ColumnType::I64,
            )],
        }],
    }
    .to_json();
    std::fs::write(&manifest, manifest_json).unwrap();
    let manifest_arg = manifest.to_string_lossy().into_owned();
    let out = run_cli(&["check", "--manifest", &manifest_arg, "--database-url", &url]);
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(stderr.contains("Postgres-only"), "{stderr}");
    assert!(!stderr.contains(&url), "URL must not be echoed");

    let _ = std::fs::remove_dir_all(&dir);
}

/// M3 regression: status/validate are read-only — a missing
/// file is an error and is not created (even with
/// `mode=rwc` in the URL), and an existing file is not
/// written or WAL-converted. Routing handles query strings
/// and uppercase schemes/extensions.
#[test]
fn status_validate_read_only_and_routing() {
    let dir: PathBuf =
        std::env::temp_dir().join(format!("relora-cli-sqlite-ro-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let migrations = dir.join("migrations");
    std::fs::create_dir_all(&migrations).unwrap();
    std::fs::write(
        migrations.join("20261221000001_create_users.up.sql"),
        "CREATE TABLE users (id INTEGER PRIMARY KEY);\n",
    )
    .unwrap();
    std::fs::write(
        migrations.join("20261221000001_create_users.down.sql"),
        "DROP TABLE users;\n",
    )
    .unwrap();
    let dir_arg = migrations.to_string_lossy().into_owned();
    let db_path = dir.join("APP.DB");
    let bare = db_path.to_string_lossy().into_owned();

    // Missing file: status and validate fail, create nothing,
    // even when the URL asks for rwc.
    for command in ["status", "validate"] {
        for url in [bare.clone(), format!("{bare}?mode=rwc")] {
            let out = run_cli(&[
                "migrate",
                command,
                "--dir",
                &dir_arg,
                "--database-url",
                &url,
            ]);
            assert!(!out.status.success(), "{command} {url} unexpectedly ok");
            assert!(!db_path.exists(), "{command} created the database file");
        }
    }

    // Audit3 HIGH: an encoded `?mode=rwc` embedded in a
    // `file:` filename must not override the forced
    // read-only mode — status/validate fail and create
    // nothing.
    let embedded = format!("sqlite:file:{}%3Fmode%3Drwc", db_path.display());
    for command in ["status", "validate"] {
        let out = run_cli(&[
            "migrate",
            command,
            "--dir",
            &dir_arg,
            "--database-url",
            &embedded,
        ]);
        assert!(!out.status.success(), "{command} embedded-rwc ok");
        assert!(!db_path.exists(), "{command} created the database file");
    }

    // Uppercase scheme + query routing on run.
    let run_url = format!("SQLITE:{}?mode=rwc", db_path.display());
    let out = run_cli(&[
        "migrate",
        "run",
        "--dir",
        &dir_arg,
        "--database-url",
        &run_url,
    ]);
    assert!(out.status.success(), "{}", stdout(&out));
    assert!(db_path.exists());

    // Status via bare uppercase-extension path with query.
    let status_url = format!("{bare}?mode=ro");
    let out = run_cli(&[
        "migrate",
        "status",
        "--dir",
        &dir_arg,
        "--database-url",
        &status_url,
    ]);
    assert!(out.status.success(), "{}", stdout(&out));
    assert!(stdout(&out).contains("applied"));

    // A zero-byte file is an empty rollback-journal database;
    // status must not write to it or convert it to WAL
    // (WAL would stamp header bytes 18/19 with 2 and grow it).
    let empty_path = dir.join("empty.db");
    std::fs::write(&empty_path, b"").unwrap();
    let empty_url = empty_path.to_string_lossy().into_owned();
    let out = run_cli(&[
        "migrate",
        "status",
        "--dir",
        &dir_arg,
        "--database-url",
        &empty_url,
    ]);
    assert!(out.status.success(), "{}", stdout(&out));
    assert!(stdout(&out).contains("pending"));
    assert_eq!(std::fs::metadata(&empty_path).unwrap().len(), 0);
    assert!(!dir.join("empty.db-wal").exists());

    let _ = std::fs::remove_dir_all(&dir);
}

/// Audit4 medium/low: `?vfs=` is rejected on every
/// command and creates nothing; encoded in-memory
/// spellings are recognized by the read-only commands
/// like the plain form.
#[test]
fn vfs_rejected_and_encoded_memory_recognized() {
    let dir: PathBuf =
        std::env::temp_dir().join(format!("relora-cli-sqlite-vfs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let migrations = dir.join("migrations");
    std::fs::create_dir_all(&migrations).unwrap();
    std::fs::write(
        migrations.join("20261221000001_create_users.up.sql"),
        "CREATE TABLE users (id INTEGER PRIMARY KEY);\n",
    )
    .unwrap();
    std::fs::write(
        migrations.join("20261221000001_create_users.down.sql"),
        "DROP TABLE users;\n",
    )
    .unwrap();
    let dir_arg = migrations.to_string_lossy().into_owned();
    let db_path = dir.join("app.db");
    let bare = db_path.to_string_lossy().into_owned();

    // Audit4 medium: `?vfs=` is rejected on every command
    // (`vfs=unix-none` would disable locking) — including
    // the encoded-key spelling — and creates nothing.
    for command in ["status", "validate", "run"] {
        for url in [
            format!("sqlite:{}?vfs=unix-none", db_path.display()),
            format!("sqlite:{}?%76fs=unix-none&mode=rwc", db_path.display()),
            format!("{bare}?vfs=unix-none"),
        ] {
            let out = run_cli(&[
                "migrate",
                command,
                "--dir",
                &dir_arg,
                "--database-url",
                &url,
            ]);
            assert!(!out.status.success(), "{command} {url} unexpectedly ok");
            assert!(!db_path.exists(), "{command} created the database file");
        }
    }

    // Audit4 low: encoded in-memory spellings are
    // recognized by the read-only commands like the plain
    // form (status succeeds, everything pending).
    for url in [
        "sqlite::memory:",
        "sqlite:%3Amemory%3A",
        "sqlite:file::memory:",
        "sqlite:x?mode=%6Demory",
    ] {
        let out = run_cli(&[
            "migrate",
            "status",
            "--dir",
            &dir_arg,
            "--database-url",
            url,
        ]);
        assert!(out.status.success(), "{url}: {}", stdout(&out));
        assert!(stdout(&out).contains("pending"), "{url}");
    }

    let _ = std::fs::remove_dir_all(&dir);
}
