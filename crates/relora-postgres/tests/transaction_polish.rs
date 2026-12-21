//! Phase 4.1 transaction polish integration tests against a real
//! Postgres, gated by `RELORA_TEST_DATABASE_URL` (no-op pass
//! without it; CI provides a database): serialization/deadlock
//! retry. Timeout and cancellation tests live in
//! `transaction_timeout_cancel.rs`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use relora_core::{AssertSqlSafe, Error, Value};
use relora_postgres::{Database, IsolationLevel, RetryOptions, TxOptions};

fn url() -> Option<String> {
    let url = std::env::var("RELORA_TEST_DATABASE_URL").ok()?;
    Some(url)
}

fn table_name(suffix: &str) -> String {
    format!("relora_tx_polish_{suffix}_{}", std::process::id())
}

async fn create_counter(db: &Database, table: &str) {
    let create = format!("CREATE TABLE {table} (id BIGINT PRIMARY KEY, n BIGINT NOT NULL)");
    db.raw_execute(AssertSqlSafe(&create), vec![])
        .await
        .unwrap();
    let insert = format!("INSERT INTO {table} (id, n) VALUES (1, 0), (2, 0)");
    db.raw_execute(AssertSqlSafe(&insert), vec![])
        .await
        .unwrap();
}

async fn drop_table(db: &Database, table: &str) {
    let drop = format!("DROP TABLE IF EXISTS {table}");
    db.raw_execute(AssertSqlSafe(&drop), vec![]).await.unwrap();
}

/// A real serialization conflict (REPEATABLE READ, concurrent
/// update of a row read in the snapshot) retries the whole
/// transaction and succeeds on the second attempt, re-reading
/// fresh state.
#[tokio::test]
async fn retry_recovers_from_serialization_conflict() {
    let Some(url) = url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    let table = table_name("retry");
    create_counter(&db, &table).await;

    let attempts = Arc::new(AtomicU32::new(0));
    let closure_attempts = Arc::clone(&attempts);
    let closure_db = db.clone();
    let closure_table = table.clone();
    let result = db
        .transaction_with_retry(
            TxOptions::default().isolation(IsolationLevel::RepeatableRead),
            RetryOptions {
                max_attempts: 3,
                initial_backoff: Duration::ZERO,
                max_backoff: Duration::ZERO,
            },
            async move |tx| {
                let attempt = closure_attempts.fetch_add(1, Ordering::SeqCst) + 1;
                let db = closure_db.clone();
                let table = closure_table.clone();
                let select = format!("SELECT n FROM {table} WHERE id = 1");
                let n = tx
                    .raw_fetch_scalar_i64(AssertSqlSafe(&select), vec![])
                    .await?
                    .unwrap_or_default();
                if attempt == 1 {
                    // Concurrent committed update after our
                    // snapshot: our UPDATE below must fail 40001.
                    let bump = format!("UPDATE {table} SET n = n + 1 WHERE id = 1");
                    db.raw_execute(AssertSqlSafe(&bump), vec![]).await?;
                }
                let update = format!("UPDATE {table} SET n = $1 WHERE id = 1");
                tx.raw_execute(AssertSqlSafe(&update), vec![Value::I64(n + 10)])
                    .await?;
                Ok(n)
            },
        )
        .await;

    assert_eq!(result.unwrap(), 1, "second attempt re-reads fresh state");
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    let select = format!("SELECT n FROM {table} WHERE id = 1");
    let final_n = db
        .raw_fetch_scalar_i64(AssertSqlSafe(&select), vec![])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(final_n, 11, "concurrent bump kept, retry applied on top");

    drop_table(&db, &table).await;
    db.close().await;
}

