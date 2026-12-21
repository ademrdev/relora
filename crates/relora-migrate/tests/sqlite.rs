//! SQLite migrations: run/revert/status/validate/repair on
//! in-memory databases (no service), strict validation,
//! no-transaction dirty state, irreversible, lock timeout.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(feature = "sqlite")]

use std::time::Duration;

use relora_migrate::{Error, Migration, Migrator, MigratorOptions};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{AssertSqlSafe, SqlitePool};

async fn pool() -> SqlitePool {
    // Unique temp file per test: shared-cache in-memory would
    // need a named database to be one database across pooled
    // connections, and lock contention needs a real file lock.
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "relora-migrate-sqlite-{}-{n}.db",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);
    SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(true),
        )
        .await
        .unwrap()
}

/// Serializes the tests that set/assert the process-global
/// `temp_store_directory`: it is not per-connection, so one
/// test setting it while another asserts it cleared (or
/// vice versa) races regardless of separate databases.
static TEMP_STORE_DIRECTORY_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn migration(version: i64, name: &str, up: &str, down: &str) -> Migration {
    Migration::new(version, name, up, down).unwrap()
}

fn two_migrations() -> Vec<Migration> {
    vec![
        migration(
            20_261_221_000_001,
            "create_users",
            "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT NOT NULL);",
            "DROP TABLE users;",
        ),
        migration(
            20_261_221_000_002,
            "add_posts",
            "CREATE TABLE posts (id INTEGER PRIMARY KEY, \
             author_id INTEGER NOT NULL REFERENCES users(id)); \
             CREATE INDEX posts_author ON posts(author_id);",
            "DROP TABLE posts;",
        ),
    ]
}

async fn table_exists(pool: &SqlitePool, name: &str) -> bool {
    let found: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?")
            .bind(name)
            .fetch_optional(pool)
            .await
            .unwrap();
    found.is_some()
}

#[tokio::test]
async fn run_status_validate_revert_round_trip() {
    let pool = pool().await;
    let migrator = Migrator::new(two_migrations()).unwrap();

    // Status on an empty database creates nothing.
    let status = migrator.status_sqlite(&pool).await.unwrap();
    assert_eq!(status.applied.len(), 0);
    assert_eq!(status.pending.len(), 2);
    assert!(!table_exists(&pool, "_relora_migrations").await);

    let report = migrator.run_sqlite(&pool).await.unwrap();
    assert_eq!(report.applied.len(), 2);
    assert!(report.applied.iter().all(|record| record.success));
    assert!(report.applied[0].applied_at.ends_with('Z'));
    assert!(table_exists(&pool, "users").await);
    assert!(table_exists(&pool, "posts").await);

    // Idempotent re-run.
    let again = migrator.run_sqlite(&pool).await.unwrap();
    assert_eq!(again.applied.len(), 0);
    let validation = migrator.validate_sqlite(&pool).await.unwrap();
    assert!(validation.is_valid());

    let reverted = migrator.revert_sqlite(&pool, 1).await.unwrap();
    assert_eq!(reverted.reverted.len(), 1);
    assert!(!table_exists(&pool, "posts").await);
    assert!(table_exists(&pool, "users").await);
    let reverted = migrator.revert_sqlite(&pool, 5).await.unwrap();
    assert_eq!(reverted.reverted.len(), 1);
    assert_eq!(reverted.requested, 5);
    assert!(!table_exists(&pool, "users").await);
}

#[tokio::test]
async fn failed_migration_rolls_back_earlier_stay_applied() {
    let pool = pool().await;
    let mut migrations = two_migrations();
    migrations.push(migration(
        20_261_221_000_003,
        "broken",
        "CREATE TABLE extra (id INTEGER); INSERT INTO missing VALUES (1);",
        "DROP TABLE extra;",
    ));
    let migrator = Migrator::new(migrations).unwrap();
    let err = migrator.run_sqlite(&pool).await.unwrap_err();
    assert!(matches!(err, Error::Database { .. }), "{err:?}");
    // DDL of the failed migration rolled back with its savepoint.
    assert!(!table_exists(&pool, "extra").await);
    let status = migrator.status_sqlite(&pool).await.unwrap();
    assert_eq!(status.applied.len(), 2);
    assert_eq!(status.pending.len(), 1);
}

#[tokio::test]
async fn checksum_mismatch_blocks_and_repair_fixes() {
    let pool = pool().await;
    Migrator::new(two_migrations())
        .unwrap()
        .run_sqlite(&pool)
        .await
        .unwrap();
    let mut edited = two_migrations();
    edited[0].up_sql = "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT);".to_owned();
    let migrator = Migrator::new(edited).unwrap();
    let err = migrator.run_sqlite(&pool).await.unwrap_err();
    assert!(matches!(err, Error::ChecksumMismatch { .. }), "{err:?}");
    let validation = migrator.validate_sqlite(&pool).await.unwrap();
    assert!(!validation.is_valid());

    assert!(matches!(
        migrator.repair_sqlite(&pool, None, " ").await.unwrap_err(),
        Error::RepairReasonRequired
    ));
    let outcomes = migrator
        .repair_sqlite(&pool, None, "comment-only edit")
        .await
        .unwrap();
    assert_eq!(outcomes.len(), 1);
    assert!(migrator.validate_sqlite(&pool).await.unwrap().is_valid());
    assert!(matches!(
        migrator
            .repair_sqlite(&pool, Some(20_261_221_999_999), "nope")
            .await
            .unwrap_err(),
        Error::RepairUnknownVersion { .. }
    ));
}

