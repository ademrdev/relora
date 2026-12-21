//! Audit11 M1 + audit12 M1/M2: shared-cache in-memory
//! lock contention.
//!
//! Table/schema locks on a shared-cache in-memory
//! database return `SQLITE_LOCKED_SHAREDCACHE`
//! immediately — SQLite's busy handler (and thus the
//! `busy_timeout` set from `lock_timeout`) does not
//! cover them. Entry (acquire, detection, keepalive,
//! reset, `BEGIN IMMEDIATE`), status, lock re-acquire,
//! and transactional migrations must therefore wait
//! out contention until `lock_timeout` and then
//! surface `Error::LockTimeout`, never an instant
//! cryptic database error and never a hang. Every
//! contended call below is wrapped in a hard timeout
//! so a regression fails instead of hanging the suite.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(feature = "sqlite")]

use std::time::{Duration, Instant};

use relora_migrate::{Error, Migration, Migrator, MigratorOptions};
use sqlx::sqlite::SqlitePoolOptions;
use sqlx::{AssertSqlSafe, SqlitePool};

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
             author_id INTEGER NOT NULL REFERENCES users(id));",
            "DROP TABLE posts;",
        ),
    ]
}

fn migrator_with(lock_timeout: Duration) -> Migrator {
    Migrator::new(two_migrations())
        .unwrap()
        .with_options(MigratorOptions {
            lock_timeout,
            ..MigratorOptions::default()
        })
}

async fn memory_pool(max_connections: u32) -> SqlitePool {
    SqlitePoolOptions::new()
        .max_connections(max_connections)
        // Long pool acquire timeout: entry must be bounded
        // by lock_timeout, not by this.
        .acquire_timeout(Duration::from_secs(30))
        .connect("sqlite::memory:")
        .await
        .unwrap()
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

/// Holds the schema lock: an open write transaction with
/// uncommitted DDL blocks every other connection's
/// reset/`BEGIN IMMEDIATE`/tracking read with instant
/// `SQLITE_LOCKED` on shared cache.
async fn hold_schema_lock(pool: &SqlitePool) -> sqlx::pool::PoolConnection<sqlx::Sqlite> {
    let mut holder = pool.acquire().await.unwrap();
    sqlx::raw_sql(AssertSqlSafe(
        "BEGIN IMMEDIATE; CREATE TABLE holder_t (id INTEGER); INSERT INTO holder_t VALUES (1);",
    ))
    .execute(&mut *holder)
    .await
    .unwrap();
    holder
}

async fn release(mut holder: sqlx::pool::PoolConnection<sqlx::Sqlite>) {
    sqlx::raw_sql(AssertSqlSafe("ROLLBACK"))
        .execute(&mut *holder)
        .await
        .unwrap();
    drop(holder);
}

/// In-memory contention: run/revert/repair/status wait
/// `lock_timeout`, then `LockTimeout`; after release
/// the same calls succeed. Before the fix, entry reset
/// failed instantly with a cryptic database error
/// (`lock_timeout` not honored).
#[tokio::test]
async fn in_memory_lock_contention_waits_then_lock_timeout() {
    let pool = memory_pool(4).await;
    let migrator = migrator_with(Duration::from_millis(250));
    let holder = hold_schema_lock(&pool).await;

    for (label, result) in [
        (
            "run",
            tokio::time::timeout(Duration::from_secs(10), migrator.run_sqlite(&pool))
                .await
                .unwrap()
                .map(|_| ()),
        ),
        (
            "revert",
            tokio::time::timeout(Duration::from_secs(10), migrator.revert_sqlite(&pool, 1))
                .await
                .unwrap()
                .map(|_| ()),
        ),
        (
            "repair",
            tokio::time::timeout(
                Duration::from_secs(10),
                migrator.repair_sqlite(&pool, None, "audit11"),
            )
            .await
            .unwrap()
            .map(|_| ()),
        ),
        (
            "status",
            tokio::time::timeout(Duration::from_secs(10), migrator.status_sqlite(&pool))
                .await
                .unwrap()
                .map(|_| ()),
        ),
    ] {
        let err = result.unwrap_err();
        assert!(
            matches!(err, Error::LockTimeout { timeout_ms: 250 }),
            "{label}: {err:?}"
        );
    }

    // Elapsed wait is the configured timeout, not instant.
    let started = Instant::now();
    let err = tokio::time::timeout(Duration::from_secs(10), migrator.run_sqlite(&pool))
        .await
        .unwrap()
        .unwrap_err();
    assert!(matches!(err, Error::LockTimeout { .. }), "{err:?}");
    assert!(
        started.elapsed() >= Duration::from_millis(200),
        "entry did not wait lock_timeout: {:?}",
        started.elapsed()
    );
    assert!(started.elapsed() < Duration::from_secs(5));

    release(holder).await;
    // Generous timeout for the success leg: the 250ms
    // deadline above is the contention assertion, and
    // reusing it here would flake under parallel load.
    let report = tokio::time::timeout(
        Duration::from_secs(10),
        migrator_with(Duration::from_secs(10)).run_sqlite(&pool),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(report.applied.len(), 2);
    assert!(table_exists(&pool, "users").await);
    assert!(!table_exists(&pool, "holder_t").await);
}

/// Contention that clears inside `lock_timeout` is
/// waited out: the run succeeds instead of failing
/// instantly on `SQLITE_LOCKED`.
#[tokio::test]
async fn in_memory_lock_released_within_timeout_run_succeeds() {
    let pool = memory_pool(4).await;
    let migrator = migrator_with(Duration::from_secs(10));
    let holder = hold_schema_lock(&pool).await;
    let releaser = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        release(holder).await;
    });
    let report = tokio::time::timeout(Duration::from_secs(10), migrator.run_sqlite(&pool))
        .await
        .unwrap()
        .unwrap();
    releaser.await.unwrap();
    assert_eq!(report.applied.len(), 2);
    assert!(table_exists(&pool, "posts").await);
}