/// Exhaustion propagates the last error; non-40001/40P01 errors
/// and invalid options never retry.
#[tokio::test]
async fn retry_exhaustion_and_non_retryable_errors() {
    let Some(url) = url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    let no_backoff = RetryOptions {
        max_attempts: 3,
        initial_backoff: Duration::ZERO,
        max_backoff: Duration::ZERO,
    };

    // Always-conflicting closure exhausts the bound.
    let attempts = Arc::new(AtomicU32::new(0));
    let closure_attempts = Arc::clone(&attempts);
    let err = db
        .transaction_retry(no_backoff, async move |_tx| {
            closure_attempts.fetch_add(1, Ordering::SeqCst);
            Err::<(), _>(Error::SerializationFailure)
        })
        .await
        .unwrap_err();
    assert!(matches!(err, Error::SerializationFailure), "{err:?}");
    assert_eq!(attempts.load(Ordering::SeqCst), 3);

    // Deadlock also retries (classification; real 40P01 mapping
    // is covered by the deadlock test below).
    let attempts = Arc::new(AtomicU32::new(0));
    let closure_attempts = Arc::clone(&attempts);
    let value = db
        .transaction_retry(no_backoff, async move |_tx| {
            let attempt = closure_attempts.fetch_add(1, Ordering::SeqCst) + 1;
            if attempt < 3 {
                Err(Error::Deadlock)
            } else {
                Ok(attempt)
            }
        })
        .await
        .unwrap();
    assert_eq!(value, 3);

    // Other errors propagate on the first attempt.
    let attempts = Arc::new(AtomicU32::new(0));
    let closure_attempts = Arc::clone(&attempts);
    let err = db
        .transaction_retry(no_backoff, async move |_tx| {
            closure_attempts.fetch_add(1, Ordering::SeqCst);
            Err::<(), _>(Error::QueryTimeout)
        })
        .await
        .unwrap_err();
    assert!(matches!(err, Error::QueryTimeout), "{err:?}");
    assert_eq!(attempts.load(Ordering::SeqCst), 1);

    // max_attempts = 1 disables retrying.
    let attempts = Arc::new(AtomicU32::new(0));
    let closure_attempts = Arc::clone(&attempts);
    let err = db
        .transaction_retry(RetryOptions::default().max_attempts(1), async move |_tx| {
            closure_attempts.fetch_add(1, Ordering::SeqCst);
            Err::<(), _>(Error::Deadlock)
        })
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Deadlock), "{err:?}");
    assert_eq!(attempts.load(Ordering::SeqCst), 1);

    // Invalid options fail before any attempt.
    let attempts = Arc::new(AtomicU32::new(0));
    let closure_attempts = Arc::clone(&attempts);
    let err = db
        .transaction_retry(RetryOptions::default().max_attempts(0), async move |_tx| {
            closure_attempts.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidConfig { .. }), "{err:?}");
    assert_eq!(attempts.load(Ordering::SeqCst), 0);

    db.close().await;
}

/// Two transactions locking rows in opposite order: exactly one
/// is aborted with `Error::Deadlock` (40P01), the other commits.
#[tokio::test]
async fn deadlock_maps_to_typed_error() {
    let Some(url) = url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    let table = table_name("deadlock");
    create_counter(&db, &table).await;

    let tx_a = db.begin().await.unwrap();
    let tx_b = db.begin().await.unwrap();
    let lock = |id: i64| format!("UPDATE {table} SET n = n + 1 WHERE id = {id}");
    tx_a.raw_execute(AssertSqlSafe(&lock(1)), vec![])
        .await
        .unwrap();
    tx_b.raw_execute(AssertSqlSafe(&lock(2)), vec![])
        .await
        .unwrap();

    let lock_a = lock(2);
    let task_a = tokio::spawn(async move {
        tx_a.raw_execute(AssertSqlSafe(&lock_a), vec![]).await?;
        tx_a.commit().await
    });
    let lock_b = lock(1);
    let task_b = tokio::spawn(async move {
        tx_b.raw_execute(AssertSqlSafe(&lock_b), vec![]).await?;
        tx_b.commit().await
    });
    let (result_a, result_b) = tokio::join!(task_a, task_b);
    let results = [result_a.unwrap(), result_b.unwrap()];
    let deadlocks = results
        .iter()
        .filter(|result| matches!(result, Err(Error::Deadlock)))
        .count();
    let commits = results.iter().filter(|result| result.is_ok()).count();
    assert_eq!(deadlocks, 1, "exactly one deadlock victim: {results:?}");
    assert_eq!(commits, 1, "the other transaction commits: {results:?}");

    drop_table(&db, &table).await;
    db.close().await;
}