#[tokio::test]
async fn no_transaction_dirty_state_and_repair() {
    let pool = pool().await;
    let failing = vec![migration(
        20_261_221_000_001,
        "vacuumish",
        "-- relora:no-transaction\nCREATE TABLE t (id INTEGER); \
         INSERT INTO missing VALUES (1);",
        "DROP TABLE t;",
    )];
    let migrator = Migrator::new(failing).unwrap();
    assert!(migrator.run_sqlite(&pool).await.is_err());
    // Partial work persisted outside a transaction; dirty row
    // blocks the next run.
    assert!(table_exists(&pool, "t").await);
    let err = migrator.run_sqlite(&pool).await.unwrap_err();
    assert!(matches!(err, Error::DirtyState { .. }), "{err:?}");
    let outcomes = migrator
        .repair_sqlite(&pool, None, "finished manually")
        .await
        .unwrap();
    assert_eq!(outcomes.len(), 1);
    assert!(outcomes[0].was_dirty);
    assert!(migrator.validate_sqlite(&pool).await.unwrap().is_valid());
}

#[tokio::test]
async fn irreversible_and_out_of_order() {
    let pool = pool().await;
    let migrations = vec![migration(
        20_261_221_000_002,
        "second",
        "CREATE TABLE b (id INTEGER);",
        "-- relora:irreversible data loss",
    )];
    let migrator = Migrator::new(migrations).unwrap();
    migrator.run_sqlite(&pool).await.unwrap();
    let err = migrator.revert_sqlite(&pool, 1).await.unwrap_err();
    assert!(matches!(err, Error::Irreversible { .. }), "{err:?}");

    // Pending older than latest applied is out of order.
    let mut with_older = vec![migration(
        20_261_221_000_001,
        "first",
        "CREATE TABLE a (id INTEGER);",
        "DROP TABLE a;",
    )];
    with_older.extend(migrator.migrations().iter().cloned());
    let migrator = Migrator::new(with_older).unwrap();
    let err = migrator.run_sqlite(&pool).await.unwrap_err();
    assert!(matches!(err, Error::OutOfOrder { .. }), "{err:?}");
    let allowed = migrator.with_options(MigratorOptions {
        allow_out_of_order: true,
        ..MigratorOptions::default()
    });
    assert_eq!(allowed.run_sqlite(&pool).await.unwrap().applied.len(), 1);
}

#[tokio::test]
async fn write_lock_contention_times_out() {
    let pool = pool().await;
    // Hold the write lock on a separate connection.
    let mut holder = pool.acquire().await.unwrap();
    sqlx::raw_sql(AssertSqlSafe("BEGIN IMMEDIATE"))
        .execute(&mut *holder)
        .await
        .unwrap();
    let migrator = Migrator::new(two_migrations())
        .unwrap()
        .with_options(MigratorOptions {
            lock_timeout: Duration::from_millis(150),
            ..MigratorOptions::default()
        });
    let err = migrator.run_sqlite(&pool).await.unwrap_err();
    assert!(
        matches!(err, Error::LockTimeout { timeout_ms: 150 }),
        "{err:?}"
    );
    sqlx::raw_sql(AssertSqlSafe("ROLLBACK"))
        .execute(&mut *holder)
        .await
        .unwrap();
    drop(holder);
    assert_eq!(migrator.run_sqlite(&pool).await.unwrap().applied.len(), 2);
}

/// H5 regression: a table rebuild other tables reference is
/// impossible with FK enforcement on, and works with
/// `sqlite_disable_foreign_keys` (FK off before BEGIN,
/// `foreign_key_check` after). A migration that would leave
/// orphans under the option is rolled back by the check.
#[tokio::test]
async fn foreign_key_rebuild_with_disable_option() {
    let pool = pool().await;
    let base = vec![
        migration(
            20_261_221_000_001,
            "create_parent_child",
            "CREATE TABLE parent (id INTEGER PRIMARY KEY, name TEXT); \
             CREATE TABLE child (id INTEGER PRIMARY KEY, \
             parent_id INTEGER NOT NULL REFERENCES parent(id)); \
             INSERT INTO parent VALUES (1, 'a'); \
             INSERT INTO child VALUES (1, 1);",
            "DROP TABLE child; DROP TABLE parent;",
        ),
        migration(
            20_261_221_000_002,
            "rebuild_parent",
            "CREATE TABLE parent_new (id INTEGER PRIMARY KEY, name TEXT NOT NULL); \
             INSERT INTO parent_new SELECT id, name FROM parent; \
             DROP TABLE parent; \
             ALTER TABLE parent_new RENAME TO parent;",
            "CREATE TABLE parent_old (id INTEGER PRIMARY KEY, name TEXT); \
             INSERT INTO parent_old SELECT id, name FROM parent; \
             DROP TABLE parent; \
             ALTER TABLE parent_old RENAME TO parent;",
        ),
    ];
    // Default (enforcement on): the rebuild DROP violates the
    // child reference and the migration rolls back.
    let migrator = Migrator::new(base.clone()).unwrap();
    assert!(migrator.run_sqlite(&pool).await.is_err());
    assert_eq!(
        migrator.status_sqlite(&pool).await.unwrap().applied.len(),
        1
    );

    // With the option, the same rebuild applies and integrity
    // is verified.
    let migrator = migrator.with_options(MigratorOptions {
        sqlite_disable_foreign_keys: true,
        ..MigratorOptions::default()
    });
    assert_eq!(migrator.run_sqlite(&pool).await.unwrap().applied.len(), 1);
    let violations: Vec<(String, Option<i64>, String, i64)> =
        sqlx::query_as("PRAGMA foreign_key_check")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(violations.len(), 0);
    // Revert of the rebuild works under the option too.
    assert_eq!(
        migrator
            .revert_sqlite(&pool, 1)
            .await
            .unwrap()
            .reverted
            .len(),
        1
    );

    // A migration leaving orphans under the option fails the
    // check and rolls back (not recorded as applied).
    let mut with_orphan = base;
    with_orphan.push(migration(
        20_261_221_000_003,
        "orphan_child",
        "INSERT INTO child VALUES (2, 999);",
        "DELETE FROM child WHERE id = 2;",
    ));
    // Re-apply the rebuild first (it was reverted above).
    let migrator = Migrator::new(with_orphan)
        .unwrap()
        .with_options(MigratorOptions {
            sqlite_disable_foreign_keys: true,
            ..MigratorOptions::default()
        });
    let err = migrator.run_sqlite(&pool).await.unwrap_err();
    assert!(
        matches!(err, Error::ForeignKeyCheckFailed { violations: 1, .. }),
        "{err:?}"
    );
    let status = migrator.status_sqlite(&pool).await.unwrap();
    assert_eq!(status.applied.len(), 2);
    let orphans: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM child WHERE id = 2")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(orphans, 0);
}