/// A reader holding a table the migration touches:
/// `BEGIN IMMEDIATE` succeeds, the migration SQL hits
/// `SQLITE_LOCKED` inside its savepoint, and the runner
/// waits out `lock_timeout` (retrying the rolled-back
/// migration) before surfacing `LockTimeout`.
#[tokio::test]
async fn reader_lock_on_migration_table_waits_then_lock_timeout() {
    let pool = memory_pool(4).await;
    sqlx::raw_sql(AssertSqlSafe(
        "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT NOT NULL); \
         INSERT INTO users VALUES (1, 'a@example.com');",
    ))
    .execute(&pool)
    .await
    .unwrap();
    // Reader transaction holding a read lock on `users`.
    let mut reader = pool.acquire().await.unwrap();
    sqlx::raw_sql(AssertSqlSafe("BEGIN"))
        .execute(&mut *reader)
        .await
        .unwrap();
    let _rows: Vec<(i64, String)> = sqlx::query_as("SELECT * FROM users")
        .fetch_all(&mut *reader)
        .await
        .unwrap();
    // Migration inserting into the read-locked table.
    let migrator = Migrator::new(vec![migration(
        20_261_221_000_001,
        "seed_user",
        "INSERT INTO users VALUES (2, 'b@example.com');",
        "DELETE FROM users WHERE id = 2;",
    )])
    .unwrap()
    .with_options(MigratorOptions {
        lock_timeout: Duration::from_millis(250),
        ..MigratorOptions::default()
    });
    let started = Instant::now();
    let err = tokio::time::timeout(Duration::from_secs(10), migrator.run_sqlite(&pool))
        .await
        .unwrap()
        .unwrap_err();
    assert!(
        matches!(err, Error::LockTimeout { timeout_ms: 250 }),
        "{err:?}"
    );
    assert!(started.elapsed() >= Duration::from_millis(200));
    assert!(started.elapsed() < Duration::from_secs(5));

    sqlx::raw_sql(AssertSqlSafe("ROLLBACK"))
        .execute(&mut *reader)
        .await
        .unwrap();
    drop(reader);
    let migrator = migrator.with_options(MigratorOptions {
        lock_timeout: Duration::from_secs(10),
        ..MigratorOptions::default()
    });
    let report = tokio::time::timeout(Duration::from_secs(10), migrator.run_sqlite(&pool))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(report.applied.len(), 1);
}