/// Regression (audit CRITICAL): catching a statement error
/// inside a transaction closure and returning `Ok` must not
/// report success — Postgres aborted the transaction, so
/// commit rolls back and returns the original error.
#[tokio::test]
async fn caught_statement_error_does_not_commit() {
    let Some(url) = url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    let table = table_name("caught");
    create_counter(&db, &table).await;

    let closure_table = table.clone();
    let result = db
        .transaction(async move |tx| {
            let insert = format!("INSERT INTO {closure_table} (id, n) VALUES (3, 30)");
            tx.raw_execute(AssertSqlSafe(&insert), vec![]).await?;
            // Duplicate PK: caught and swallowed.
            let dup = format!("INSERT INTO {closure_table} (id, n) VALUES (1, 99)");
            let caught = tx.raw_execute(AssertSqlSafe(&dup), vec![]).await;
            assert!(caught.is_err(), "duplicate PK must error");
            Ok(())
        })
        .await;
    let err = result.unwrap_err();
    assert!(err.is_unique_violation(), "{err:?}");
    // The earlier insert rolled back with the transaction.
    let select = format!("SELECT COUNT(*) FROM {table} WHERE id = 3");
    assert_eq!(
        db.raw_fetch_scalar_i64(AssertSqlSafe(&select), vec![])
            .await
            .unwrap(),
        Some(0),
        "caught-error transaction must roll back, not commit"
    );

    // Manual form: commit after a caught error errors the
    // same way; explicit rollback after an error is Ok.
    let tx = db.begin().await.unwrap();
    let dup = format!("INSERT INTO {table} (id, n) VALUES (1, 99)");
    assert!(tx.raw_execute(AssertSqlSafe(&dup), vec![]).await.is_err());
    let err = tx.commit().await.unwrap_err();
    assert!(err.is_unique_violation(), "{err:?}");

    let tx = db.begin().await.unwrap();
    assert!(tx.raw_execute(AssertSqlSafe(&dup), vec![]).await.is_err());
    tx.rollback().await.unwrap();

    drop_table(&db, &table).await;
    db.close().await;
}