/// H5 regression: COMMIT (and friends) inside a migration is
/// rejected before anything executes — no table, no tracking
/// row, no false failure after applying.
#[tokio::test]
async fn transaction_control_rejected_pre_execution() {
    let pool = pool().await;
    let migrations = vec![
        migration(
            20_261_221_000_001,
            "first",
            "CREATE TABLE first_t (id INTEGER);",
            "DROP TABLE first_t;",
        ),
        migration(
            20_261_221_000_002,
            "with_commit",
            "CREATE TABLE second_t (id INTEGER); COMMIT;",
            "DROP TABLE second_t;",
        ),
    ];
    let migrator = Migrator::new(migrations).unwrap();
    let err = migrator.run_sqlite(&pool).await.unwrap_err();
    assert!(
        matches!(
            err,
            Error::TransactionControl {
                statement: "COMMIT",
                ..
            }
        ),
        "{err:?}"
    );
    // Pre-execution rejection: even the first migration did
    // not apply.
    assert!(!table_exists(&pool, "first_t").await);
    assert!(!table_exists(&pool, "second_t").await);
    assert_eq!(
        migrator.status_sqlite(&pool).await.unwrap().applied.len(),
        0
    );

    // VACUUM in a transactional migration is rejected with
    // the same error; in a no-transaction file it runs.
    let vacuum = vec![migration(
        20_261_221_000_001,
        "vacuum",
        "VACUUM;",
        "SELECT 1;",
    )];
    let err = Migrator::new(vacuum)
        .unwrap()
        .run_sqlite(&pool)
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            Error::TransactionControl {
                statement: "VACUUM",
                ..
            }
        ),
        "{err:?}"
    );
    let vacuum = vec![migration(
        20_261_221_000_001,
        "vacuum",
        "-- relora:no-transaction\nVACUUM;",
        "-- relora:no-transaction\nSELECT 1;",
    )];
    Migrator::new(vacuum)
        .unwrap()
        .run_sqlite(&pool)
        .await
        .unwrap();
}

/// H5/M5: an unbounded `lock_timeout` is an options error
/// before connecting, not a hang.
#[tokio::test]
async fn lock_timeout_bound_validated() {
    let pool = pool().await;
    let migrator = Migrator::new(two_migrations())
        .unwrap()
        .with_options(MigratorOptions {
            lock_timeout: Duration::MAX,
            ..MigratorOptions::default()
        });
    let err = migrator.run_sqlite(&pool).await.unwrap_err();
    assert!(matches!(err, Error::InvalidOptions { .. }), "{err:?}");
    assert!(!table_exists(&pool, "users").await);
}

/// H5: a no-transaction migration whose dirty record cannot
/// be written fails with `DirtyRecordFailed` and does not
/// execute at all.
#[tokio::test]
async fn no_transaction_dirty_record_failure() {
    let pool = pool().await;
    // Pre-create the tracking table with a trigger that
    // aborts dirty-record inserts.
    sqlx::raw_sql(AssertSqlSafe(
        "CREATE TABLE _relora_migrations (\
         version INTEGER PRIMARY KEY, name TEXT NOT NULL, \
         checksum TEXT NOT NULL, \
         applied_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')), \
         execution_ms INTEGER, \
         success INTEGER NOT NULL DEFAULT 1 CHECK (success IN (0,1)), \
         repair_note TEXT, repaired_at TEXT); \
         CREATE TRIGGER block_dirty BEFORE INSERT ON _relora_migrations \
         WHEN NEW.success = 0 \
         BEGIN SELECT RAISE(ABORT, 'no dirty records'); END;",
    ))
    .execute(&pool)
    .await
    .unwrap();
    let migrations = vec![migration(
        20_261_221_000_001,
        "vacuumish",
        "-- relora:no-transaction\nCREATE TABLE t (id INTEGER);",
        "DROP TABLE t;",
    )];
    let err = Migrator::new(migrations)
        .unwrap()
        .run_sqlite(&pool)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::DirtyRecordFailed { .. }), "{err:?}");
    assert!(!table_exists(&pool, "t").await);
}

