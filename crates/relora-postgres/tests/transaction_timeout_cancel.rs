//! Phase 4.1 transaction polish integration tests against a real
//! Postgres, gated by `RELORA_TEST_DATABASE_URL` (no-op pass
//! without it; CI provides a database): per-transaction
//! `SET LOCAL statement_timeout` and cancellation safety,
//! including *caught* mid-statement cancellation (audit
//! HIGH: it must error and roll back, never silently roll
//! back while reporting success). Retry
//! tests live in `transaction_polish.rs`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use relora_core::{
    AssertSqlSafe, ColumnFlags, ColumnMeta, ColumnType, Error, Model, TableMeta, Value,
};
use relora_postgres::{Database, DatabaseOptions, IsolationLevel, RetryOptions, TxOptions};

fn url() -> Option<String> {
    std::env::var("RELORA_TEST_DATABASE_URL").ok()
}

fn table_name(suffix: &str) -> String {
    format!("relora_tx_polish_{suffix}_{}", std::process::id())
}

async fn drop_table(db: &Database, table: &str) {
    let drop = format!("DROP TABLE IF EXISTS {table}");
    db.raw_execute(AssertSqlSafe(&drop), vec![]).await.unwrap();
}

async fn count_rows(db: &Database, table: &str) -> i64 {
    let sql = format!("SELECT COUNT(*) FROM {table}");
    db.raw_fetch_scalar_i64(AssertSqlSafe(&sql), vec![])
        .await
        .unwrap()
        .unwrap()
}

/// Polls `flag` until true or ~5s elapse.
async fn wait_for(flag: &AtomicBool) {
    for _ in 0..500 {
        if flag.load(Ordering::SeqCst) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("flag never set");
}

/// Per-transaction `SET LOCAL statement_timeout`: fires inside
/// the transaction, recovers via savepoint, overrides the pool
/// setting, and never leaks to the next pooled user.
#[tokio::test]
async fn tx_statement_timeout_is_local() {
    let Some(url) = url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    // Pool-wide 50ms timeout; single connection so "next user"
    // is provably the same connection.
    let db = Database::connect_with(
        &url,
        DatabaseOptions {
            max_connections: 1,
            statement_timeout: Some(Duration::from_millis(50)),
            ..DatabaseOptions::default()
        },
    )
    .await
    .unwrap();

    // Pool timeout applies outside a transaction.
    let err = db
        .raw_execute(AssertSqlSafe("SELECT pg_sleep(0.5)"), vec![])
        .await
        .unwrap_err();
    assert!(matches!(err, Error::QueryTimeout), "{err:?}");

    // A longer per-transaction timeout overrides the pool's.
    db.transaction_with(
        TxOptions::default().statement_timeout(Duration::from_secs(5)),
        async |tx| {
            tx.raw_execute(AssertSqlSafe("SELECT pg_sleep(0.2)"), vec![])
                .await?;
            Ok(())
        },
    )
    .await
    .unwrap();

    // After commit the pool timeout is back (SET LOCAL reverted,
    // nothing leaked into the session).
    let err = db
        .raw_execute(AssertSqlSafe("SELECT pg_sleep(0.5)"), vec![])
        .await
        .unwrap_err();
    assert!(matches!(err, Error::QueryTimeout), "{err:?}");

    // A shorter per-transaction timeout fires, and a savepoint
    // recovers the outer transaction after the abort.
    db.transaction_with(
        TxOptions::default().statement_timeout(Duration::from_millis(50)),
        async |tx| {
            let inner = tx
                .savepoint(async |tx| {
                    tx.raw_execute(AssertSqlSafe("SELECT pg_sleep(0.5)"), vec![])
                        .await
                        .map(|_| ())
                })
                .await;
            assert!(
                matches!(inner, Err(Error::QueryTimeout)),
                "inner: {inner:?}"
            );
            // Outer transaction still usable after rollback-to.
            let one = tx
                .raw_fetch_scalar_i64(AssertSqlSafe("SELECT 1"), vec![])
                .await?;
            assert_eq!(one, Some(1));
            Ok(())
        },
    )
    .await
    .unwrap();

    // Sub-millisecond rounds up to 1ms, never disables.
    let err = db
        .transaction_with(
            TxOptions::default().statement_timeout(Duration::from_micros(500)),
            async |tx| {
                tx.raw_execute(AssertSqlSafe("SELECT pg_sleep(0.2)"), vec![])
                    .await
                    .map(|_| ())
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, Error::QueryTimeout), "{err:?}");

    // Zero is rejected before BEGIN.
    let err = db
        .begin_with(TxOptions::default().statement_timeout(Duration::ZERO))
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidConfig { .. }), "{err:?}");

    db.close().await;
}