/// Warms the pool to `n` idle connections. The
/// concurrent-migrators gate needs pre-existing
/// connections: opening a fresh connection while the
/// holder holds the schema lock fails its connect
/// pragmas with `SQLITE_LOCKED`, so migrators gated
/// behind the holder must check out idle connections.
async fn warm_pool(pool: &SqlitePool, n: usize) {
    let mut conns = Vec::new();
    for _ in 0..n {
        conns.push(pool.acquire().await.unwrap());
    }
    drop(conns);
    // Connection return to the idle queue is async.
    tokio::time::timeout(Duration::from_secs(10), async {
        while pool.num_idle() != n {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
}

/// Waits until no pooled connection is idle: with the
/// holder gating entry, that means the spawned
/// migrators have checked out their runners and/or
/// drained the spare idle connections (audit12 M1) and
/// are waiting in entry — releasing the holder then
/// starts a genuine race for the write lock.
async fn wait_until_no_idle(pool: &SqlitePool) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while pool.num_idle() != 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
}

/// Concurrent migrators on one in-memory database,
/// gated behind a holder's schema lock and released
/// together (audit12 M2). The previous sync — polling
/// `pool.size() >= 1 && pool.num_idle() == 0`, then
/// asserting the first migrator applied 1 and the
/// second 0 / `LockTimeout` — flaked: that condition
/// fires as soon as the first migrator checks out its
/// runner, before `BEGIN IMMEDIATE`, so the second
/// could win the lock, steal the keepalive slot, or
/// (under parallel load) only start after the first
/// had already committed. Now both migrators are
/// waiting in entry when the holder releases, the
/// winner is whichever races ahead, and applied counts
/// are asserted as the set {0, 1} in both legs:
/// exactly one migrator applies the migration and the
/// other applies nothing or surfaces `LockTimeout`
/// (then a retry applies nothing) — never a cryptic
/// error, a double-apply, or a hang, in any
/// interleaving.
#[tokio::test]
async fn concurrent_migrators_serialize_or_lock_timeout() {
    // Slow migration (~hundreds of milliseconds) so the
    // losing migrator genuinely contends with the
    // winner's run, not just its entry.
    fn with_timeout(lock_timeout: Duration) -> Migrator {
        Migrator::new(vec![migration(
            20_261_221_000_001,
            "slow_seed",
            "CREATE TABLE seed (x INTEGER); \
             INSERT INTO seed WITH RECURSIVE r(x) AS \
               (SELECT 1 UNION ALL SELECT x + 1 FROM r WHERE x < 1000000) \
             SELECT x FROM r;",
            "DROP TABLE seed;",
        )])
        .unwrap()
        .with_options(MigratorOptions {
            lock_timeout,
            ..MigratorOptions::default()
        })
    }
    fn spawn_migrator(
        pool: &SqlitePool,
        lock_timeout: Duration,
    ) -> tokio::task::JoinHandle<Result<relora_migrate::RunReport, Error>> {
        let pool = pool.clone();
        tokio::spawn(async move { with_timeout(lock_timeout).run_sqlite(&pool).await })
    }

    // Generous timeouts: both migrators succeed, one
    // applies the migration, the other waits and then
    // sees it applied. Pool of 5, warmed: holder, two
    // runners, two keepalive spares.
    let pool = memory_pool(5).await;
    warm_pool(&pool, 5).await;
    let holder = hold_schema_lock(&pool).await;
    let first = spawn_migrator(&pool, Duration::from_secs(30));
    let second = spawn_migrator(&pool, Duration::from_secs(30));
    wait_until_no_idle(&pool).await;
    release(holder).await;
    let first = tokio::time::timeout(Duration::from_secs(15), first)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let second = tokio::time::timeout(Duration::from_secs(15), second)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let mut counts = vec![first.applied.len(), second.applied.len()];
    counts.sort_unstable();
    assert_eq!(counts, vec![0, 1]);
    assert!(table_exists(&pool, "seed").await);

    // Short timeout on one migrator: it either wins the
    // race and applies the migration (the generous one
    // then waits and applies 0), waits out the winner
    // within its deadline and applies 0, or surfaces
    // `LockTimeout` — behind the holder gate, at entry
    // against the winner, or waiting for a connection —
    // in which case a retry after the winner commits
    // applies 0. Every interleaving gives counts {0, 1}.
    let pool = memory_pool(5).await;
    warm_pool(&pool, 5).await;
    let holder = hold_schema_lock(&pool).await;
    let generous = spawn_migrator(&pool, Duration::from_secs(30));
    let short = spawn_migrator(&pool, Duration::from_millis(50));
    wait_until_no_idle(&pool).await;
    release(holder).await;
    let short = tokio::time::timeout(Duration::from_secs(15), short)
        .await
        .unwrap()
        .unwrap();
    let generous = tokio::time::timeout(Duration::from_secs(15), generous)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let other_count = match short {
        Ok(report) => report.applied.len(),
        Err(err) => {
            assert!(
                matches!(err, Error::LockTimeout { timeout_ms: 50 }),
                "{err:?}"
            );
            let retry = with_timeout(Duration::from_secs(5))
                .run_sqlite(&pool)
                .await
                .unwrap();
            retry.applied.len()
        }
    };
    let mut counts = vec![generous.applied.len(), other_count];
    counts.sort_unstable();
    assert_eq!(counts, vec![0, 1]);
    assert!(table_exists(&pool, "seed").await);
}

/// Poisoned idle connection: raw SQL left an open write
/// transaction (holding the schema lock) on a pooled
/// connection that went back to the pool. Whichever
/// entry role reuses it — runner or keepalive — entry
/// rolls the poison back instead of waiting on its own
/// keepalive until `LockTimeout`.
#[tokio::test]
async fn poisoned_idle_connection_does_not_block_entry() {
    let pool = memory_pool(2).await;
    sqlx::raw_sql(AssertSqlSafe("CREATE TABLE keep_me (id INTEGER)"))
        .execute(&pool)
        .await
        .unwrap();
    // Poison the only pooled connection, then return it
    // to the pool idle with the transaction still open.
    let mut poisoned = pool.acquire().await.unwrap();
    sqlx::raw_sql(AssertSqlSafe(
        "BEGIN IMMEDIATE; CREATE TABLE poison (id INTEGER); INSERT INTO poison VALUES (1);",
    ))
    .execute(&mut *poisoned)
    .await
    .unwrap();
    drop(poisoned);

    let migrator = migrator_with(Duration::from_secs(5));
    let report = tokio::time::timeout(Duration::from_secs(10), migrator.run_sqlite(&pool))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(report.applied.len(), 2);
    assert!(table_exists(&pool, "keep_me").await);
    assert!(table_exists(&pool, "users").await);
    assert!(!table_exists(&pool, "poison").await);
}

/// Three idle connections, the poisoned one returned
/// last (sqlx's idle queue is FIFO, so entry checks out
/// a clean runner and a one-connection drain reaches a
/// clean connection before the poisoned one). Audit12
/// M1: draining only one idle connection left the
/// poison holding the schema lock and entry timed out
/// on its own pool.
async fn pool_with_poisoned_among_three_idle() -> SqlitePool {
    let pool = memory_pool(3).await;
    let mut clean1 = pool.acquire().await.unwrap();
    sqlx::raw_sql(AssertSqlSafe("CREATE TABLE keep_me (id INTEGER)"))
        .execute(&mut *clean1)
        .await
        .unwrap();
    let clean2 = pool.acquire().await.unwrap();
    let mut poisoned = pool.acquire().await.unwrap();
    sqlx::raw_sql(AssertSqlSafe(
        "BEGIN IMMEDIATE; CREATE TABLE poison (id INTEGER); INSERT INTO poison VALUES (1);",
    ))
    .execute(&mut *poisoned)
    .await
    .unwrap();
    drop(clean1);
    drop(clean2);
    drop(poisoned);
    // Connection return to the idle queue is async;
    // wait until all three are actually idle.
    tokio::time::timeout(Duration::from_secs(10), async {
        while pool.num_idle() != 3 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
    pool
}

/// Audit12 M1 regression: entry must drain *all* idle
/// connections, not one, so the poisoned connection is
/// rolled back whichever position it sits in the idle
/// queue. Ten fresh pools, first attempt each.
#[tokio::test]
async fn poisoned_among_three_idle_does_not_block_entry() {
    for attempt in 0..10 {
        let pool = pool_with_poisoned_among_three_idle().await;
        let migrator = migrator_with(Duration::from_secs(2));
        let report = tokio::time::timeout(Duration::from_secs(10), migrator.run_sqlite(&pool))
            .await
            .unwrap()
            .unwrap_or_else(|err| panic!("attempt {attempt}: first run failed: {err:?}"));
        assert_eq!(report.applied.len(), 2, "attempt {attempt}");
        assert!(table_exists(&pool, "keep_me").await, "attempt {attempt}");
        assert!(table_exists(&pool, "users").await, "attempt {attempt}");
        assert!(!table_exists(&pool, "poison").await, "attempt {attempt}");
    }
}

/// Audit12 M1, status leg: the same poisoned-among-idle
/// pool must not block `status_sqlite` either — it
/// drains and rolls back idle poison instead of
/// retrying its own clean connection until
/// `LockTimeout`.
#[tokio::test]
async fn poisoned_among_three_idle_does_not_block_status() {
    for attempt in 0..3 {
        let pool = pool_with_poisoned_among_three_idle().await;
        let migrator = migrator_with(Duration::from_secs(2));
        let status = tokio::time::timeout(Duration::from_secs(10), migrator.status_sqlite(&pool))
            .await
            .unwrap()
            .unwrap_or_else(|err| panic!("attempt {attempt}: status failed: {err:?}"));
        assert_eq!(status.applied.len(), 0, "attempt {attempt}");
        assert_eq!(status.pending.len(), 2, "attempt {attempt}");
        assert!(!table_exists(&pool, "poison").await, "attempt {attempt}");
        // Entry still works on the same pool afterwards.
        let report = migrator.run_sqlite(&pool).await.unwrap();
        assert_eq!(report.applied.len(), 2, "attempt {attempt}");
    }
}

/// Keepalive acquire bounded by `lock_timeout`: with
/// one connection checked out of a `max_connections = 2`
/// in-memory pool, entry takes the second and the
/// keepalive acquire would wait the pool's 30s acquire
/// timeout; instead it surfaces `LockTimeout` at the
/// configured deadline.
#[tokio::test]
async fn keepalive_acquire_bounded_by_lock_timeout() {
    let pool = memory_pool(2).await;
    sqlx::raw_sql(AssertSqlSafe("CREATE TABLE keep_me (id INTEGER)"))
        .execute(&pool)
        .await
        .unwrap();
    let held = pool.acquire().await.unwrap();
    let migrator = migrator_with(Duration::from_millis(250));
    let started = Instant::now();
    let err = tokio::time::timeout(Duration::from_secs(10), migrator.run_sqlite(&pool))
        .await
        .unwrap()
        .unwrap_err();
    assert!(
        matches!(err, Error::LockTimeout { timeout_ms: 250 }),
        "{err:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    drop(held);
    // Pool intact afterwards.
    let report = migrator_with(Duration::from_secs(10))
        .run_sqlite(&pool)
        .await
        .unwrap();
    assert_eq!(report.applied.len(), 2);
    assert!(table_exists(&pool, "keep_me").await);
}

/// `cache=private` in-memory pool: every connection is
/// a different database, so the locked paths refuse
/// before applying anything, with the actionable
/// `cache=shared` guidance.
#[tokio::test]
async fn cache_private_in_memory_refused() {
    let pool = SqlitePoolOptions::new()
        .max_connections(2)
        .connect("sqlite:file:relora_audit11_private?mode=memory&cache=private")
        .await
        .unwrap();
    let migrator = migrator_with(Duration::from_secs(5));
    for err in [
        tokio::time::timeout(Duration::from_secs(10), migrator.run_sqlite(&pool))
            .await
            .unwrap()
            .unwrap_err(),
        tokio::time::timeout(Duration::from_secs(10), migrator.revert_sqlite(&pool, 1))
            .await
            .unwrap()
            .unwrap_err(),
        tokio::time::timeout(
            Duration::from_secs(10),
            migrator.repair_sqlite(&pool, None, "audit11"),
        )
        .await
        .unwrap()
        .unwrap_err(),
    ] {
        assert!(matches!(err, Error::InMemoryPrivateCache), "{err:?}");
        assert!(err.to_string().contains("cache=shared"), "{err}");
    }
}