/// Audit2 medium: session-pragma assignments in a migration
/// are rejected before anything executes (including the
/// quoted/schema-qualified spellings and the nested-comment
/// COMMIT probe from audit2 H1); read-only pragmas and
/// `user_version` stay allowed.
#[tokio::test]
async fn session_pragma_rejected_pre_execution() {
    let pool = pool().await;
    for (up, pragma) in [
        (
            "CREATE TABLE first_t (id INTEGER); PRAGMA foreign_keys = OFF;",
            "foreign_keys",
        ),
        (
            "CREATE TABLE first_t (id INTEGER); PRAGMA \"ignore_check_constraints\" = ON;",
            "ignore_check_constraints",
        ),
        (
            "-- relora:no-transaction\nPRAGMA main.busy_timeout = 0; CREATE TABLE first_t (id INTEGER);",
            "busy_timeout",
        ),
        // Audit4 medium: the completed session set.
        (
            "CREATE TABLE first_t (id INTEGER); PRAGMA read_uncommitted = ON;",
            "read_uncommitted",
        ),
        (
            "CREATE TABLE first_t (id INTEGER); PRAGMA secure_delete = OFF;",
            "secure_delete",
        ),
        (
            "CREATE TABLE first_t (id INTEGER); PRAGMA cache_spill = OFF;",
            "cache_spill",
        ),
        (
            "CREATE TABLE first_t (id INTEGER); PRAGMA max_page_count = 10;",
            "max_page_count",
        ),
        (
            "CREATE TABLE first_t (id INTEGER); PRAGMA threads = 4;",
            "threads",
        ),
        (
            "CREATE TABLE first_t (id INTEGER); PRAGMA soft_heap_limit = 1000000;",
            "soft_heap_limit",
        ),
        (
            "CREATE TABLE first_t (id INTEGER); PRAGMA legacy_file_format = ON;",
            "legacy_file_format",
        ),
    ] {
        let migrations = vec![migration(
            20_261_221_000_001,
            "poison",
            up,
            "DROP TABLE first_t;",
        )];
        let err = Migrator::new(migrations)
            .unwrap()
            .run_sqlite(&pool)
            .await
            .unwrap_err();
        assert!(
            matches!(err, Error::SessionPragma { pragma: found, .. } if found == pragma),
            "{up}: {err:?}"
        );
        assert!(!table_exists(&pool, "first_t").await, "{up}");
    }
    // H1 probe at the runner level: SQLite block comments
    // do not nest, so this COMMIT is executable.
    let migrations = vec![migration(
        20_261_221_000_001,
        "nested_comment",
        "CREATE TABLE first_t (id INTEGER); /* /* */ COMMIT; -- */",
        "DROP TABLE first_t;",
    )];
    let err = Migrator::new(migrations)
        .unwrap()
        .run_sqlite(&pool)
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            Error::TransactionControl {
                statement: "COMMIT",
                ..
            }
        ),
        "{err:?}"
    );
    assert!(!table_exists(&pool, "first_t").await);
    // Allowed pragmas run fine.
    let migrations = vec![migration(
        20_261_221_000_001,
        "allowed_pragmas",
        "PRAGMA foreign_keys; PRAGMA user_version = 3; CREATE TABLE first_t (id INTEGER);",
        "DROP TABLE first_t;",
    )];
    Migrator::new(migrations)
        .unwrap()
        .run_sqlite(&pool)
        .await
        .unwrap();
    assert!(table_exists(&pool, "first_t").await);
}

/// Audit5: the bundled-list audit additions to the
/// session-pragma rejection set, each rejected before
/// anything executes.
#[tokio::test]
async fn session_pragma_audit5_rejected_pre_execution() {
    let pool = pool().await;
    for (up, pragma) in [
        // Audit5: `checkpoint_fullfsync` is session state
        // too (audit3's `checkpoint_fullsync` spelling
        // named no real pragma and was silently ignored),
        // as are the rest of the bundled-list audit.
        (
            "CREATE TABLE first_t (id INTEGER); PRAGMA checkpoint_fullfsync = ON;",
            "checkpoint_fullfsync",
        ),
        (
            "CREATE TABLE first_t (id INTEGER); PRAGMA fullfsync = ON;",
            "fullfsync",
        ),
        (
            "CREATE TABLE first_t (id INTEGER); PRAGMA empty_result_callbacks = ON;",
            "empty_result_callbacks",
        ),
        (
            "CREATE TABLE first_t (id INTEGER); PRAGMA default_cache_size = 123;",
            "default_cache_size",
        ),
        // `hard_heap_limit` can only be lowered via the
        // pragma and no reset can undo it; rejection is
        // the only defense.
        (
            "CREATE TABLE first_t (id INTEGER); PRAGMA hard_heap_limit = 1000000;",
            "hard_heap_limit",
        ),
        (
            "CREATE TABLE first_t (id INTEGER); PRAGMA auto_vacuum = FULL;",
            "auto_vacuum",
        ),
        (
            "CREATE TABLE first_t (id INTEGER); PRAGMA page_size = 8192;",
            "page_size",
        ),
        (
            "CREATE TABLE first_t (id INTEGER); PRAGMA encoding = 'UTF-16le';",
            "encoding",
        ),
        (
            "CREATE TABLE first_t (id INTEGER); PRAGMA temp_store_directory = '.';",
            "temp_store_directory",
        ),
        (
            "CREATE TABLE first_t (id INTEGER); PRAGMA schema_version = 99;",
            "schema_version",
        ),
    ] {
        let migrations = vec![migration(
            20_261_221_000_001,
            "poison",
            up,
            "DROP TABLE first_t;",
        )];
        let err = Migrator::new(migrations)
            .unwrap()
            .run_sqlite(&pool)
            .await
            .unwrap_err();
        assert!(
            matches!(err, Error::SessionPragma { pragma: found, .. } if found == pragma),
            "{up}: {err:?}"
        );
        assert!(!table_exists(&pool, "first_t").await, "{up}");
    }
}