/// Cancellation safety with a 1-connection pool (so pool survival
/// is proven, not masked by a spare connection): dropping a
/// manual transaction, aborting a closure after insert, aborting
/// mid-query inside a transaction, and aborting an autocommit
/// query all roll back / leave the pool usable.
#[tokio::test]
async fn cancellation_rolls_back_and_pool_survives() {
    let Some(url) = url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect_with(
        &url,
        DatabaseOptions {
            max_connections: 1,
            // Generous: mid-statement cancellation keeps the
            // single connection busy until the statement ends
            // server-side (see subcase 3).
            acquire_timeout: Duration::from_secs(10),
            ..DatabaseOptions::default()
        },
    )
    .await
    .unwrap();
    let table = table_name("cancel");
    let create = format!("CREATE TABLE {table} (id BIGINT PRIMARY KEY)");
    db.raw_execute(AssertSqlSafe(&create), vec![])
        .await
        .unwrap();
    let insert = format!("INSERT INTO {table} (id) VALUES ($1)");

    // 1. Dropping a manual transaction rolls back.
    {
        let tx = db.begin().await.unwrap();
        tx.raw_execute(AssertSqlSafe(&insert), vec![Value::I64(1)])
            .await
            .unwrap();
        drop(tx);
    }
    assert_eq!(count_rows(&db, &table).await, 0);

    // 2. Aborting the closure future after insert rolls back.
    let inserted = Arc::new(AtomicBool::new(false));
    let closure_inserted = Arc::clone(&inserted);
    let closure_insert = insert.clone();
    let task_db = db.clone();
    let task = tokio::spawn(async move {
        task_db
            .transaction(async move |tx| {
                tx.raw_execute(AssertSqlSafe(&closure_insert), vec![Value::I64(2)])
                    .await?;
                closure_inserted.store(true, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_secs(60)).await;
                Ok(())
            })
            .await
    });
    wait_for(&inserted).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(count_rows(&db, &table).await, 0);

    // 3. Aborting mid-query inside a transaction rolls back.
    // sqlx sends no cancel request, so the statement runs to
    // completion server-side and the single pooled connection
    // is unavailable until then (bounded in practice by
    // statement_timeout); afterwards it is reset and reusable,
    // and the insert is rolled back.
    let inserted = Arc::new(AtomicBool::new(false));
    let closure_inserted = Arc::clone(&inserted);
    let closure_insert = insert.clone();
    let task_db = db.clone();
    let task = tokio::spawn(async move {
        task_db
            .transaction(async move |tx| {
                tx.raw_execute(AssertSqlSafe(&closure_insert), vec![Value::I64(3)])
                    .await?;
                closure_inserted.store(true, Ordering::SeqCst);
                tx.raw_execute(AssertSqlSafe("SELECT pg_sleep(2)"), vec![])
                    .await?;
                Ok(())
            })
            .await
    });
    wait_for(&inserted).await;
    // Let the pg_sleep actually reach the server.
    tokio::time::sleep(Duration::from_millis(200)).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(count_rows(&db, &table).await, 0);

    // 4. Aborting an autocommit query: same server-side
    // completion caveat; the pool is usable afterwards.
    let task_db = db.clone();
    let task = tokio::spawn(async move {
        task_db
            .raw_execute(AssertSqlSafe("SELECT pg_sleep(2)"), vec![])
            .await
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let one = db
        .raw_fetch_scalar_i64(AssertSqlSafe("SELECT 1"), vec![])
        .await
        .unwrap();
    assert_eq!(one, Some(1));

    // 5. A normal transaction still commits afterwards.
    db.transaction(async |tx| {
        tx.raw_execute(AssertSqlSafe(&insert), vec![Value::I64(4)])
            .await?;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(count_rows(&db, &table).await, 1);

    drop_table(&db, &table).await;
    db.close().await;
}

/// Aborting during the retry backoff sleep starts no further
/// attempt.
#[tokio::test]
async fn retry_cancellation_during_backoff() {
    let Some(url) = url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    let attempts = Arc::new(AtomicU32::new(0));
    let closure_attempts = Arc::clone(&attempts);
    let task_db = db.clone();
    let task = tokio::spawn(async move {
        task_db
            .transaction_retry(
                RetryOptions {
                    max_attempts: 5,
                    initial_backoff: Duration::from_secs(60),
                    max_backoff: Duration::from_secs(60),
                },
                async move |_tx| {
                    closure_attempts.fetch_add(1, Ordering::SeqCst);
                    Err::<(), _>(Error::SerializationFailure)
                },
            )
            .await
    });
    // Wait for the first attempt to fail and enter backoff.
    for _ in 0..500 {
        if attempts.load(Ordering::SeqCst) >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    tokio::time::sleep(Duration::from_millis(100)).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(attempts.load(Ordering::SeqCst), 1, "no attempt after abort");

    db.close().await;
}

/// Regression (audit HIGH): a lock-blocked insert whose
/// client-side timeout is caught inside the closure, which
/// then returns `Ok`, must not silently roll back while
/// reporting success. The blocked statement later errors
/// server-side (statement timeout) and aborts the
/// transaction; commit rolls back and errors
/// (`UnknownOutcome`, or the drained `QueryTimeout`).
#[tokio::test]
async fn caught_timeout_lock_blocked_insert_errors_and_rolls_back() {
    let Some(url) = url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    let table = table_name("caught_lock");
    drop_table(&db, &table).await;
    let create = format!("CREATE TABLE {table} (id BIGINT PRIMARY KEY)");
    db.raw_execute(AssertSqlSafe(&create), vec![])
        .await
        .unwrap();
    let insert = format!("INSERT INTO {table} (id) VALUES ($1)");

    // Holder: uncommitted id=1 blocks the victim's insert
    // of the same primary key.
    let holder = db.begin().await.unwrap();
    holder
        .raw_execute(AssertSqlSafe(&insert), vec![Value::I64(1)])
        .await
        .unwrap();

    let victim_insert = insert.clone();
    let result = db
        .transaction_with(
            TxOptions::default().statement_timeout(Duration::from_millis(500)),
            async move |tx| {
                tx.raw_execute(AssertSqlSafe(&victim_insert), vec![Value::I64(2)])
                    .await?;
                // Client timeout fires while blocked on the
                // holder's speculative insertion; caught here.
                let timed_out = tokio::time::timeout(
                    Duration::from_millis(100),
                    tx.raw_execute(AssertSqlSafe(&victim_insert), vec![Value::I64(1)]),
                )
                .await;
                assert!(timed_out.is_err(), "insert must time out client-side");
                Ok(())
            },
        )
        .await;
    let err = result.unwrap_err();
    assert!(
        matches!(err, Error::UnknownOutcome { .. } | Error::QueryTimeout),
        "caught cancellation must error, not silently roll back: {err:?}"
    );

    holder.rollback().await.unwrap();
    assert_eq!(count_rows(&db, &table).await, 0, "victim work rolled back");
    drop_table(&db, &table).await;
    db.close().await;
}

/// Regression (audit HIGH), false-positive side: the
/// cancelled statement in fact succeeds server-side once
/// the holder releases, but commit still rolls back with
/// `UnknownOutcome` — committing work the caller believed
/// cancelled would be worse. Documented behavior.
#[tokio::test]
async fn caught_timeout_succeeding_statement_still_rolls_back_unknown() {
    let Some(url) = url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    let table = table_name("caught_ok");
    drop_table(&db, &table).await;
    let create = format!("CREATE TABLE {table} (id BIGINT PRIMARY KEY)");
    db.raw_execute(AssertSqlSafe(&create), vec![])
        .await
        .unwrap();
    let insert = format!("INSERT INTO {table} (id) VALUES ($1)");

    let holder = db.begin().await.unwrap();
    holder
        .raw_execute(AssertSqlSafe(&insert), vec![Value::I64(1)])
        .await
        .unwrap();
    // Release the holder while the victim is in commit's
    // rollback drain: the blocked insert then succeeds
    // server-side inside the victim transaction.
    let releaser = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        holder.rollback().await.unwrap();
    });

    let victim_insert = insert.clone();
    let result = db
        .transaction(async move |tx| {
            tx.raw_execute(AssertSqlSafe(&victim_insert), vec![Value::I64(2)])
                .await?;
            let timed_out = tokio::time::timeout(
                Duration::from_millis(100),
                tx.raw_execute(AssertSqlSafe(&victim_insert), vec![Value::I64(1)]),
            )
            .await;
            assert!(timed_out.is_err(), "insert must time out client-side");
            Ok(())
        })
        .await;
    let err = result.unwrap_err();
    assert!(
        matches!(err, Error::UnknownOutcome { .. }),
        "expected UnknownOutcome, got {err:?}"
    );
    releaser.await.unwrap();
    assert_eq!(
        count_rows(&db, &table).await,
        0,
        "both the earlier and the late-succeeding insert rolled back"
    );
    drop_table(&db, &table).await;
    db.close().await;
}

/// Regression (audit HIGH): caught cancellation *inside a
/// savepoint* is savepoint-scoped — the savepoint rolls
/// back, returns `UnknownOutcome` (or the drained
/// statement-timeout error), and the outer transaction
/// commits its other work. The rollback must be retried
/// after draining the still-running cancelled statement:
/// the first attempt returns the drained timeout error
/// without the rollback ever reaching the server, and
/// giving up there leaves the outer transaction aborted
/// (25P02 on the next statement).
#[tokio::test]
async fn caught_cancellation_inside_savepoint_recovers_outer() {
    let Some(url) = url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    let table = table_name("caught_sp");
    drop_table(&db, &table).await;
    let create = format!("CREATE TABLE {table} (id BIGINT PRIMARY KEY)");
    db.raw_execute(AssertSqlSafe(&create), vec![])
        .await
        .unwrap();
    let insert = format!("INSERT INTO {table} (id) VALUES ($1)");

    let tx_insert = insert.clone();
    db.transaction_with(
        TxOptions::default().statement_timeout(Duration::from_millis(300)),
        async move |tx| {
            tx.raw_execute(AssertSqlSafe(&tx_insert), vec![Value::I64(1)])
                .await?;
            let inner = tx
                .savepoint(async |tx| {
                    let timed_out = tokio::time::timeout(
                        Duration::from_millis(50),
                        tx.raw_execute(AssertSqlSafe("SELECT pg_sleep(2)"), vec![]),
                    )
                    .await;
                    assert!(timed_out.is_err(), "sleep must time out client-side");
                    Ok(())
                })
                .await;
            let err = inner.unwrap_err();
            assert!(
                matches!(err, Error::UnknownOutcome { .. } | Error::QueryTimeout),
                "savepoint must surface the caught cancellation: {err:?}"
            );
            // Outer transaction recovered and usable.
            tx.raw_execute(AssertSqlSafe(&tx_insert), vec![Value::I64(2)])
                .await?;
            Ok(())
        },
    )
    .await
    .unwrap();
    assert_eq!(count_rows(&db, &table).await, 2, "outer work committed");
    drop_table(&db, &table).await;
    db.close().await;
}

/// Regression (audit HIGH), propagated-error variant of
/// [`caught_cancellation_inside_savepoint_recovers_outer`]:
/// the closure catches the cancellation and then returns
/// its own `Err`. The first rollback attempt drains the
/// cancelled statement's server-side timeout error without
/// sending the rollback; the retry on the idle connection
/// must still recover the outer transaction.
#[tokio::test]
async fn caught_cancellation_inside_savepoint_err_recovers_outer() {
    let Some(url) = url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    let table = table_name("caught_sp_err");
    drop_table(&db, &table).await;
    let create = format!("CREATE TABLE {table} (id BIGINT PRIMARY KEY)");
    db.raw_execute(AssertSqlSafe(&create), vec![])
        .await
        .unwrap();
    let insert = format!("INSERT INTO {table} (id) VALUES ($1)");

    let tx_insert = insert.clone();
    db.transaction_with(
        TxOptions::default().statement_timeout(Duration::from_millis(300)),
        async move |tx| {
            tx.raw_execute(AssertSqlSafe(&tx_insert), vec![Value::I64(1)])
                .await?;
            let inner = tx
                .savepoint(async |tx| {
                    let timed_out = tokio::time::timeout(
                        Duration::from_millis(50),
                        tx.raw_execute(AssertSqlSafe("SELECT pg_sleep(2)"), vec![]),
                    )
                    .await;
                    assert!(timed_out.is_err(), "sleep must time out client-side");
                    Err::<(), _>(Error::invalid_query("inner work abandoned"))
                })
                .await;
            let err = inner.unwrap_err();
            assert!(
                matches!(err, Error::InvalidQuery { .. }),
                "savepoint must propagate the closure error: {err:?}"
            );
            // Outer transaction recovered and usable.
            tx.raw_execute(AssertSqlSafe(&tx_insert), vec![Value::I64(2)])
                .await?;
            Ok(())
        },
    )
    .await
    .unwrap();
    assert_eq!(count_rows(&db, &table).await, 2, "outer work committed");
    drop_table(&db, &table).await;
    db.close().await;
}

/// Regression (audit HIGH): cancelling the savepoint
/// future itself (caught timeout around `savepoint(...)`)
/// poisons the whole transaction: commit errors with
/// `UnknownOutcome` and everything rolls back, even
/// though no statement was in flight when it fired.
#[tokio::test]
async fn caught_savepoint_future_timeout_poisons_transaction() {
    let Some(url) = url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    let table = table_name("caught_sp_fut");
    drop_table(&db, &table).await;
    let create = format!("CREATE TABLE {table} (id BIGINT PRIMARY KEY)");
    db.raw_execute(AssertSqlSafe(&create), vec![])
        .await
        .unwrap();
    let insert = format!("INSERT INTO {table} (id) VALUES ($1)");

    let tx_insert = insert.clone();
    let result = db
        .transaction(async move |tx| {
            tx.raw_execute(AssertSqlSafe(&tx_insert), vec![Value::I64(1)])
                .await?;
            let timed_out = tokio::time::timeout(
                Duration::from_millis(100),
                tx.savepoint(async |tx| {
                    tx.raw_execute(AssertSqlSafe(&tx_insert), vec![Value::I64(2)])
                        .await?;
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    Ok(())
                }),
            )
            .await;
            assert!(timed_out.is_err(), "savepoint must time out client-side");
            Ok(())
        })
        .await;
    let err = result.unwrap_err();
    assert!(
        matches!(err, Error::UnknownOutcome { .. }),
        "expected UnknownOutcome, got {err:?}"
    );
    assert_eq!(
        count_rows(&db, &table).await,
        0,
        "whole transaction rolled back"
    );
    drop_table(&db, &table).await;
    db.close().await;
}

/// Regression (audit HIGH), 40001 variant: a blocked
/// update that would fail with serialization failure once
/// the concurrent transaction commits, cancelled
/// client-side and caught, surfaces as `UnknownOutcome`
/// (sqlx discards the drained 40001, so its retryability
/// cannot be preserved) — but never as silent success.
#[tokio::test]
async fn caught_cancellation_of_would_be_serialization_failure() {
    let Some(url) = url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    let table = table_name("caught_40001");
    drop_table(&db, &table).await;
    let create = format!("CREATE TABLE {table} (id BIGINT PRIMARY KEY, n BIGINT NOT NULL)");
    db.raw_execute(AssertSqlSafe(&create), vec![])
        .await
        .unwrap();
    let seed = format!("INSERT INTO {table} (id, n) VALUES (1, 0)");
    db.raw_execute(AssertSqlSafe(&seed), vec![]).await.unwrap();

    // Concurrent updater holds the row lock, uncommitted.
    let holder = db.begin().await.unwrap();
    let bump = format!("UPDATE {table} SET n = 1 WHERE id = 1");
    holder
        .raw_execute(AssertSqlSafe(&bump), vec![])
        .await
        .unwrap();
    let committer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        holder.commit().await.unwrap();
    });

    let select = format!("SELECT n FROM {table} WHERE id = 1");
    let update = format!("UPDATE {table} SET n = 2 WHERE id = 1");
    let result = db
        .transaction_with(
            TxOptions::default().isolation(IsolationLevel::RepeatableRead),
            async move |tx| {
                // Establish the snapshot before the holder commits.
                let n = tx
                    .raw_fetch_scalar_i64(AssertSqlSafe(&select), vec![])
                    .await?;
                assert_eq!(n, Some(0));
                let timed_out = tokio::time::timeout(
                    Duration::from_millis(100),
                    tx.raw_execute(AssertSqlSafe(&update), vec![]),
                )
                .await;
                assert!(timed_out.is_err(), "update must time out client-side");
                Ok(())
            },
        )
        .await;
    let err = result.unwrap_err();
    assert!(
        matches!(
            err,
            Error::UnknownOutcome { .. } | Error::SerializationFailure
        ),
        "expected UnknownOutcome (or drained 40001), got {err:?}"
    );
    assert!(!err.is_retryable() || matches!(err, Error::SerializationFailure));
    committer.await.unwrap();
    let n = db
        .raw_fetch_scalar_i64(
            AssertSqlSafe(&format!("SELECT n FROM {table} WHERE id = 1")),
            vec![],
        )
        .await
        .unwrap();
    assert_eq!(n, Some(1), "only the holder's update committed");
    drop_table(&db, &table).await;
    db.close().await;
}

/// Caught cancellation on the fetch paths (not only
/// `execute`) poisons the transaction the same way.
#[tokio::test]
async fn caught_cancellation_on_fetch_paths() {
    let Some(url) = url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    for attempt in 0..2 {
        let result = db
            .transaction_with(
                TxOptions::default().statement_timeout(Duration::from_millis(300)),
                async move |tx| {
                    let timed_out = if attempt == 0 {
                        tokio::time::timeout(
                            Duration::from_millis(50),
                            tx.raw_fetch_scalar_i64(
                                AssertSqlSafe("SELECT pg_sleep(2)::text::bigint"),
                                vec![],
                            ),
                        )
                        .await
                        .map(|_| ())
                    } else {
                        tokio::time::timeout(
                            Duration::from_millis(50),
                            tx.raw_fetch_rows(AssertSqlSafe("SELECT pg_sleep(2)"), vec![]),
                        )
                        .await
                        .map(|_| ())
                    };
                    assert!(timed_out.is_err(), "fetch must time out client-side");
                    Ok(())
                },
            )
            .await;
        let err = result.unwrap_err();
        assert!(
            matches!(err, Error::UnknownOutcome { .. } | Error::QueryTimeout),
            "attempt {attempt}: {err:?}"
        );
    }
    db.close().await;
}

/// Hand-written model for the stream drain/death tests:
/// `from_values` panics on id 13 (producer death) and
/// decode-errors on a non-integer id.
#[derive(Debug)]
struct StreamRow {
    id: i64,
    label: String,
}

impl Model for StreamRow {
    type Pk = i64;
    type New = ();
    type Update = ();

    const TABLE: TableMeta = TableMeta {
        name: "stream_rows",
        columns: &[
            ColumnMeta::with_type("id", "id", ColumnFlags::PRIMARY_KEY, ColumnType::I64),
            ColumnMeta::with_type("label", "label", ColumnFlags::NONE, ColumnType::Text),
        ],
    };

    fn values(&self) -> Vec<Value> {
        vec![Value::I64(self.id), Value::Text(self.label.clone())]
    }

    fn from_values(values: Vec<Value>) -> relora_core::Result<Self> {
        let mut values = values.into_iter();
        let id = match values.next() {
            Some(Value::I64(id)) => id,
            other => {
                return Err(Error::decode(
                    "id",
                    format!("expected i64, found {other:?}"),
                ));
            }
        };
        assert_ne!(id, 13, "producer death test row");
        let label = match values.next() {
            Some(Value::Text(label)) => label,
            other => {
                return Err(Error::decode(
                    "label",
                    format!("expected text, found {other:?}"),
                ));
            }
        };
        Ok(Self { id, label })
    }

    fn pk_value(&self) -> Value {
        Value::I64(self.id)
    }

    fn new_values(_new: &Self::New) -> Vec<(&'static str, Value)> {
        Vec::new()
    }

    fn update_values(_update: &Self::Update) -> Vec<(&'static str, Value)> {
        Vec::new()
    }
}

async fn next_stream_row(
    stream: &mut relora_core::ModelStream<'_, StreamRow>,
) -> Option<relora_core::Result<StreamRow>> {
    std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await
}

/// Regression (audit MEDIUM): a terminal decode error
/// mid-stream inside a transaction drains the statement;
/// its later server-side error aborts the transaction and
/// commit surfaces it instead of silently rolling back
/// over the consumer's caught decode error + `Ok`.
///
/// The query must genuinely stream its first row before
/// erroring (audit MEDIUM): `UNION ALL` branches execute
/// in order under `Append`, each branch projecting as it
/// produces rows. The previous shape — `ORDER BY n DESC`
/// over a projection computing `10 / n` — evaluated the
/// projection below the sort, so the division error
/// arrived before any row and the "decode error" the
/// test caught was really the server error; nothing
/// proved the drain.
#[tokio::test]
async fn tx_stream_terminal_decode_drains_and_records_abort() {
    let Some(url) = url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    let table = table_name("stream_decode");
    let vals = table_name("stream_vals");
    drop_table(&db, &table).await;
    drop_table(&db, &vals).await;
    for statement in [
        format!("CREATE TABLE {table} (id BIGINT PRIMARY KEY)"),
        format!("CREATE TABLE {vals} (id TEXT NOT NULL, n INTEGER NOT NULL)"),
        format!("INSERT INTO {vals} (id, n) VALUES ('bad', 1), ('2', 0)"),
    ] {
        db.raw_execute(AssertSqlSafe(&statement), vec![])
            .await
            .unwrap();
    }
    let insert = format!("INSERT INTO {table} (id) VALUES (1)");
    // First branch (n=1): id 'bad' streams cleanly from
    // the server and is a client-side decode error.
    // Second branch (n=0): division by zero errors
    // server-side during the producer's drain.
    let query = format!(
        "SELECT id, (10 / n)::text AS label FROM {vals} WHERE n = 1 \
         UNION ALL \
         SELECT id, (10 / n)::text AS label FROM {vals} WHERE n = 0"
    );
    let result = db
        .transaction(async move |tx| {
            tx.raw_execute(AssertSqlSafe(&insert), vec![]).await?;
            {
                let mut stream = tx.raw_fetch_stream::<StreamRow>(AssertSqlSafe(&query), vec![]);
                let first = next_stream_row(&mut stream).await;
                assert!(
                    matches!(first, Some(Err(Error::Decode { .. }))),
                    "first item must be the client-side decode error, \
                     proving row 1 streamed before the server error: {first:?}"
                );
            } // stream dropped; producer drains
            Ok(())
        })
        .await;
    let err = result.unwrap_err();
    assert!(
        matches!(
            &err,
            Error::Database(details) if details.sqlstate.as_deref() == Some("22012")
        ),
        "drained division-by-zero (22012) must surface at commit: {err:?}"
    );
    assert_eq!(
        count_rows(&db, &table).await,
        0,
        "marker insert rolled back"
    );
    drop_table(&db, &table).await;
    drop_table(&db, &vals).await;
    db.close().await;
}

/// Regression (audit MEDIUM): stream producer death
/// (panic in model mapping) inside a transaction records
/// an unknown abort; catching the terminal error item and
/// returning `Ok` errors at commit and rolls back.
#[tokio::test]
async fn tx_stream_producer_death_records_unknown_abort() {
    let Some(url) = url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    let table = table_name("stream_death");
    drop_table(&db, &table).await;
    let create = format!("CREATE TABLE {table} (id BIGINT PRIMARY KEY)");
    db.raw_execute(AssertSqlSafe(&create), vec![])
        .await
        .unwrap();
    let insert = format!("INSERT INTO {table} (id) VALUES (1)");
    let result = db
        .transaction(async move |tx| {
            tx.raw_execute(AssertSqlSafe(&insert), vec![]).await?;
            {
                let mut stream = tx.raw_fetch_stream::<StreamRow>(
                    AssertSqlSafe("SELECT 13::bigint AS id, 'x'::text AS label"),
                    vec![],
                );
                let first = next_stream_row(&mut stream).await;
                assert!(
                    matches!(first, Some(Err(Error::Database(_)))),
                    "producer death must be a terminal error item: {first:?}"
                );
            }
            Ok(())
        })
        .await;
    let err = result.unwrap_err();
    assert!(
        matches!(err, Error::UnknownOutcome { .. }),
        "expected UnknownOutcome, got {err:?}"
    );
    assert_eq!(
        count_rows(&db, &table).await,
        0,
        "marker insert rolled back"
    );
    drop_table(&db, &table).await;
    db.close().await;
}

/// Regression (audit MEDIUM): dropping a transaction
/// stream and immediately returning `Ok` — commit waits
/// for the producer's drain, which records the late
/// statement error, and commit surfaces it instead of
/// silently rolling back.
///
/// The query must genuinely stream its first row before
/// erroring (audit MEDIUM): `UNION ALL` branches execute
/// in order under `Append`, each branch projecting as it
/// produces rows. The previous shape — `ORDER BY n DESC`
/// over a projection computing `10 / n` — evaluated the
/// projection below the sort, so the division error
/// arrived before any row and no row ever streamed.
#[tokio::test]
async fn tx_stream_drop_then_commit_surfaces_drained_error() {
    let Some(url) = url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    let table = table_name("stream_drop_commit");
    let vals = table_name("stream_drop_vals");
    drop_table(&db, &table).await;
    drop_table(&db, &vals).await;
    for statement in [
        format!("CREATE TABLE {table} (id BIGINT PRIMARY KEY)"),
        format!("CREATE TABLE {vals} (id BIGINT NOT NULL, n INTEGER NOT NULL)"),
        format!("INSERT INTO {vals} (id, n) VALUES (1, 1), (2, 0)"),
    ] {
        db.raw_execute(AssertSqlSafe(&statement), vec![])
            .await
            .unwrap();
    }
    let insert = format!("INSERT INTO {table} (id) VALUES (1)");
    // First branch (n=1) streams (1, '10'); second branch
    // (n=0) errors server-side during the producer's
    // drain after the consumer drops the stream.
    let query = format!(
        "SELECT id, (10 / n)::text AS label FROM {vals} WHERE n = 1 \
         UNION ALL \
         SELECT id, (10 / n)::text AS label FROM {vals} WHERE n = 0"
    );
    let result = db
        .transaction(async move |tx| {
            tx.raw_execute(AssertSqlSafe(&insert), vec![]).await?;
            {
                let mut stream = tx.raw_fetch_stream::<StreamRow>(AssertSqlSafe(&query), vec![]);
                let first = next_stream_row(&mut stream).await;
                match first {
                    Some(Ok(row)) => {
                        assert_eq!(row.id, 1, "first row must stream cleanly");
                        assert_eq!(row.label, "10");
                    }
                    other => panic!("first row must stream cleanly: {other:?}"),
                }
            } // dropped mid-result; producer drains into the error
            Ok(())
        })
        .await;
    let err = result.unwrap_err();
    assert!(
        matches!(
            &err,
            Error::Database(details) if details.sqlstate.as_deref() == Some("22012")
        ),
        "drained division-by-zero (22012) must surface at commit: {err:?}"
    );
    assert_eq!(
        count_rows(&db, &table).await,
        0,
        "marker insert rolled back"
    );
    drop_table(&db, &table).await;
    drop_table(&db, &vals).await;
    db.close().await;
}
