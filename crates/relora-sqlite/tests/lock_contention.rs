//! Audit11 M1: shared-cache in-memory lock contention
//! for the executor and transactions.
//!
//! Table/schema locks on a shared-cache in-memory
//! database return `SQLITE_LOCKED_SHAREDCACHE`
//! immediately — SQLite's busy handler (and thus
//! `busy_timeout`) does not cover them. Statements,
//! transaction begins, streams, and the pool reset
//! gate must therefore wait out contention until
//! `busy_timeout` and then surface
//! `Error::LockTimeout`, never an instant failure and
//! never a hang (the pool reset previously discarded
//! and reopened connections until the 30s acquire
//! timeout). Every contended call is wrapped in a hard
//! timeout so a regression fails instead of hanging.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::{Duration, Instant};

use relora_core::{AssertSqlSafe, Error, Value};
use relora_macros::Model;
use relora_sqlite::{Database, DatabaseOptions, Transaction, TxOptions};

/// Minimal model for streaming/fetch contention.
#[derive(Debug, Clone, PartialEq, Model)]
#[relora(table = "items", crate = "relora_core")]
pub struct Item {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Name.
    pub name: String,
}

async fn db_with_busy(busy_timeout: Duration) -> Database {
    let db = Database::connect_with(
        "sqlite::memory:",
        DatabaseOptions {
            max_connections: 4,
            busy_timeout,
            ..DatabaseOptions::default()
        },
    )
    .await
    .unwrap();
    db.raw_execute(
        AssertSqlSafe("CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT NOT NULL)"),
        vec![],
    )
    .await
    .unwrap();
    db.raw_execute(
        AssertSqlSafe("INSERT INTO items (name) VALUES ('one'), ('two')"),
        vec![],
    )
    .await
    .unwrap();
    db
}

/// Holds the schema lock in an immediate transaction
/// with uncommitted DDL.
async fn hold_schema_lock(db: &Database) -> Transaction {
    let tx = db.begin_with(TxOptions::immediate()).await.unwrap();
    tx.raw_execute(AssertSqlSafe("CREATE TABLE holder_t (id INTEGER)"), vec![])
        .await
        .unwrap();
    tx
}

/// Executor statements (write, read, model fetch,
/// stream) wait `busy_timeout` under a held schema
/// lock, then `LockTimeout`; after release they
/// succeed. Before the fix they failed instantly (or
/// churned the pool reset until the acquire timeout).
#[tokio::test]
async fn executor_lock_contention_waits_then_lock_timeout() {
    let db = db_with_busy(Duration::from_millis(250)).await;
    let holder = hold_schema_lock(&db).await;

    let started = Instant::now();
    let err = tokio::time::timeout(
        Duration::from_secs(10),
        db.raw_execute(
            AssertSqlSafe("INSERT INTO items (name) VALUES ('three')"),
            vec![],
        ),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert!(matches!(err, Error::LockTimeout), "{err:?}");
    assert!(err.is_retryable());
    assert!(
        started.elapsed() >= Duration::from_millis(200),
        "statement did not wait busy_timeout: {:?}",
        started.elapsed()
    );
    assert!(started.elapsed() < Duration::from_secs(5));

    let err = tokio::time::timeout(
        Duration::from_secs(10),
        db.raw_fetch_rows(AssertSqlSafe("SELECT * FROM items"), vec![]),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert!(matches!(err, Error::LockTimeout), "{err:?}");

    let err = tokio::time::timeout(Duration::from_secs(10), Item::query().fetch_all(&db))
        .await
        .unwrap()
        .unwrap_err();
    assert!(matches!(err, Error::LockTimeout), "{err:?}");

    // Stream: first item is the terminal LockTimeout.
    let mut stream = Item::query().fetch_stream(&db).unwrap();
    let first = tokio::time::timeout(
        Duration::from_secs(10),
        std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)),
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap_err();
    assert!(matches!(first, Error::LockTimeout), "{first:?}");
    drop(stream);

    holder.rollback().await.unwrap();
    // Success legs use the same pool; contention is gone.
    assert_eq!(Item::query().count(&db).await.unwrap(), 2);
    db.raw_execute(
        AssertSqlSafe("INSERT INTO items (name) VALUES ('three')"),
        vec![],
    )
    .await
    .unwrap();
    assert_eq!(Item::query().count(&db).await.unwrap(), 3);
}

/// Contention clearing inside `busy_timeout` is waited
/// out: the statement succeeds instead of failing
/// instantly on `SQLITE_LOCKED`.
#[tokio::test]
async fn executor_lock_released_within_timeout_succeeds() {
    let db = db_with_busy(Duration::from_secs(10)).await;
    let holder = hold_schema_lock(&db).await;
    let releaser = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        holder.rollback().await.unwrap();
    });
    let rows = tokio::time::timeout(
        Duration::from_secs(10),
        db.raw_fetch_rows(AssertSqlSafe("SELECT name FROM items ORDER BY id"), vec![]),
    )
    .await
    .unwrap()
    .unwrap();
    releaser.await.unwrap();
    assert_eq!(rows.len(), 2);

    // Stream likewise waits for the first row.
    let holder = hold_schema_lock(&db).await;
    let releaser = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        holder.rollback().await.unwrap();
    });
    let mut stream = Item::query()
        .order_by(Item::ID.asc())
        .fetch_stream(&db)
        .unwrap();
    let mut names = Vec::new();
    while let Some(item) = tokio::time::timeout(
        Duration::from_secs(10),
        std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)),
    )
    .await
    .unwrap()
    {
        names.push(item.unwrap().name);
    }
    releaser.await.unwrap();
    assert_eq!(names, vec!["one".to_owned(), "two".to_owned()]);
}