/// Audit6 M1: `EXPLAIN [QUERY PLAN] PRAGMA ...` and a
/// BOM before `PRAGMA` bypassed the session-pragma scan,
/// but SQLite applies a pragma assignment while preparing
/// an `EXPLAIN` and skips a BOM before a statement — both
/// forms execute. Each is rejected before anything runs,
/// including `hard_heap_limit` (process-global, only
/// lowerable, no reset can undo it).
#[tokio::test]
async fn session_pragma_audit6_explain_and_bom_rejected_pre_execution() {
    let pool = pool().await;
    for (up, pragma) in [
        (
            "CREATE TABLE first_t (id INTEGER); EXPLAIN PRAGMA foreign_keys = OFF;",
            "foreign_keys",
        ),
        (
            "CREATE TABLE first_t (id INTEGER); \
             EXPLAIN QUERY PLAN PRAGMA main.query_only = ON;",
            "query_only",
        ),
        (
            "EXPLAIN PRAGMA hard_heap_limit = 1000000; CREATE TABLE first_t (id INTEGER);",
            "hard_heap_limit",
        ),
        (
            "CREATE TABLE first_t (id INTEGER); \
             EXPLAIN QUERY PLAN PRAGMA hard_heap_limit = 1000000;",
            "hard_heap_limit",
        ),
        (
            "\u{feff}PRAGMA hard_heap_limit = 1000000; CREATE TABLE first_t (id INTEGER);",
            "hard_heap_limit",
        ),
        (
            "CREATE TABLE first_t (id INTEGER); \u{feff}PRAGMA foreign_keys = OFF;",
            "foreign_keys",
        ),
        (
            "\u{feff}EXPLAIN QUERY PLAN PRAGMA hard_heap_limit = 1000000; \
             CREATE TABLE first_t (id INTEGER);",
            "hard_heap_limit",
        ),
        // `activate_extensions` is unknown to the bundled
        // SQLite (a no-op there), so only the scan can
        // reject it — the table must still not appear.
        (
            "CREATE TABLE first_t (id INTEGER); \
             EXPLAIN PRAGMA activate_extensions = ON;",
            "activate_extensions",
        ),
    ] {
        let migrations = vec![migration(
            20_261_221_000_001,
            "poison",
            up,
            "DROP TABLE first_t;",
        )];
        let err = Migrator::new(migrations)
            .unwrap()
            .run_sqlite(&pool)
            .await
            .unwrap_err();
        assert!(
            matches!(err, Error::SessionPragma { pragma: found, .. } if found == pragma),
            "{up}: {err:?}"
        );
        assert!(!table_exists(&pool, "first_t").await, "{up}");
    }
    // Allowed forms still run: EXPLAIN of a pragma read /
    // persistent header pragma, and a BOM-prefixed file.
    let pool = self::pool().await;
    let migrations = vec![migration(
        20_261_221_000_001,
        "allowed_explain_bom",
        "\u{feff}EXPLAIN PRAGMA foreign_keys; \
         EXPLAIN QUERY PLAN PRAGMA user_version = 3; \
         CREATE TABLE first_t (id INTEGER);",
        "DROP TABLE first_t;",
    )];
    Migrator::new(migrations)
        .unwrap()
        .run_sqlite(&pool)
        .await
        .unwrap();
    assert!(table_exists(&pool, "first_t").await);
}

/// Audit7 M1: a single-quoted pragma name/schema
/// (`PRAGMA 'foreign_keys' = OFF`, `PRAGMA
/// main.'foreign_keys' = OFF`) bypassed the session-pragma
/// scan because string literals were blanked, but SQLite
/// executes those spellings — including under `EXPLAIN`.
/// Each is rejected before anything runs; single-quoted
/// reads, `user_version`, and a literal holding pragma
/// text stay allowed.
#[tokio::test]
async fn session_pragma_audit7_single_quoted_rejected_pre_execution() {
    let pool = pool().await;
    for (up, pragma) in [
        (
            "CREATE TABLE first_t (id INTEGER); PRAGMA 'foreign_keys' = OFF;",
            "foreign_keys",
        ),
        (
            "CREATE TABLE first_t (id INTEGER); PRAGMA main.'query_only' = ON;",
            "query_only",
        ),
        (
            "CREATE TABLE first_t (id INTEGER); PRAGMA 'main'.busy_timeout = 0;",
            "busy_timeout",
        ),
        (
            "CREATE TABLE first_t (id INTEGER); PRAGMA 'main'.'writable_schema'(ON);",
            "writable_schema",
        ),
        (
            "CREATE TABLE first_t (id INTEGER); \
             EXPLAIN PRAGMA 'ignore_check_constraints' = ON;",
            "ignore_check_constraints",
        ),
        // `hard_heap_limit` is process-global and only
        // lowerable, so no reset can undo this bypass.
        (
            "EXPLAIN QUERY PLAN PRAGMA main.'hard_heap_limit' = 1000000; \
             CREATE TABLE first_t (id INTEGER);",
            "hard_heap_limit",
        ),
    ] {
        let migrations = vec![migration(
            20_261_221_000_001,
            "poison",
            up,
            "DROP TABLE first_t;",
        )];
        let err = Migrator::new(migrations)
            .unwrap()
            .run_sqlite(&pool)
            .await
            .unwrap_err();
        assert!(
            matches!(err, Error::SessionPragma { pragma: found, .. } if found == pragma),
            "{up}: {err:?}"
        );
        assert!(!table_exists(&pool, "first_t").await, "{up}");
    }
    // Allowed forms still run: single-quoted reads and
    // `user_version`, and pragma text inside a literal.
    let pool = self::pool().await;
    let migrations = vec![migration(
        20_261_221_000_001,
        "allowed_single_quoted",
        "PRAGMA 'foreign_keys'; PRAGMA main.'foreign_keys'; \
         PRAGMA 'user_version' = 3; \
         CREATE TABLE first_t (id INTEGER, note TEXT); \
         INSERT INTO first_t VALUES (1, 'PRAGMA foreign_keys = OFF'); \
         INSERT INTO first_t VALUES (2, 'x; PRAGMA hard_heap_limit = 1');",
        "DROP TABLE first_t;",
    )];
    Migrator::new(migrations)
        .unwrap()
        .run_sqlite(&pool)
        .await
        .unwrap();
    assert!(table_exists(&pool, "first_t").await);
}

/// Audit2 medium: session state a `no-transaction`
/// migration leaves behind (attachment, temp table) is
/// reset before the next migration, and a pooled
/// connection poisoned before the run is reset on entry.
#[tokio::test]
async fn session_state_reset_between_migrations() {
    let pool = pool().await;
    let migrations = vec![
        migration(
            20_261_221_000_001,
            "attach_and_temp",
            "-- relora:no-transaction\nATTACH DATABASE ':memory:' AS aux; \
             CREATE TEMP TABLE shadow (id INTEGER); \
             CREATE TABLE main_t (id INTEGER);",
            "DROP TABLE main_t;",
        ),
        // Fails if `aux` is still attached (duplicate name
        // is not the issue — the temp `shadow` would shadow
        // the main table creation target check below) or if
        // the temp table survived: `shadow` must be created
        // in main, and `aux` must be gone.
        migration(
            20_261_221_000_002,
            "clean_slate",
            "CREATE TABLE shadow (id INTEGER); \
             INSERT INTO shadow VALUES (1);",
            "DROP TABLE shadow;",
        ),
    ];
    let migrator = Migrator::new(migrations).unwrap();
    assert_eq!(migrator.run_sqlite(&pool).await.unwrap().applied.len(), 2);
    assert!(table_exists(&pool, "shadow").await);

    poisoned_pool_reset_on_entry().await;
}