/// Regression (audit CRITICAL): savepoint recovery. An error
/// inside a savepoint — whether propagated or caught by the
/// savepoint closure — rolls back to the savepoint and the
/// outer transaction commits its other work. An error
/// *outside* a savepoint cannot be recovered by opening one
/// afterwards.
#[tokio::test]
async fn savepoint_recovers_from_statement_error() {
    let Some(url) = url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    let table = table_name("savepoint");
    create_counter(&db, &table).await;

    let closure_table = table.clone();
    db.transaction(async move |tx| {
        // Caught inside the savepoint closure, Ok returned:
        // savepoint surfaces the error, outer tx recovers.
        let inner_table = closure_table.clone();
        let savepoint_result = tx
            .savepoint(async move |tx| {
                let insert = format!("INSERT INTO {inner_table} (id, n) VALUES (3, 30)");
                tx.raw_execute(AssertSqlSafe(&insert), vec![]).await?;
                let dup = format!("INSERT INTO {inner_table} (id, n) VALUES (1, 99)");
                let _ = tx.raw_execute(AssertSqlSafe(&dup), vec![]).await;
                Ok(())
            })
            .await;
        assert!(
            savepoint_result.unwrap_err().is_unique_violation(),
            "savepoint must surface the caught error"
        );
        // Outer transaction is usable again.
        let insert = format!("INSERT INTO {closure_table} (id, n) VALUES (4, 40)");
        tx.raw_execute(AssertSqlSafe(&insert), vec![]).await?;

        // Propagated error through a savepoint also recovers.
        let inner_table = closure_table.clone();
        let savepoint_result = tx
            .savepoint(async move |tx| {
                let dup = format!("INSERT INTO {inner_table} (id, n) VALUES (1, 99)");
                tx.raw_execute(AssertSqlSafe(&dup), vec![]).await?;
                Ok(())
            })
            .await;
        assert!(savepoint_result.is_err());
        let insert = format!("INSERT INTO {closure_table} (id, n) VALUES (5, 50)");
        tx.raw_execute(AssertSqlSafe(&insert), vec![]).await?;
        Ok(())
    })
    .await
    .unwrap();

    let ids = format!("SELECT COUNT(*) FROM {table} WHERE id IN (4, 5)");
    assert_eq!(
        db.raw_fetch_scalar_i64(AssertSqlSafe(&ids), vec![])
            .await
            .unwrap(),
        Some(2),
        "outer work commits"
    );
    let rolled = format!("SELECT COUNT(*) FROM {table} WHERE id = 3");
    assert_eq!(
        db.raw_fetch_scalar_i64(AssertSqlSafe(&rolled), vec![])
            .await
            .unwrap(),
        Some(0),
        "savepoint work rolled back"
    );

    // Error outside any savepoint: opening one afterwards
    // cannot recover; commit returns the original error.
    let closure_table = table.clone();
    let result = db
        .transaction(async move |tx| {
            let dup = format!("INSERT INTO {closure_table} (id, n) VALUES (1, 99)");
            let _ = tx.raw_execute(AssertSqlSafe(&dup), vec![]).await;
            let savepoint_result = tx.savepoint(async |_tx| Ok(())).await;
            assert!(savepoint_result.is_err(), "SAVEPOINT in aborted tx fails");
            Ok(())
        })
        .await;
    assert!(result.unwrap_err().is_unique_violation());

    drop_table(&db, &table).await;
    db.close().await;
}

/// Regression (audit CRITICAL): a serialization failure
/// caught inside the closure still triggers whole-transaction
/// retry (commit surfaces it as `SerializationFailure`).
#[tokio::test]
async fn caught_serialization_failure_still_retries() {
    let Some(url) = url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    let table = table_name("caught_retry");
    create_counter(&db, &table).await;

    let attempts = Arc::new(AtomicU32::new(0));
    let closure_attempts = Arc::clone(&attempts);
    let closure_db = db.clone();
    let closure_table = table.clone();
    let result = db
        .transaction_with_retry(
            TxOptions::default().isolation(IsolationLevel::RepeatableRead),
            RetryOptions {
                max_attempts: 3,
                initial_backoff: Duration::ZERO,
                max_backoff: Duration::ZERO,
            },
            async move |tx| {
                let attempt = closure_attempts.fetch_add(1, Ordering::SeqCst) + 1;
                let db = closure_db.clone();
                let table = closure_table.clone();
                let select = format!("SELECT n FROM {table} WHERE id = 1");
                let n = tx
                    .raw_fetch_scalar_i64(AssertSqlSafe(&select), vec![])
                    .await?
                    .unwrap_or_default();
                if attempt == 1 {
                    let bump = format!("UPDATE {table} SET n = n + 1 WHERE id = 1");
                    db.raw_execute(AssertSqlSafe(&bump), vec![]).await?;
                }
                let update = format!("UPDATE {table} SET n = $1 WHERE id = 1");
                // Caught and swallowed on purpose: on attempt
                // 1 this fails 40001, and retry must still
                // happen via the commit path.
                let _ = tx
                    .raw_execute(AssertSqlSafe(&update), vec![Value::I64(n + 10)])
                    .await;
                Ok(attempt)
            },
        )
        .await;
    assert_eq!(result.unwrap(), 2, "caught 40001 retried the whole tx");
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    let select = format!("SELECT n FROM {table} WHERE id = 1");
    assert_eq!(
        db.raw_fetch_scalar_i64(AssertSqlSafe(&select), vec![])
            .await
            .unwrap(),
        Some(11)
    );

    drop_table(&db, &table).await;
    db.close().await;
}