/// Transaction paths: `BEGIN IMMEDIATE` under contention
/// waits then `LockTimeout`; a statement inside a
/// deferred transaction does the same and the
/// transaction stays usable for rollback afterwards.
#[tokio::test]
async fn transaction_lock_contention_waits_then_lock_timeout() {
    let db = db_with_busy(Duration::from_millis(250)).await;
    // Deferred transaction begun before the holder.
    let tx = db.begin().await.unwrap();
    let holder = hold_schema_lock(&db).await;

    let started = Instant::now();
    let err = tokio::time::timeout(
        Duration::from_secs(10),
        db.begin_with(TxOptions::immediate()),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert!(matches!(err, Error::LockTimeout), "{err:?}");
    assert!(
        started.elapsed() >= Duration::from_millis(200),
        "elapsed {:?}",
        started.elapsed()
    );
    assert!(started.elapsed() < Duration::from_secs(5));

    let started = Instant::now();
    let err = tokio::time::timeout(
        Duration::from_secs(10),
        tx.raw_execute(
            AssertSqlSafe("INSERT INTO items (name) VALUES ('tx')"),
            vec![],
        ),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert!(matches!(err, Error::LockTimeout), "{err:?}");
    assert!(
        started.elapsed() >= Duration::from_millis(200),
        "elapsed {:?}",
        started.elapsed()
    );
    assert!(started.elapsed() < Duration::from_secs(5));

    // Atomic batch inside the transaction likewise.
    let err = tokio::time::timeout(
        Duration::from_secs(10),
        Item::insert_many(
            &tx,
            vec![
                NewItem {
                    name: "a".to_owned(),
                },
                NewItem {
                    name: "b".to_owned(),
                },
            ],
        ),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert!(matches!(err, Error::LockTimeout), "{err:?}");

    holder.rollback().await.unwrap();
    // The deferred transaction is still usable after the
    // lock errors (SQLite statement errors do not abort
    // it), and commits cleanly.
    tx.raw_execute(
        AssertSqlSafe("INSERT INTO items (name) VALUES ('tx')"),
        vec![],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(Item::query().count(&db).await.unwrap(), 3);

    // Immediate begin succeeds once uncontended.
    let tx = db.begin_with(TxOptions::immediate()).await.unwrap();
    tx.commit().await.unwrap();
}

/// Zero `busy_timeout` stays fail-fast: one attempt,
/// immediate `LockTimeout`, no retry wait.
#[tokio::test]
async fn zero_busy_timeout_fails_fast() {
    let db = db_with_busy(Duration::ZERO).await;
    let holder = hold_schema_lock(&db).await;
    let started = Instant::now();
    let err = tokio::time::timeout(
        Duration::from_secs(10),
        db.raw_execute(
            AssertSqlSafe("INSERT INTO items (name) VALUES ('x')"),
            vec![],
        ),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert!(matches!(err, Error::LockTimeout), "{err:?}");
    assert!(started.elapsed() < Duration::from_secs(2));
    holder.rollback().await.unwrap();
}

/// Poisoned idle connection: raw SQL through the pool
/// leaves an open write transaction holding the schema
/// lock on a connection that returns to the pool. The
/// next checkout must not hang or fail cryptically:
/// the reset rolls the poison back (release/acquire
/// hooks plus the checkout gate), and statements
/// proceed with the poison discarded.
#[tokio::test]
async fn poisoned_idle_connection_does_not_block_checkout() {
    let db = db_with_busy(Duration::from_secs(5)).await;
    // Poison via the raw pool: BEGIN IMMEDIATE + DDL,
    // then return the connection idle with the
    // transaction open.
    {
        let mut conn = db.pool().acquire().await.unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(
            "BEGIN IMMEDIATE; CREATE TABLE poison (id INTEGER); INSERT INTO poison VALUES (1);",
        ))
        .execute(&mut *conn)
        .await
        .unwrap();
        drop(conn);
    }
    // Immediately use the pool: whichever connection the
    // checkout gets, the poison must be rolled back and
    // the statement must succeed within the guard.
    let count = tokio::time::timeout(Duration::from_secs(10), Item::query().count(&db))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(count, 2);
    let rows = db
        .raw_fetch_rows(
            AssertSqlSafe(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'poison'",
            ),
            vec![],
        )
        .await
        .unwrap();
    assert!(rows.is_empty(), "poison table survived: {rows:?}");
    // And writes work.
    db.raw_execute(
        AssertSqlSafe("INSERT INTO items (name) VALUES ('after')"),
        vec![Value::Null][..0].to_vec(),
    )
    .await
    .unwrap();
    assert_eq!(Item::query().count(&db).await.unwrap(), 3);
}
