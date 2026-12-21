//! `SqliteTestDb` tests: isolation modes and the path guard.

use super::*;

#[tokio::test]
async fn in_memory_ddl_truncate_rollback_cleanup() {
    let test_db = SqliteTestDb::builder()
        .setup_with_ddl(&[
            "CREATE TABLE users (id INTEGER PRIMARY KEY AUTOINCREMENT, email TEXT NOT NULL)",
        ])
        .await
        .unwrap();
    assert_eq!(test_db.dialect(), Dialect::Sqlite);
    test_db
        .database()
        .raw_execute(
            AssertSqlSafe("INSERT INTO users (email) VALUES ('a@example.com')"),
            vec![],
        )
        .await
        .unwrap();
    // Rollback isolation discards its insert.
    test_db
        .with_rollback(async |tx| {
            tx.raw_execute(
                AssertSqlSafe("INSERT INTO users (email) VALUES ('b@example.com')"),
                vec![],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();
    let count = test_db
        .database()
        .raw_fetch_scalar_i64(AssertSqlSafe("SELECT COUNT(*) FROM users"), vec![])
        .await
        .unwrap();
    assert_eq!(count, Some(1));
    test_db.truncate(&["users"]).await.unwrap();
    let count = test_db
        .database()
        .raw_fetch_scalar_i64(AssertSqlSafe("SELECT COUNT(*) FROM users"), vec![])
        .await
        .unwrap();
    assert_eq!(count, Some(0));
    assert!(test_db.truncate(&[]).await.is_err());
    assert!(
        test_db
            .truncate(&["users; DROP TABLE users"])
            .await
            .is_err()
    );
    test_db.cleanup().await.unwrap();
}

#[tokio::test]
async fn temp_file_cleanup_deletes_file() {
    let test_db = SqliteTestDb::builder().temp_file().setup().await.unwrap();
    let path = test_db.path().unwrap().to_path_buf();
    assert!(path.exists());
    test_db.cleanup().await.unwrap();
    assert!(!path.exists());
}

#[tokio::test]
async fn path_guard_refuses_unsafe_and_existing() {
    let dir = std::env::temp_dir();
    let unsafe_path = dir.join(format!("relora-prod-{}.db", std::process::id()));
    let err = SqliteTestDb::builder()
        .path(&unsafe_path)
        .setup()
        .await
        .unwrap_err();
    assert!(matches!(err, Error::UnsafeDatabase { .. }), "{err:?}");
    assert!(!unsafe_path.exists());

    let existing = dir.join(format!("relora-test-existing-{}.db", std::process::id()));
    std::fs::write(&existing, b"not a database").unwrap();
    let err = SqliteTestDb::builder()
        .path(&existing)
        .setup()
        .await
        .unwrap_err();
    assert!(matches!(err, Error::UnsafeDatabase { .. }), "{err:?}");
    std::fs::remove_file(&existing).unwrap();

    // A fresh test-named path is accepted and cleaned up.
    let fresh = dir.join(format!("relora-test-fresh-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&fresh);
    let test_db = SqliteTestDb::builder().path(&fresh).setup().await.unwrap();
    assert!(fresh.exists());
    test_db.cleanup().await.unwrap();
    assert!(!fresh.exists());
}

#[tokio::test]
async fn setup_with_migrations() {
    let migrator = Migrator::new(vec![
        relora_migrate::Migration::new(
            20_261_221_000_001,
            "create_users",
            "CREATE TABLE users (id INTEGER PRIMARY KEY);",
            "DROP TABLE users;",
        )
        .unwrap(),
    ])
    .unwrap();
    let test_db = SqliteTestDb::builder()
        .setup_with_migrations(&migrator)
        .await
        .unwrap();
    let status = migrator
        .status_sqlite(test_db.database().pool())
        .await
        .unwrap();
    assert_eq!(status.applied.len(), 1);
    test_db.cleanup().await.unwrap();
}

/// H3 regression: a symlink planted at a guarded path is
/// refused (never opened, never deleted through), and a
/// pre-existing file's contents are untouched.
#[cfg(unix)]
#[tokio::test]
async fn symlink_and_existing_file_refused_untouched() {
    let dir = std::env::temp_dir();
    let target = dir.join(format!("relora-test-target-{}.db", std::process::id()));
    std::fs::write(&target, b"precious").unwrap();
    let link = dir.join(format!("relora-test-link-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(&target, &link).unwrap();
    for builder in [
        SqliteTestDb::builder().path(&link),
        SqliteTestDb::builder().path(&link).allow_unsafe(),
    ] {
        let err = builder.setup().await.unwrap_err();
        assert!(matches!(err, Error::UnsafeDatabase { .. }), "{err:?}");
    }
    assert_eq!(std::fs::read(&target).unwrap(), b"precious");
    assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
    std::fs::remove_file(&link).unwrap();
    std::fs::remove_file(&target).unwrap();
}

/// H3 regression: `?` and non-UTF8 bytes in a guarded path
/// are literal filename characters (no URL interpolation),
/// and failed setup (bad DDL) removes the reserved file.
#[tokio::test]
async fn question_mark_name_and_setup_failure_cleanup() {
    let dir = std::env::temp_dir();
    let path = dir.join(format!(
        "relora-test-what?mode=ro-{}.db",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);
    let test_db = SqliteTestDb::builder().path(&path).setup().await.unwrap();
    assert!(path.exists(), "literal ? file not created: {path:?}");
    test_db.cleanup().await.unwrap();
    assert!(!path.exists());

    // DDL failure: reserved file is cleaned up, not leaked.
    let path = dir.join(format!("relora-test-badddl-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let err = SqliteTestDb::builder()
        .path(&path)
        .setup_with_ddl(&["CREATE TABLE broken ("])
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Core(_)), "{err:?}");
    assert!(!path.exists(), "failed setup leaked {path:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn non_utf8_test_path_rejected_cleanly() {
    use std::os::unix::ffi::OsStrExt as _;
    let mut name = format!("relora-test-nonutf8-{}-", std::process::id()).into_bytes();
    name.extend_from_slice(&[0xff, 0xfe]);
    name.extend_from_slice(b".db");
    let path = std::env::temp_dir().join(std::ffi::OsStr::from_bytes(&name));
    let _ = std::fs::remove_file(&path);
    // The guard reads the stem as bytes (token found), setup
    // reserves the file, then connect rejects the non-UTF8
    // path as InvalidConfig and removes the reservation:
    // no panic, no lossy-named file, no leak.
    let err = SqliteTestDb::builder()
        .path(&path)
        .setup()
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::Core(relora_core::Error::InvalidConfig { .. })),
        "{err:?}"
    );
    assert!(!path.exists(), "failed setup leaked {path:?}");
}

/// H3 regression: cleanup refuses to delete a file swapped
/// in after setup (identity mismatch), leaving it untouched.
#[tokio::test]
async fn cleanup_refuses_swapped_file() {
    let test_db = SqliteTestDb::builder().temp_file().setup().await.unwrap();
    let path = test_db.path().unwrap().to_path_buf();
    // Swap the reserved file for a different one. (The pool
    // still holds the original inode open; removing the name
    // and recreating changes the identity cleanup sees.)
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, b"someone else").unwrap();
    let err = test_db.cleanup().await.unwrap_err();
    assert!(matches!(err, Error::Setup { .. }), "{err:?}");
    assert_eq!(std::fs::read(&path).unwrap(), b"someone else");
    std::fs::remove_file(&path).unwrap();
    for suffix in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

/// Audit2 medium: a regular file planted at the `-wal`
/// path after setup is never deleted by cleanup — not
/// directly, and not through SQLite's last-connection
/// close — and cleanup reports the refusal.
#[tokio::test]
async fn cleanup_never_deletes_planted_wal() {
    let test_db = SqliteTestDb::builder().temp_file().setup().await.unwrap();
    let path = test_db.path().unwrap().to_path_buf();
    test_db
        .database()
        .raw_execute(
            AssertSqlSafe("CREATE TABLE t (id INTEGER); INSERT INTO t VALUES (1)"),
            vec![],
        )
        .await
        .unwrap();
    let wal = std::path::PathBuf::from(format!("{}-wal", path.display()));
    // Swap the real sidecar for a planted regular file.
    let _ = std::fs::remove_file(&wal);
    std::fs::write(&wal, b"precious").unwrap();
    let err = test_db.cleanup().await.unwrap_err();
    assert!(matches!(err, Error::Setup { .. }), "{err:?}");
    assert_eq!(std::fs::read(&wal).unwrap(), b"precious");
    // Refusal deletes nothing: the main file remains too.
    assert!(path.exists());
    std::fs::remove_file(&wal).unwrap();
    std::fs::remove_file(&path).unwrap();
    let _ = std::fs::remove_file(format!("{}-shm", path.display()));
}

/// Audit2 medium: `allow_unsafe` on an existing file still
/// refuses a symlinked sidecar (SQLite would write
/// through it), and a pre-planted sidecar refuses a
/// guarded fresh path without being touched. Audit3
/// medium: `-journal` is a sidecar too, in both checks.
#[cfg(unix)]
#[tokio::test]
async fn sidecar_symlink_refused_even_allow_unsafe() {
    let dir = std::env::temp_dir();
    for suffix in ["-wal", "-shm", "-journal"] {
        let target = dir.join(format!(
            "relora-test-sidecar-target-{}{suffix}",
            std::process::id()
        ));
        std::fs::write(&target, b"precious").unwrap();
        let existing = dir.join(format!(
            "relora-test-existing-sidecar-{}{}.db",
            std::process::id(),
            suffix.trim_start_matches('-')
        ));
        let _ = std::fs::remove_file(&existing);
        // A real (empty) database file setup may open under
        // allow_unsafe, with a symlinked sidecar.
        std::fs::write(&existing, b"").unwrap();
        let link = std::path::PathBuf::from(format!("{}{suffix}", existing.display()));
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let err = SqliteTestDb::builder()
            .path(&existing)
            .allow_unsafe()
            .setup()
            .await
            .unwrap_err();
        assert!(matches!(err, Error::UnsafeDatabase { .. }), "{err:?}");
        assert_eq!(std::fs::read(&target).unwrap(), b"precious");
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        std::fs::remove_file(&link).unwrap();
        std::fs::remove_file(&existing).unwrap();
        std::fs::remove_file(&target).unwrap();
    }
    // Pre-planted regular sidecar beside a fresh guarded
    // path: refused, plant and no main file left behind.
    for suffix in ["-wal", "-shm", "-journal"] {
        let fresh = dir.join(format!(
            "relora-test-planted-{}-{}.db",
            suffix.trim_start_matches('-'),
            std::process::id()
        ));
        let _ = std::fs::remove_file(&fresh);
        let sidecar = std::path::PathBuf::from(format!("{}{suffix}", fresh.display()));
        std::fs::write(&sidecar, b"precious").unwrap();
        let err = SqliteTestDb::builder()
            .path(&fresh)
            .setup()
            .await
            .unwrap_err();
        assert!(matches!(err, Error::UnsafeDatabase { .. }), "{err:?}");
        assert_eq!(std::fs::read(&sidecar).unwrap(), b"precious");
        assert!(!fresh.exists());
        std::fs::remove_file(&sidecar).unwrap();
    }
}

/// Audit2 low: truncate resets the AUTOINCREMENT sequence
/// case-insensitively — `users` truncates `Users`.
#[tokio::test]
async fn truncate_resets_sequence_case_insensitively() {
    let test_db = SqliteTestDb::builder()
        .setup_with_ddl(&["CREATE TABLE Users (id INTEGER PRIMARY KEY AUTOINCREMENT, email TEXT)"])
        .await
        .unwrap();
    for email in ["a@example.com", "b@example.com"] {
        test_db
            .database()
            .raw_execute(
                AssertSqlSafe("INSERT INTO Users (email) VALUES (?)"),
                vec![relora_core::Value::Text(email.to_owned())],
            )
            .await
            .unwrap();
    }
    test_db.truncate(&["users"]).await.unwrap();
    test_db
        .database()
        .raw_execute(
            AssertSqlSafe("INSERT INTO Users (email) VALUES ('c@example.com')"),
            vec![],
        )
        .await
        .unwrap();
    let id = test_db
        .database()
        .raw_fetch_scalar_i64(AssertSqlSafe("SELECT id FROM Users"), vec![])
        .await
        .unwrap();
    assert_eq!(id, Some(1));
    test_db.cleanup().await.unwrap();
}

/// Audit3 medium: a sidecar that was absent at setup
/// beside an existing `allow_unsafe` file gets a captured
/// identity (reserved by setup), so swapping it in after
/// setup is preserved by cleanup — never deleted through
/// SQLite's last-connection close — while an untouched
/// existing file still cleans up normally. A `-journal`
/// planted after setup (SQLite deleted the reserved empty
/// journal on open, so none was captured) is likewise
/// preserved as unknown.
#[tokio::test]
async fn absent_at_setup_sidecar_swapped_preserved() {
    let dir = std::env::temp_dir();
    let remove_all = |path: &std::path::Path| {
        let _ = std::fs::remove_file(path);
        for suffix in ["-wal", "-shm", "-journal"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    };

    // Normal existing-file flow: no sidecars at setup,
    // write, cleanup succeeds, main file and its data
    // stay, sidecars are gone.
    let existing = dir.join(format!(
        "relora-test-absent-normal-{}.db",
        std::process::id()
    ));
    remove_all(&existing);
    std::fs::write(&existing, b"").unwrap();
    let test_db = SqliteTestDb::builder()
        .path(&existing)
        .allow_unsafe()
        .setup()
        .await
        .unwrap();
    test_db
        .database()
        .raw_execute(
            AssertSqlSafe("CREATE TABLE t (id INTEGER); INSERT INTO t VALUES (1)"),
            vec![],
        )
        .await
        .unwrap();
    test_db.cleanup().await.unwrap();
    assert!(existing.exists());
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(
            !std::path::Path::new(&format!("{}{suffix}", existing.display())).exists(),
            "{suffix} left behind"
        );
    }
    remove_all(&existing);

    // `-wal` absent at setup, swapped for a plant after
    // setup: cleanup preserves the plant and refuses.
    let existing = dir.join(format!("relora-test-absent-wal-{}.db", std::process::id()));
    remove_all(&existing);
    std::fs::write(&existing, b"").unwrap();
    let test_db = SqliteTestDb::builder()
        .path(&existing)
        .allow_unsafe()
        .setup()
        .await
        .unwrap();
    test_db
        .database()
        .raw_execute(
            AssertSqlSafe("CREATE TABLE t (id INTEGER); INSERT INTO t VALUES (1)"),
            vec![],
        )
        .await
        .unwrap();
    let wal = std::path::PathBuf::from(format!("{}-wal", existing.display()));
    std::fs::remove_file(&wal).unwrap();
    std::fs::write(&wal, b"precious").unwrap();
    let err = test_db.cleanup().await.unwrap_err();
    assert!(matches!(err, Error::Setup { .. }), "{err:?}");
    assert_eq!(std::fs::read(&wal).unwrap(), b"precious");
    assert!(existing.exists());
    remove_all(&existing);

    // `-journal` planted after setup, beside both an
    // existing file and a created temp file: preserved.
    let existing = dir.join(format!(
        "relora-test-absent-journal-{}.db",
        std::process::id()
    ));
    remove_all(&existing);
    std::fs::write(&existing, b"").unwrap();
    let test_db = SqliteTestDb::builder()
        .path(&existing)
        .allow_unsafe()
        .setup()
        .await
        .unwrap();
    let journal = std::path::PathBuf::from(format!("{}-journal", existing.display()));
    assert!(!journal.exists(), "reserved journal should be gone");
    std::fs::write(&journal, b"precious").unwrap();
    let err = test_db.cleanup().await.unwrap_err();
    assert!(matches!(err, Error::Setup { .. }), "{err:?}");
    assert_eq!(std::fs::read(&journal).unwrap(), b"precious");
    assert!(existing.exists());
    remove_all(&existing);

    let test_db = SqliteTestDb::builder().temp_file().setup().await.unwrap();
    let path = test_db.path().unwrap().to_path_buf();
    let journal = std::path::PathBuf::from(format!("{}-journal", path.display()));
    std::fs::write(&journal, b"precious").unwrap();
    let err = test_db.cleanup().await.unwrap_err();
    assert!(matches!(err, Error::Setup { .. }), "{err:?}");
    assert_eq!(std::fs::read(&journal).unwrap(), b"precious");
    assert!(path.exists());
    remove_all(&path);
}
