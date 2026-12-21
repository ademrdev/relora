//! Integration tests against real Postgres.
//!
//! Gated by `RELORA_TEST_DATABASE_URL`; without it every test is a
//! no-op pass so local `cargo test` stays green without a database.
//! CI provides a Postgres service and sets the variable, so these run
//! for real there. Each test isolates itself in a unique schema.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(feature = "postgres")]

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use relora_migrate::{Error, Migration, Migrator, MigratorOptions};
use sqlx::postgres::PgPoolOptions;
use sqlx::{PgPool, Row};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Serializes integration tests: they share one database and the
/// runner's global advisory lock, so parallel tests would contend.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Returns a pool scoped to a fresh unique schema, or `None` when no
/// test database is configured.
async fn test_pool() -> Option<(PgPool, tokio::sync::MutexGuard<'static, ()>)> {
    let guard = SERIAL.lock().await;
    let url = std::env::var("RELORA_TEST_DATABASE_URL").ok()?;
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let schema = format!("relora_test_{}_{n}", std::process::id());
    let admin = PgPool::connect(&url).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
        .execute(&admin)
        .await
        .unwrap();
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .after_connect(move |conn, _meta| {
            let schema = schema.clone();
            Box::pin(async move {
                sqlx::query(sqlx::AssertSqlSafe(format!("SET search_path TO {schema}")))
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect(&url)
        .await
        .unwrap();
    Some((pool, guard))
}

fn migration(version: i64, name: &str, up: &str, down: &str) -> Migration {
    Migration::new(version, name, up, down).unwrap()
}

fn two_migrations() -> Vec<Migration> {
    vec![
        migration(
            20_261_220_220_000,
            "create_users",
            "CREATE TABLE users (id BIGINT PRIMARY KEY, email TEXT NOT NULL);",
            "DROP TABLE users;",
        ),
        migration(
            20_261_220_220_100,
            "create_posts",
            "CREATE TABLE posts (id BIGINT PRIMARY KEY, author_id BIGINT NOT NULL);",
            "DROP TABLE posts;",
        ),
    ]
}

async fn table_exists(pool: &PgPool, table: &str) -> bool {
    let row = sqlx::query(
        "SELECT EXISTS (SELECT 1 FROM information_schema.tables \
         WHERE table_schema = current_schema() AND table_name = $1) AS present",
    )
    .bind(table)
    .fetch_one(pool)
    .await
    .unwrap();
    row.get::<bool, _>("present")
}

#[tokio::test]
async fn run_applies_pending_and_is_idempotent() {
    let Some((pool, _guard)) = test_pool().await else {
        return;
    };
    let migrator = Migrator::new(two_migrations()).unwrap();
    let report = migrator.run(&pool).await.unwrap();
    assert_eq!(report.applied.len(), 2);
    assert!(table_exists(&pool, "users").await);
    assert!(table_exists(&pool, "posts").await);
    // Second run: nothing pending.
    let report = migrator.run(&pool).await.unwrap();
    assert_eq!(report.applied.len(), 0);
    let status = migrator.status(&pool).await.unwrap();
    assert_eq!(status.applied.len(), 2);
    assert_eq!(status.pending.len(), 0);
    assert!(migrator.validate(&pool).await.unwrap().is_valid());
}

#[tokio::test]
async fn revert_undoes_in_reverse_order() {
    let Some((pool, _guard)) = test_pool().await else {
        return;
    };
    let migrator = Migrator::new(two_migrations()).unwrap();
    migrator.run(&pool).await.unwrap();
    let report = migrator.revert(&pool, 1).await.unwrap();
    assert_eq!(report.reverted.len(), 1);
    assert_eq!(report.reverted[0].name, "create_posts");
    assert!(!table_exists(&pool, "posts").await);
    assert!(table_exists(&pool, "users").await);
    migrator.revert(&pool, 5).await.unwrap();
    assert!(!table_exists(&pool, "users").await);
    // Reverting with nothing applied is a no-op.
    assert_eq!(migrator.revert(&pool, 1).await.unwrap().reverted.len(), 0);
}

#[tokio::test]
async fn failed_migration_rolls_back_and_stops() {
    let Some((pool, _guard)) = test_pool().await else {
        return;
    };
    let migrator = Migrator::new(vec![
        migration(
            20_261_220_220_000,
            "good",
            "CREATE TABLE good (id BIGINT);",
            "DROP TABLE good;",
        ),
        migration(
            20_261_220_220_100,
            "bad",
            "CREATE TABLE bad (id BIGINT); INSERT INTO missing VALUES (1);",
            "DROP TABLE bad;",
        ),
    ])
    .unwrap();
    assert!(migrator.run(&pool).await.is_err());
    assert!(table_exists(&pool, "good").await);
    // Transactional failure: partial DDL rolled back, not recorded.
    assert!(!table_exists(&pool, "bad").await);
    let status = migrator.status(&pool).await.unwrap();
    assert_eq!(status.applied.len(), 1);
    assert_eq!(status.pending.len(), 1);
}

#[tokio::test]
async fn checksum_mismatch_blocks_and_repair_fixes() {
    let Some((pool, _guard)) = test_pool().await else {
        return;
    };
    Migrator::new(two_migrations())
        .unwrap()
        .run(&pool)
        .await
        .unwrap();
    let mut edited = two_migrations();
    edited[0].up_sql = "CREATE TABLE users (id BIGINT PRIMARY KEY); -- edited".into();
    let migrator = Migrator::new(edited).unwrap();
    assert!(matches!(
        migrator.run(&pool).await,
        Err(Error::ChecksumMismatch { .. })
    ));
    assert!(!migrator.validate(&pool).await.unwrap().is_valid());
    // Repair requires a reason.
    assert!(matches!(
        migrator.repair(&pool, None, "  ").await,
        Err(Error::RepairReasonRequired)
    ));
    let outcomes = migrator
        .repair(&pool, None, "comment-only edit")
        .await
        .unwrap();
    assert_eq!(outcomes.len(), 1);
    assert_ne!(outcomes[0].old_checksum, outcomes[0].new_checksum);
    assert!(migrator.validate(&pool).await.unwrap().is_valid());
    assert_eq!(migrator.run(&pool).await.unwrap().applied.len(), 0);
}

#[tokio::test]
async fn out_of_order_pending_is_error_unless_allowed() {
    let Some((pool, _guard)) = test_pool().await else {
        return;
    };
    let later = vec![migration(
        20_261_220_220_100,
        "later",
        "CREATE TABLE later_t (id BIGINT);",
        "DROP TABLE later_t;",
    )];
    Migrator::new(later).unwrap().run(&pool).await.unwrap();
    let both = vec![
        migration(
            20_261_220_220_000,
            "earlier",
            "CREATE TABLE earlier_t (id BIGINT);",
            "DROP TABLE earlier_t;",
        ),
        migration(
            20_261_220_220_100,
            "later",
            "CREATE TABLE later_t (id BIGINT);",
            "DROP TABLE later_t;",
        ),
    ];
    let strict = Migrator::new(both.clone()).unwrap();
    assert!(matches!(
        strict.run(&pool).await,
        Err(Error::OutOfOrder { .. })
    ));
    let lenient = Migrator::new(both).unwrap().with_options(MigratorOptions {
        allow_out_of_order: true,
        ..MigratorOptions::default()
    });
    assert_eq!(lenient.run(&pool).await.unwrap().applied.len(), 1);
}

#[tokio::test]
async fn irreversible_blocks_revert_before_any_change() {
    let Some((pool, _guard)) = test_pool().await else {
        return;
    };
    let migrator = Migrator::new(vec![
        migration(
            20_261_220_220_000,
            "first",
            "CREATE TABLE first_t (id BIGINT);",
            "DROP TABLE first_t;",
        ),
        migration(
            20_261_220_220_100,
            "second",
            "CREATE TABLE second_t (id BIGINT);",
            "-- relora:irreversible drops production data\n",
        ),
    ])
    .unwrap();
    migrator.run(&pool).await.unwrap();
    assert!(matches!(
        migrator.revert(&pool, 2).await,
        Err(Error::Irreversible { .. })
    ));
    // Pre-validation: nothing was reverted.
    assert!(table_exists(&pool, "first_t").await);
    assert!(table_exists(&pool, "second_t").await);
}

#[tokio::test]
async fn missing_applied_is_error() {
    let Some((pool, _guard)) = test_pool().await else {
        return;
    };
    Migrator::new(two_migrations())
        .unwrap()
        .run(&pool)
        .await
        .unwrap();
    let shrunk = Migrator::new(vec![two_migrations().remove(0)]).unwrap();
    assert!(matches!(
        shrunk.run(&pool).await,
        Err(Error::MissingApplied { .. })
    ));
}

#[tokio::test]
async fn no_transaction_migration_and_dirty_state() {
    let Some((pool, _guard)) = test_pool().await else {
        return;
    };
    // CREATE INDEX CONCURRENTLY cannot run in a transaction.
    let migrator = Migrator::new(vec![
        migration(
            20_261_220_220_000,
            "create_t",
            "CREATE TABLE t (id BIGINT);",
            "DROP TABLE t;",
        ),
        migration(
            20_261_220_220_100,
            "index_t",
            "-- relora:no-transaction\nCREATE INDEX CONCURRENTLY t_id_idx ON t (id);",
            "-- relora:no-transaction\nDROP INDEX CONCURRENTLY t_id_idx;",
        ),
    ])
    .unwrap();
    assert_eq!(migrator.run(&pool).await.unwrap().applied.len(), 2);
    migrator.revert(&pool, 2).await.unwrap();
    assert!(!table_exists(&pool, "t").await);

    // A failing no-transaction migration records dirty state.
    let failing = Migrator::new(vec![migration(
        20_261_220_220_000,
        "boom",
        "-- relora:no-transaction\nCREATE TABLE boom_t (id BIGINT); \
         INSERT INTO missing VALUES (1);",
        "DROP TABLE boom_t;",
    )])
    .unwrap();
    assert!(failing.run(&pool).await.is_err());
    assert!(matches!(
        failing.run(&pool).await,
        Err(Error::DirtyState { .. })
    ));
    // Operator fixes manually, then repairs.
    sqlx::query("DROP TABLE IF EXISTS boom_t")
        .execute(&pool)
        .await
        .unwrap();
    let outcomes = failing
        .repair(
            &pool,
            Some(20_261_220_220_000),
            "dropped partial table manually",
        )
        .await
        .unwrap();
    assert_eq!(outcomes.len(), 1);
}

#[tokio::test]
async fn advisory_lock_contention_times_out() {
    let Some((pool, _guard)) = test_pool().await else {
        return;
    };
    // Hold the lock on a separate connection.
    let mut holder = pool.acquire().await.unwrap();
    let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(0x5245_4c4f_5241_0001_i64)
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    assert!(locked);
    let migrator = Migrator::new(two_migrations())
        .unwrap()
        .with_options(MigratorOptions {
            lock_timeout: Duration::from_millis(300),
            ..MigratorOptions::default()
        });
    assert!(matches!(
        migrator.run(&pool).await,
        Err(Error::LockTimeout { .. })
    ));
    sqlx::query_scalar::<_, bool>("SELECT pg_advisory_unlock($1)")
        .bind(0x5245_4c4f_5241_0001_i64)
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    drop(holder);
    assert_eq!(migrator.run(&pool).await.unwrap().applied.len(), 2);
}

const V1: i64 = 20_261_220_220_000;
const V2: i64 = 20_261_220_220_100;

#[tokio::test]
async fn status_and_validate_do_not_create_tracking_table() {
    let Some((pool, _guard)) = test_pool().await else {
        return;
    };
    let migrator = Migrator::new(two_migrations()).unwrap();
    let status = migrator.status(&pool).await.unwrap();
    assert_eq!(status.applied.len(), 0);
    assert_eq!(status.pending.len(), 2);
    assert!(migrator.validate(&pool).await.unwrap().is_valid());
    assert!(!table_exists(&pool, "_relora_migrations").await);
}

#[tokio::test]
async fn error_display_never_contains_data_values() {
    let Some((pool, _guard)) = test_pool().await else {
        return;
    };
    let sentinel = "sentinel_secret_value_12345";
    let migrator = Migrator::new(vec![migration(
        V1,
        "unique_email",
        &format!(
            "CREATE TABLE u (email TEXT UNIQUE); \
             INSERT INTO u VALUES ('{sentinel}'); \
             INSERT INTO u VALUES ('{sentinel}');"
        ),
        "DROP TABLE u;",
    )])
    .unwrap();
    let error = migrator.run(&pool).await.unwrap_err();
    let display = error.to_string();
    assert!(
        !display.contains(sentinel),
        "Display leaked value: {display}"
    );
    assert!(
        display.contains("23505"),
        "Display lacks SQLSTATE: {display}"
    );
    // A2-M1: Debug must be sanitized too.
    let debug = format!("{error:?}");
    assert!(!debug.contains(sentinel), "Debug leaked value: {debug}");
    assert!(debug.contains("23505"), "Debug lacks SQLSTATE: {debug}");
}

#[tokio::test]
async fn renamed_applied_migration_is_detected_and_repairable() {
    let Some((pool, _guard)) = test_pool().await else {
        return;
    };
    Migrator::new(two_migrations())
        .unwrap()
        .run(&pool)
        .await
        .unwrap();
    let mut renamed = two_migrations();
    renamed[0].name = "create_people".into();
    let migrator = Migrator::new(renamed).unwrap();
    assert!(matches!(
        migrator.run(&pool).await,
        Err(Error::NameMismatch { .. })
    ));
    let outcomes = migrator
        .repair(&pool, Some(V1), "renamed file")
        .await
        .unwrap();
    assert_eq!(outcomes.len(), 1);
    assert!(migrator.validate(&pool).await.unwrap().is_valid());
}

#[tokio::test]
async fn repair_unknown_version_errors() {
    let Some((pool, _guard)) = test_pool().await else {
        return;
    };
    let migrator = Migrator::new(two_migrations()).unwrap();
    migrator.run(&pool).await.unwrap();
    assert!(matches!(
        migrator
            .repair(&pool, Some(20_261_220_220_200), "nope")
            .await,
        Err(Error::RepairUnknownVersion { .. })
    ));
}

#[tokio::test]
async fn no_transaction_revert_failure_leaves_dirty_state() {
    let Some((pool, _guard)) = test_pool().await else {
        return;
    };
    let migrator = Migrator::new(vec![migration(
        V1,
        "create_t",
        "CREATE TABLE t (id BIGINT);",
        "-- relora:no-transaction\nDROP TABLE t; INSERT INTO missing VALUES (1);",
    )])
    .unwrap();
    let report = migrator.run(&pool).await.unwrap();
    assert_ne!(report.applied[0].applied_at, "");
    assert!(migrator.revert(&pool, 1).await.is_err());
    // Dirty record blocks further runs/reverts.
    assert!(matches!(
        migrator.run(&pool).await,
        Err(Error::DirtyState { .. })
    ));
    let status = migrator.status(&pool).await.unwrap();
    assert_eq!(status.applied.len(), 1);
    assert!(!status.applied[0].success);
}

#[tokio::test]
async fn lock_released_after_error_and_cancellation() {
    let Some((pool, _guard)) = test_pool().await else {
        return;
    };
    // Error path: failing migration must not strand the lock.
    let failing = Migrator::new(vec![migration(
        V1,
        "bad",
        "INSERT INTO missing VALUES (1);",
        "SELECT 1;",
    )])
    .unwrap()
    .with_options(MigratorOptions {
        lock_timeout: Duration::from_secs(5),
        ..MigratorOptions::default()
    });
    assert!(failing.run(&pool).await.is_err());
    assert!(failing.run(&pool).await.is_err()); // not LockTimeout

    // Cancellation path: abort a run mid-migration; a later run must
    // acquire the lock (detached connection closes on drop).
    let slow = Migrator::new(vec![migration(
        V1,
        "slow",
        "SELECT pg_sleep(30);",
        "SELECT 1;",
    )])
    .unwrap();
    let pool2 = pool.clone();
    let handle = tokio::spawn(async move { slow.run(&pool2).await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    handle.abort();
    let _ = handle.await;
    let quick = Migrator::new(vec![migration(
        V2,
        "quick",
        "CREATE TABLE quick_t (id BIGINT);",
        "DROP TABLE quick_t;",
    )])
    .unwrap()
    .with_options(MigratorOptions {
        lock_timeout: Duration::from_secs(10),
        ..MigratorOptions::default()
    });
    assert_eq!(quick.run(&pool).await.unwrap().applied.len(), 1);
    let report = quick.revert(&pool, 5).await.unwrap();
    assert_eq!(report.requested, 5);
    assert_eq!(report.reverted.len(), 1);
}

/// A2-H1 regression: cancelling a no-transaction apply mid-flight
/// must leave a dirty blocking record, not invisible partial DDL.
#[tokio::test]
async fn cancelled_no_transaction_apply_leaves_dirty_state() {
    let Some((pool, _guard)) = test_pool().await else {
        return;
    };
    let migrator = Migrator::new(vec![migration(
        V1,
        "slow_no_tx",
        "-- relora:no-transaction\nCREATE TABLE slow_t (id BIGINT); SELECT pg_sleep(30);",
        "DROP TABLE slow_t;",
    )])
    .unwrap();
    let pool2 = pool.clone();
    let handle = tokio::spawn(async move { migrator.run(&pool2).await });
    tokio::time::sleep(Duration::from_millis(700)).await;
    handle.abort();
    let _ = handle.await;

    // Dirty record exists and blocks further runs.
    let migrator = Migrator::new(vec![migration(
        V1,
        "slow_no_tx",
        "-- relora:no-transaction\nCREATE TABLE slow_t (id BIGINT); SELECT pg_sleep(30);",
        "DROP TABLE slow_t;",
    )])
    .unwrap()
    .with_options(MigratorOptions {
        lock_timeout: Duration::from_secs(10),
        ..MigratorOptions::default()
    });
    let status = migrator.status(&pool).await.unwrap();
    assert_eq!(status.applied.len(), 1, "dirty record must exist");
    assert!(!status.applied[0].success, "record must be dirty");
    assert!(matches!(
        migrator.run(&pool).await,
        Err(Error::DirtyState { .. })
    ));
}
