//! `fetch_stream` against a real Postgres, gated by
//! `RELORA_TEST_DATABASE_URL` (no-op pass without it): many-row
//! streaming with filter/order/limit, soft-delete scopes,
//! early break releasing the only pooled connection, streaming
//! inside a transaction (including `FOR UPDATE` locking and
//! early drop), and mid-stream errors (decode and database)
//! arriving after the good rows as one terminal item.
#![cfg(feature = "postgres")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::future::poll_fn;
use std::time::Duration;

use relora::core::{AssertSqlSafe, Error, ModelStream, Value};
use relora::jiff::Timestamp;
use relora::postgres::DatabaseOptions;
use relora::{Database, Model as DeriveModel};

/// Streaming test model.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(table = "relora_p4_stream_users")]
pub struct StreamUser {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Unique-ish label.
    pub email: String,
    /// Age; doubles as the ordering key.
    pub age: i32,
    /// Creation timestamp.
    #[relora(created_at)]
    pub created_at: Timestamp,
    /// Soft-delete timestamp.
    #[relora(soft_delete)]
    pub deleted_at: Option<Timestamp>,
}

const SCHEMA: &[&str] = &[
    "DROP TABLE IF EXISTS relora_p4_stream_users",
    "CREATE TABLE relora_p4_stream_users (\
        id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, \
        email TEXT NOT NULL, \
        age INTEGER NOT NULL, \
        created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), \
        deleted_at TIMESTAMPTZ)",
];

async fn next(stream: &mut ModelStream<'_, StreamUser>) -> Option<relora::Result<StreamUser>> {
    poll_fn(|cx| stream.as_mut().poll_next(cx)).await
}

async fn collect_ok(stream: &mut ModelStream<'_, StreamUser>) -> Vec<StreamUser> {
    let mut users = Vec::new();
    while let Some(item) = next(stream).await {
        users.push(item.unwrap());
    }
    users
}

async fn raw(db: &Database, sql: &str) {
    db.raw_execute(AssertSqlSafe(sql), vec![]).await.unwrap();
}