/// Entry-reset half of
/// [`session_state_reset_between_migrations`]: a pooled
/// connection poisoned before the run is reset to the
/// baseline (actual values asserted) on entry.
async fn poisoned_pool_reset_on_entry() {
    let _guard = TEMP_STORE_DIRECTORY_LOCK.lock().await;
    // Poison the (single) pooled connection, then run:
    // entry reset must clear query_only before BEGIN.
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(std::env::temp_dir().join(format!(
                    "relora-migrate-sqlite-poison-{}.db",
                    std::process::id()
                )))
                .create_if_missing(true),
        )
        .await
        .unwrap();
    // `query_only` goes last: `default_cache_size` is a
    // header-cookie write and would fail under it.
    sqlx::raw_sql(AssertSqlSafe(
        "PRAGMA ignore_check_constraints = ON; \
         PRAGMA checkpoint_fullfsync = ON; PRAGMA fullfsync = ON; \
         PRAGMA empty_result_callbacks = ON; PRAGMA default_cache_size = 123; \
         PRAGMA page_size = 8192; PRAGMA auto_vacuum = FULL; \
         PRAGMA encoding = 'UTF-16le'; PRAGMA temp_store_directory = '.'; PRAGMA count_changes = ON; \
         PRAGMA cache_size = 123; PRAGMA read_uncommitted = ON; \
         PRAGMA secure_delete = FAST; PRAGMA cache_spill = OFF; \
         PRAGMA max_page_count = 1; PRAGMA threads = 4; \
         PRAGMA soft_heap_limit = 67108864; \
         PRAGMA legacy_file_format = ON; \
         PRAGMA query_only = ON",
    ))
    .execute(&pool)
    .await
    .unwrap();
    let migrations = vec![migration(
        20_261_221_000_001,
        "after_poison",
        "CREATE TABLE t (id INTEGER CHECK (id > 0)); INSERT INTO t VALUES (1);",
        "DROP TABLE t;",
    )];
    Migrator::new(migrations)
        .unwrap()
        .run_sqlite(&pool)
        .await
        .unwrap();
    assert!(table_exists(&pool, "t").await);
    // Audit4 medium: the entry reset restored the poisoned
    // pragmas to baseline on the (single) pooled connection
    // (`legacy_file_format` no longer exists in the bundled SQLite, nothing to read).
    for (query, expected) in [
        ("PRAGMA read_uncommitted", 0),
        ("PRAGMA secure_delete", 0),
        ("PRAGMA max_page_count", 4_294_967_294),
        ("PRAGMA threads", 0),
        ("PRAGMA soft_heap_limit", 0),
        // Audit5 actual baseline values.
        ("PRAGMA checkpoint_fullfsync", 0),
        ("PRAGMA fullfsync", 0),
        ("PRAGMA empty_result_callbacks", 0),
        ("PRAGMA default_cache_size", -2000),
        ("PRAGMA cache_size", -2000),
        ("PRAGMA page_size", 4096),
        ("PRAGMA auto_vacuum", 0),
    ] {
        let value: Option<i64> = sqlx::query_scalar(query)
            .fetch_optional(&pool)
            .await
            .unwrap();
        assert_eq!(value, Some(expected), "{query}");
    }
    // Audit5: encoding reset before the tracking table
    // was created, and the process-global temp directory
    // cleared (reads back as no row).
    let encoding: Option<String> = sqlx::query_scalar("PRAGMA encoding")
        .fetch_optional(&pool)
        .await
        .unwrap();
    assert_eq!(encoding.as_deref(), Some("UTF-8"));
    let temp_dir: Option<Option<String>> = sqlx::query_scalar("PRAGMA temp_store_directory")
        .fetch_optional(&pool)
        .await
        .unwrap();
    assert!(
        temp_dir
            .as_ref()
            .and_then(|value| value.as_deref())
            .is_none_or(str::is_empty),
        "temp_store_directory not cleared: {temp_dir:?}"
    );
    let spill: Option<i64> = sqlx::query_scalar("PRAGMA cache_spill")
        .fetch_optional(&pool)
        .await
        .unwrap();
    assert!(matches!(spill, Some(n) if n > 0), "cache_spill: {spill:?}");
}

/// Audit8 M1: `temp_store_directory` is process-global, so
/// a second connection can set it mid-run (in production:
/// another pooled connection's raw SQL; in this suite:
/// parallel tests). The per-migration session reset runs
/// inside the run's `BEGIN IMMEDIATE`, and clearing the
/// pragma there fails with "temporary storage cannot be
/// changed from within a transaction" once the migrator
/// connection has temp storage open — failing an
/// otherwise-applied migration intermittently. The reset
/// must only clear it outside a transaction (entry /
/// no-transaction resets), deferring a mid-run set to the
/// next outside-transaction reset.
#[tokio::test]
async fn temp_store_directory_set_mid_run_does_not_fail_run() {
    let _guard = TEMP_STORE_DIRECTORY_LOCK.lock().await;
    let pool = pool().await;
    // Hold the write lock on a second connection so the
    // migrator's entry reset (outside a transaction, where
    // clearing is legal) finishes and its `BEGIN IMMEDIATE`
    // blocks; only then set the process-global pragma, so
    // the first reset that can see it is the
    // per-migration one inside the transaction.
    let mut holder = pool.acquire().await.unwrap();
    sqlx::raw_sql(AssertSqlSafe("BEGIN IMMEDIATE"))
        .execute(&mut *holder)
        .await
        .unwrap();
    let migrations = vec![
        migration(
            20_261_221_000_001,
            "temp_and_table",
            // The temp table opens temp storage on the
            // migrator connection (dropping it in the
            // reset does not close it), which is what made
            // the in-transaction clear fail.
            "CREATE TEMP TABLE scratch (id INTEGER); \
             CREATE TABLE main_t (id INTEGER);",
            "DROP TABLE main_t;",
        ),
        migration(
            20_261_221_000_002,
            "second",
            "CREATE TABLE second_t (id INTEGER);",
            "DROP TABLE second_t;",
        ),
    ];
    let run = tokio::spawn({
        let pool = pool.clone();
        async move { Migrator::new(migrations).unwrap().run_sqlite(&pool).await }
    });
    // Give the migrator time to reach the blocked
    // `BEGIN IMMEDIATE` (default `lock_timeout` is 30s).
    tokio::time::sleep(Duration::from_millis(500)).await;
    sqlx::raw_sql(AssertSqlSafe("PRAGMA temp_store_directory = '.'"))
        .execute(&mut *holder)
        .await
        .unwrap();
    sqlx::raw_sql(AssertSqlSafe("ROLLBACK"))
        .execute(&mut *holder)
        .await
        .unwrap();
    drop(holder);
    let result = run.await.unwrap();
    // Clean up the process-global value before asserting,
    // so a failure cannot leak it into parallel tests.
    sqlx::raw_sql(AssertSqlSafe("PRAGMA temp_store_directory = ''"))
        .execute(&pool)
        .await
        .unwrap();
    let report = result.unwrap();
    assert_eq!(report.applied.len(), 2);
    assert!(table_exists(&pool, "main_t").await);
    assert!(table_exists(&pool, "second_t").await);
}

/// Audit9 M1: a pooled connection poisoned with an open
/// transaction (raw SQL `BEGIN` never ended) must not leak
/// into any migrator entry point. The entry reset claims
/// to run outside a transaction, but inside the poisoned
/// one `foreign_keys` is a no-op, clearing the
/// process-global `temp_store_directory` fails once temp
/// storage is open, `synchronous` cannot change, and the
/// runner's `BEGIN IMMEDIATE` cannot start — so entry
/// first rolls back best-effort (on the detached
/// connection for run/revert/repair). `status_sqlite`
/// has no reset/`BEGIN`, but
/// without the same rollback it would report the
/// uncommitted phantom tracking state (and a temp shadow
/// of the tracking table) as applied.
#[tokio::test]
async fn poisoned_open_transaction_reset_on_entry() {
    let _guard = TEMP_STORE_DIRECTORY_LOCK.lock().await;
    // Single connection, so every entry point reuses the
    // poisoned pooled connection.
    let path = std::env::temp_dir().join(format!(
        "relora-migrate-sqlite-open-tx-{}.db",
        std::process::id()
    ));
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(true),
        )
        .await
        .unwrap();
    let migrations = vec![
        migration(
            20_261_221_000_001,
            "cascade_guard",
            // Passes only with `foreign_keys` actually ON:
            // the cascade must delete the child, which
            // requires the entry reset to run outside the
            // poisoned transaction (the pragma is a no-op
            // inside one).
            "CREATE TABLE parent (id INTEGER PRIMARY KEY); \
             CREATE TABLE child (id INTEGER PRIMARY KEY, \
                 parent_id INTEGER NOT NULL REFERENCES parent(id) ON DELETE CASCADE); \
             INSERT INTO parent VALUES (1); \
             INSERT INTO child VALUES (1, 1); \
             DELETE FROM parent WHERE id = 1; \
             CREATE TABLE guard (x INTEGER CHECK (x = 0)); \
             INSERT INTO guard SELECT count(*) FROM child;",
            "DROP TABLE guard; DROP TABLE child; DROP TABLE parent;",
        ),
        migration(
            20_261_221_000_002,
            "second",
            "CREATE TABLE second_t (id INTEGER);",
            "DROP TABLE second_t;",
        ),
    ];
    let migrator = Migrator::new(migrations.clone()).unwrap();

    // Status: temp shadow plus uncommitted phantom
    // tracking table/row inside an open transaction.
    sqlx::raw_sql(AssertSqlSafe(
        "CREATE TEMP TABLE _relora_migrations (\
             version INTEGER, name TEXT, checksum TEXT, applied_at TEXT, \
             execution_ms INTEGER, success INTEGER); \
         INSERT INTO temp._relora_migrations VALUES \
             (20261221000001, 'cascade_guard', 'phantom', 'now', 0, 1); \
         PRAGMA temp_store_directory = '.'; \
         BEGIN IMMEDIATE; \
         CREATE TABLE main._relora_migrations (\
             version INTEGER PRIMARY KEY, name TEXT NOT NULL, checksum TEXT NOT NULL, \
             applied_at TEXT NOT NULL DEFAULT 'now', execution_ms INTEGER, \
             success INTEGER NOT NULL DEFAULT 1); \
         INSERT INTO main._relora_migrations (version, name, checksum) \
             VALUES (20261221000001, 'cascade_guard', 'phantom');",
    ))
    .execute(&pool)
    .await
    .unwrap();
    let status = migrator.status_sqlite(&pool).await.unwrap();
    assert_eq!(status.applied.len(), 0, "phantom applied: {status:?}");
    assert_eq!(status.pending.len(), 2);
    assert!(!table_exists(&pool, "_relora_migrations").await);

    // Run: open transaction with uncommitted DDL, temp
    // storage open, `foreign_keys` OFF, and the
    // process-global temp directory set.
    poison_open_transaction(&pool, "poison_run").await;
    let report = migrator.run_sqlite(&pool).await.unwrap();
    assert_eq!(report.applied.len(), 2);
    assert!(!table_exists(&pool, "poison_run").await);
    assert_temp_store_directory_cleared(&pool).await;

    // Revert: same poison, same entry rollback.
    poison_open_transaction(&pool, "poison_revert").await;
    let reverted = migrator.revert_sqlite(&pool, 1).await.unwrap();
    assert_eq!(reverted.reverted.len(), 1);
    assert!(!table_exists(&pool, "second_t").await);
    assert!(!table_exists(&pool, "poison_revert").await);
    assert_temp_store_directory_cleared(&pool).await;

    // Repair: checksum mismatch under the same poison.
    let mut edited = migrations;
    let edited_up = format!("{} -- edited", edited[0].up_sql);
    edited[0].up_sql = edited_up;
    let edited = Migrator::new(edited).unwrap();
    poison_open_transaction(&pool, "poison_repair").await;
    let outcomes = edited
        .repair_sqlite(&pool, None, "audit9 test")
        .await
        .unwrap();
    assert_eq!(outcomes.len(), 1);
    assert!(!table_exists(&pool, "poison_repair").await);
    assert_temp_store_directory_cleared(&pool).await;
    assert!(edited.validate_sqlite(&pool).await.unwrap().is_valid());
}