/// Reseeds `count` live rows with ages `1..=count`.
async fn reseed(db: &Database, count: i64) {
    raw(db, "TRUNCATE relora_p4_stream_users RESTART IDENTITY").await;
    db.raw_execute(
        AssertSqlSafe(
            "INSERT INTO relora_p4_stream_users (email, age) \
             SELECT 'u' || g || '@x.io', g FROM generate_series(1, $1) g",
        ),
        vec![Value::I64(count)],
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn streaming_against_postgres() {
    let Ok(url) = std::env::var("RELORA_TEST_DATABASE_URL") else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    // One connection: early-break and lock scenarios prove the
    // stream releases / holds exactly that connection.
    let db = Database::connect_with(
        &url,
        DatabaseOptions {
            max_connections: 1,
            acquire_timeout: Duration::from_secs(10),
            ..DatabaseOptions::default()
        },
    )
    .await
    .unwrap();
    for statement in SCHEMA {
        raw(&db, statement).await;
    }
    let result = run(&db).await;
    raw(&db, "DROP TABLE IF EXISTS relora_p4_stream_users").await;
    db.close().await;
    result.unwrap();
}

async fn run(db: &Database) -> relora::Result<()> {
    many_rows_and_scopes(db).await?;
    early_break_and_transaction(db).await?;
    locking(db).await?;
    mid_stream_errors(db).await?;
    drop_while_waiting_for_pool(db).await
}

/// Regression (audit MEDIUM): dropping a stream while its
/// producer waits for the only pooled connection must not
/// wedge the pool — the producer observes the closed
/// channel during the acquire wait and exits, so after the
/// holder releases, queries proceed immediately.
async fn drop_while_waiting_for_pool(db: &Database) -> relora::Result<()> {
    reseed(db, 10).await;
    let tx = db.begin().await?;
    let mut stream = StreamUser::query().fetch_stream(db)?;
    // Poll once: spawns the producer, which now waits for
    // the pool (the transaction holds the only connection).
    let waker = std::task::Waker::noop();
    let mut cx = std::task::Context::from_waker(waker);
    assert!(matches!(
        stream.as_mut().poll_next(&mut cx),
        std::task::Poll::Pending
    ));
    drop(stream);
    tx.rollback().await?;
    // Pool is usable right away (acquire_timeout is 10s; a
    // wedged producer holding the connection would stall
    // this well past the assert's patience in CI).
    let count = tokio::time::timeout(Duration::from_secs(5), StreamUser::query().count(db))
        .await
        .expect("pool wedged after dropping stream during acquire wait")?;
    assert_eq!(count, 10);
    Ok(())
}

async fn many_rows_and_scopes(db: &Database) -> relora::Result<()> {
    // Many rows, streamed one at a time: count and checksum
    // without ever collecting the result set.
    reseed(db, 1_000).await;
    let mut stream = StreamUser::query()
        .filter(StreamUser::AGE.ge(101))
        .order_by(StreamUser::AGE.asc())
        .fetch_stream(db)?;
    let mut count = 0_i64;
    let mut age_sum = 0_i64;
    let mut first_age = None;
    let mut last_age = 0;
    while let Some(item) = next(&mut stream).await {
        let user = item?;
        count += 1;
        age_sum += i64::from(user.age);
        first_age.get_or_insert(user.age);
        last_age = user.age;
    }
    assert_eq!(count, 900);
    assert_eq!(first_age, Some(101), "filter + order respected");
    assert_eq!(last_age, 1_000);
    assert_eq!(age_sum, (101..=1_000_i64).sum::<i64>());

    // Limit + descending order.
    let mut stream = StreamUser::query()
        .order_by(StreamUser::AGE.desc())
        .limit(3)
        .fetch_stream(db)?;
    let ages: Vec<i32> = collect_ok(&mut stream)
        .await
        .iter()
        .map(|u| u.age)
        .collect();
    assert_eq!(ages, vec![1_000, 999, 998]);

    // Soft-delete scopes.
    raw(
        db,
        "UPDATE relora_p4_stream_users SET deleted_at = NOW() WHERE age <= 10",
    )
    .await;
    let mut stream = StreamUser::query().fetch_stream(db)?;
    assert_eq!(
        collect_ok(&mut stream).await.len(),
        990,
        "default excludes trashed"
    );
    let mut stream = StreamUser::query().with_trashed().fetch_stream(db)?;
    assert_eq!(collect_ok(&mut stream).await.len(), 1_000, "with_trashed");
    let mut stream = StreamUser::query()
        .only_trashed()
        .order_by(StreamUser::AGE.asc())
        .fetch_stream(db)?;
    let trashed = collect_ok(&mut stream).await;
    assert_eq!(trashed.len(), 10, "only_trashed");
    assert!(trashed.iter().all(|user| user.deleted_at.is_some()));

    Ok(())
}

async fn early_break_and_transaction(db: &Database) -> relora::Result<()> {
    // Early break releases the only pooled connection: the next
    // query completes instead of waiting for acquire timeout.
    let mut stream = StreamUser::query()
        .order_by(StreamUser::AGE.asc())
        .fetch_stream(db)?;
    for expected_age in 11..=13 {
        assert_eq!(next(&mut stream).await.unwrap()?.age, expected_age);
    }
    drop(stream);
    let count = tokio::time::timeout(Duration::from_secs(10), StreamUser::query().count(db))
        .await
        .expect("pool usable after early drop")?;
    assert_eq!(count, 990);

    // Transaction stream: sees uncommitted rows, early drop
    // leaves the transaction usable, rollback discards.
    let tx = db.begin().await?;
    tx.raw_execute(
        AssertSqlSafe("INSERT INTO relora_p4_stream_users (email, age) VALUES ('tx@x.io', 5000)"),
        vec![],
    )
    .await?;
    let mut stream = StreamUser::query()
        .filter(StreamUser::AGE.ge(5_000))
        .fetch_stream(&tx)?;
    assert_eq!(next(&mut stream).await.unwrap()?.email, "tx@x.io");
    drop(stream);
    assert_eq!(
        StreamUser::query()
            .filter(StreamUser::AGE.ge(5_000))
            .count(&tx)
            .await?,
        1,
        "transaction usable after early stream drop"
    );
    tx.rollback().await?;
    assert_eq!(
        StreamUser::query()
            .filter(StreamUser::AGE.ge(5_000))
            .count(db)
            .await?,
        0,
        "rolled back"
    );

    Ok(())
}

async fn locking(db: &Database) -> relora::Result<()> {
    // Locking: a FOR UPDATE stream inside a transaction holds
    // the row lock after early drop, until the transaction ends.
    reseed(db, 10).await;
    let tx = db.begin().await?;
    let mut stream = StreamUser::query()
        .order_by(StreamUser::AGE.asc())
        .for_update()
        .fetch_stream(&tx)?;
    let locked_id = next(&mut stream).await.unwrap()?.id;
    drop(stream);
    // A second transaction cannot lock that row NOWAIT. It needs
    // its own connection, so use a separate pool.
    let url = std::env::var("RELORA_TEST_DATABASE_URL").unwrap();
    let db2 = Database::connect(&url).await?;
    let tx2 = db2.begin().await?;
    let err = tx2
        .raw_execute(
            AssertSqlSafe("SELECT id FROM relora_p4_stream_users WHERE id = $1 FOR UPDATE NOWAIT"),
            vec![Value::I64(locked_id)],
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::LockTimeout),
        "row locked by streaming tx: {err:?}"
    );
    tx2.rollback().await?;
    tx.rollback().await?;
    // Lock released with the transaction.
    let tx2 = db2.begin().await?;
    tx2.raw_execute(
        AssertSqlSafe("SELECT id FROM relora_p4_stream_users WHERE id = $1 FOR UPDATE NOWAIT"),
        vec![Value::I64(locked_id)],
    )
    .await?;
    tx2.rollback().await?;
    db2.close().await;

    Ok(())
}

async fn mid_stream_errors(db: &Database) -> relora::Result<()> {
    // Mid-stream decode error: good rows first, then one
    // terminal Err, then None. TIMESTAMPTZ 'infinity' has no
    // jiff representation.
    reseed(db, 10).await;
    raw(
        db,
        "UPDATE relora_p4_stream_users SET created_at = 'infinity' WHERE age = 6",
    )
    .await;
    let mut stream = StreamUser::query()
        .order_by(StreamUser::AGE.asc())
        .fetch_stream(db)?;
    let mut ok_ages = Vec::new();
    let mut terminal = None;
    while let Some(item) = next(&mut stream).await {
        match item {
            Ok(user) => ok_ages.push(user.age),
            Err(error) => terminal = Some(error),
        }
    }
    assert_eq!(ok_ages, vec![1, 2, 3, 4, 5], "rows before the bad one");
    let err = terminal.expect("terminal decode error");
    assert!(matches!(err, Error::Decode { .. }), "{err:?}");
    assert!(next(&mut stream).await.is_none(), "ends after error");

    // Mid-stream database error via raw stream: division by
    // zero on the third row.
    reseed(db, 10).await;
    // ORDER BY id (= age order after reseed): ORDER BY age
    // would sort by the computed output column and evaluate
    // the division for every row before sending any.
    let mut stream = db.raw_fetch_stream::<StreamUser>(
        AssertSqlSafe(
            "SELECT id, email, (100 / (age - 3))::int AS age, created_at, deleted_at \
             FROM relora_p4_stream_users ORDER BY id ASC",
        ),
        vec![],
    );
    assert_eq!(next(&mut stream).await.unwrap()?.age, -50);
    assert_eq!(next(&mut stream).await.unwrap()?.age, -100);
    let err = next(&mut stream).await.unwrap().unwrap_err();
    assert!(matches!(err, Error::Database { .. }), "{err:?}");
    assert!(next(&mut stream).await.is_none(), "ends after error");
    // Pool still usable after a mid-stream error.
    assert_eq!(StreamUser::query().count(db).await?, 10);

    // Regression (audit CRITICAL): a mid-stream database
    // error inside a transaction, caught by the closure,
    // still aborts the transaction — commit returns the
    // error instead of Ok.
    reseed(db, 10).await;
    let result = db
        .transaction(async |tx| {
            let mut stream = tx.raw_fetch_stream::<StreamUser>(
                AssertSqlSafe(
                    "SELECT id, email, (100 / (age - 3))::int AS age, \
                     created_at, deleted_at \
                     FROM relora_p4_stream_users ORDER BY id ASC",
                ),
                vec![],
            );
            let mut saw_error = false;
            while let Some(item) = next(&mut stream).await {
                if item.is_err() {
                    saw_error = true;
                }
            }
            assert!(saw_error, "division by zero must surface");
            drop(stream);
            Ok(())
        })
        .await;
    assert!(matches!(result, Err(Error::Database { .. })), "{result:?}");

    Ok(())
}