/// Poisons the pooled connection with an open transaction:
/// temp storage open (temp table), `foreign_keys` OFF
/// (set before `BEGIN`, the only place it takes effect),
/// the process-global `temp_store_directory` set, and
/// uncommitted DDL that entry rollback must discard.
async fn poison_open_transaction(pool: &SqlitePool, table: &str) {
    sqlx::raw_sql(AssertSqlSafe(format!(
        "PRAGMA temp_store_directory = '.'; \
         CREATE TEMP TABLE scratch_{table} (id INTEGER); \
         INSERT INTO scratch_{table} VALUES (1); \
         PRAGMA foreign_keys = OFF; \
         BEGIN IMMEDIATE; \
         CREATE TABLE {table} (id INTEGER); \
         INSERT INTO {table} VALUES (1);"
    )))
    .execute(pool)
    .await
    .unwrap();
}

async fn assert_temp_store_directory_cleared(pool: &SqlitePool) {
    let temp_dir: Option<Option<String>> = sqlx::query_scalar("PRAGMA temp_store_directory")
        .fetch_optional(pool)
        .await
        .unwrap();
    assert!(
        temp_dir
            .as_ref()
            .and_then(|value| value.as_deref())
            .is_none_or(str::is_empty),
        "temp_store_directory not cleared: {temp_dir:?}"
    );
}

/// Audit10 M1: a bare `sqlite::memory:` pool (no
/// `relora-sqlite` keepalive connection outside the pool).
/// The locked paths detach their connection from the pool
/// and close it afterwards; a shared-cache in-memory
/// database is dropped when its last connection closes, so
/// with the pool's only connection detached the applied
/// migrations vanished with the database. The runner must
/// hold a second pooled connection as a keepalive for the
/// whole locked run when the pool permits one.
#[tokio::test]
async fn bare_in_memory_pool_max2_keeps_database() {
    let pool = SqlitePoolOptions::new()
        .max_connections(2)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let migrator = Migrator::new(two_migrations()).unwrap();

    let report = migrator.run_sqlite(&pool).await.unwrap();
    assert_eq!(report.applied.len(), 2);
    // The database survived the detached connection's
    // close: tables and tracking state are still there.
    assert!(table_exists(&pool, "users").await);
    assert!(table_exists(&pool, "posts").await);
    let status = migrator.status_sqlite(&pool).await.unwrap();
    assert_eq!(status.applied.len(), 2);
    assert_eq!(status.pending.len(), 0);

    // Repair likewise preserves the database.
    let mut edited = two_migrations();
    edited[0].up_sql = "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT);".to_owned();
    let edited = Migrator::new(edited).unwrap();
    let outcomes = edited
        .repair_sqlite(&pool, None, "comment-only edit")
        .await
        .unwrap();
    assert_eq!(outcomes.len(), 1);
    assert!(table_exists(&pool, "users").await);
    assert!(edited.validate_sqlite(&pool).await.unwrap().is_valid());

    // And revert.
    let reverted = edited.revert_sqlite(&pool, 1).await.unwrap();
    assert_eq!(reverted.reverted.len(), 1);
    assert!(!table_exists(&pool, "posts").await);
    assert!(table_exists(&pool, "users").await);
    let status = edited.status_sqlite(&pool).await.unwrap();
    assert_eq!(status.applied.len(), 1);
}

/// Audit10 M1: with `max_connections = 1` no keepalive
/// connection can be held while the locked connection is
/// detached, so run/revert/repair must refuse before
/// applying anything — and leave the existing in-memory
/// database intact — instead of applying and then
/// destroying it on close. `status_sqlite` never detaches
/// and stays usable.
#[tokio::test]
async fn bare_in_memory_pool_max1_refused_before_applying() {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::raw_sql(AssertSqlSafe("CREATE TABLE keep_me (id INTEGER)"))
        .execute(&pool)
        .await
        .unwrap();
    let migrator = Migrator::new(two_migrations()).unwrap();

    let err = migrator.run_sqlite(&pool).await.unwrap_err();
    assert!(
        matches!(err, Error::InMemoryPoolTooSmall { max_connections: 1 }),
        "{err:?}"
    );
    assert!(err.to_string().contains("max_connections"), "{err}");
    // Nothing applied, nothing destroyed.
    assert!(table_exists(&pool, "keep_me").await);
    assert!(!table_exists(&pool, "users").await);
    assert!(!table_exists(&pool, "_relora_migrations").await);

    for err in [
        migrator.revert_sqlite(&pool, 1).await.unwrap_err(),
        migrator
            .repair_sqlite(&pool, None, "reason")
            .await
            .unwrap_err(),
    ] {
        assert!(
            matches!(err, Error::InMemoryPoolTooSmall { max_connections: 1 }),
            "{err:?}"
        );
        assert!(table_exists(&pool, "keep_me").await);
    }

    let status = migrator.status_sqlite(&pool).await.unwrap();
    assert_eq!(status.applied.len(), 0);
    assert_eq!(status.pending.len(), 2);
    assert!(table_exists(&pool, "keep_me").await);
}
