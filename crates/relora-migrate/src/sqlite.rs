//! SQLite migration execution: same [`Migrator`], same tracking
//! table and strict validation as Postgres, different locking.
//!
//! SQLite has no advisory locks. Migrators instead serialize on
//! the database write lock: `run_sqlite`/`revert_sqlite`/
//! `repair_sqlite` take a dedicated connection detached from the
//! pool, set its `busy_timeout` from
//! [`MigratorOptions::lock_timeout`](crate::MigratorOptions), and
//! hold `BEGIN IMMEDIATE` across validation and execution, with
//! one `SAVEPOINT` per migration. A failed migration rolls back
//! to its savepoint; earlier migrations in the same run stay
//! applied, matching the Postgres runner. SQLite DDL is
//! transactional, so schema changes roll back too.
//!
//! Lock waiting is deadline-bound by `lock_timeout` at
//! every step (audit11 M1): shared-cache in-memory
//! table/schema locks return `SQLITE_LOCKED`
//! immediately, bypassing the busy handler, so entry
//! (pool acquires, in-memory detection, keepalive
//! acquire, entry rollback/reset, `BEGIN IMMEDIATE`),
//! `status_sqlite`, lock re-acquires around
//! `no-transaction` migrations, tracking-table reads
//! and writes, commits, and transactional migrations
//! (retried inside their savepoint, where rollback
//! makes the retry safe) all retry contention until
//! the deadline and then surface
//! [`Error::LockTimeout`]. A concurrent migrator
//! therefore serializes — waiting, then seeing the
//! first run's applied state — or times out cleanly,
//! never an instant cryptic database error and never a
//! hang on the pool's acquire timeout. A poisoned idle
//! connection (open transaction returned to the pool)
//! is rolled back whichever entry role reuses it,
//! runner or keepalive, and when entry (or `status`)
//! hits contention it drains *all* idle connections —
//! `try_acquire` until none are left — rolls each one
//! back, and holds them until entry completes, instead
//! of self-deadlocking on a poisoned connection hiding
//! behind clean idle ones (audit12 M1). Checked-out
//! connections are never touched: a concurrent
//! migrator holding the lock is waited out.
//!
//! `no-transaction` migrations (SQL that cannot run inside a
//! transaction, e.g. `VACUUM`) commit and release the write lock,
//! pre-record a dirty (`success = 0`) tracking row, execute
//! outside a transaction, then flip the row to successful. While
//! the lock is released a concurrent migrator can start, but it
//! sees the dirty row and fails strict validation instead of
//! interleaving. Failure leaves the dirty row; fix manually and
//! `repair_sqlite`. Failures to record that dirty state (or to
//! flip/delete the record afterwards) are
//! [`Error::DirtyRecordFailed`], and lock contention at any
//! re-acquire is [`Error::LockTimeout`].
//!
//! Transaction-control SQL in a migration (`BEGIN`, `COMMIT`,
//! `ROLLBACK`, savepoints; `VACUUM`/`ATTACH`/`DETACH` outside a
//! `no-transaction` file) is rejected before anything executes
//! ([`Error::TransactionControl`]): the runner owns the
//! transaction, and a stray `COMMIT` would otherwise commit
//! tracking state early and then fail the runner's own commit
//! after the migration had actually applied. Session-state
//! pragma assignments (`PRAGMA foreign_keys = OFF`,
//! `ignore_check_constraints`, `busy_timeout`, …) are likewise
//! rejected ([`Error::SessionPragma`]), and the runner resets
//! session state — pragmas, attachments, temp objects — to its
//! baseline before the run and after every migration, so one
//! migration cannot poison the next (audit2 medium). Entry
//! first rolls back, best-effort, any transaction raw SQL
//! left open on the detached pooled connection (audit9 M1):
//! inside such a transaction the reset's outside-transaction
//! steps (`foreign_keys`, clearing `temp_store_directory`,
//! `synchronous`) silently no-op or fail and `BEGIN
//! IMMEDIATE` cannot start. `status_sqlite` takes the same
//! entry rollback on its pooled connection — without it,
//! uncommitted phantom tracking state would read as
//! applied — but neither detaches (closing the only
//! connection of an in-memory pool would drop its
//! database) nor resets the session, so a read-only
//! database still reports status; tracking-table reads
//! are `main.`-qualified so a temp shadow cannot fake
//! applied state either.
//!
//! The locked paths' detach-and-close has the same hazard
//! on a bare in-memory pool with no keepalive connection
//! outside it (audit10 M1): a shared-cache in-memory
//! database is dropped when its last connection closes,
//! so detaching the pool's only connection and closing it
//! after the run destroyed the just-migrated database.
//! Entry therefore detects an in-memory (or temporary)
//! `main` database (`PRAGMA database_list`, whose syntax
//! form a temp shadow cannot fake) and, before detaching
//! or applying anything, holds a second pooled connection
//! open as a keepalive for the whole locked run, dropping
//! it only after the detached connection has closed. A
//! pool with `max_connections = 1` cannot spare that
//! connection, so the run is refused up front with
//! [`Error::InMemoryPoolTooSmall`] and the database is
//! left untouched — the guard cannot see a keepalive held
//! outside the pool (as `relora-sqlite`'s `Database`
//! holds), so a `max_connections = 1` pool is refused
//! even then; its default pool size is unaffected. A
//! `cache=private` in-memory pool gives every
//! connection a different database; entry detects it
//! (the keepalive can begin its own write transaction
//! while the runner holds `BEGIN IMMEDIATE`, which a
//! shared-cache database forbids) and refuses before
//! applying anything with
//! [`Error::InMemoryPrivateCache`] (audit11 M1 low) —
//! use `cache=shared` (`sqlite::memory:` defaults to
//! it, and is what `relora-sqlite` opens) or a file
//! database. `status_sqlite` on a private-cache pool
//! still reads whichever connection it checks out and
//! remains unsupported there.
//!
//! Table rebuilds that other tables reference need
//! [`MigratorOptions::sqlite_disable_foreign_keys`](crate::MigratorOptions):
//! `foreign_keys = OFF` is set before `BEGIN IMMEDIATE` (the
//! pragma is a no-op inside a transaction, so a migration file
//! cannot do this itself), and `PRAGMA foreign_key_check`
//! verifies integrity after each migration, rolling it back on
//! any violation. The check's scope is the whole `main`
//! database — every table, not just the ones the migration
//! touched — so pre-existing violations fail the migration
//! too; attached databases are not checked (the runner
//! detaches them after each migration).
//!
//! The tracking table stores `applied_at`/`repaired_at` as
//! fixed-width UTC text (`strftime` millisecond form) and
//! `success` as `INTEGER` 0/1, matching `relora-sqlite`'s type
//! mapping.

use sqlx::pool::PoolConnection;
use sqlx::{Sqlite, SqlitePool};

use crate::error::{Error, Result};
use crate::migrator::Migrator;
use crate::report::{RepairOutcome, RevertReport, RunReport, Status, ValidationReport};

mod db;
mod keepalive;
mod locked;
mod runner;

use db::{
    close_quietly, fetch_applied_sqlite, is_busy, lock_deadline, rollback_open_transaction,
    sleep_before_lock_retry,
};

impl Migrator {
    /// Applies all pending migrations to a SQLite database.
    ///
    /// Same strict validation as `Migrator::run` (Postgres); locking and
    /// `no-transaction` semantics are described in the
    /// [module docs](crate::sqlite).
    ///
    /// # Errors
    ///
    /// Validation errors, [`Error::LockTimeout`] when the write
    /// lock is held past `lock_timeout`,
    /// [`Error::InMemoryPoolTooSmall`] for an in-memory
    /// database on a `max_connections = 1` pool (refused
    /// before anything applies; see the
    /// [module docs](crate::sqlite)), or [`Error::Database`]
    /// when a migration fails.
    #[tracing::instrument(skip_all)]
    pub async fn run_sqlite(&self, pool: &SqlitePool) -> Result<RunReport> {
        let (mut conn, keepalive) = self.locked_sqlite_connection(pool).await?;
        let result = self.run_sqlite_locked(&mut conn).await;
        close_quietly(conn).await;
        // Audit10 M1: the keepalive outlives the detached
        // connection's close, then returns to the pool.
        drop(keepalive);
        result
    }

    /// Reverts the most recently applied `steps` migrations on
    /// SQLite. Irreversibility is checked before anything runs.
    ///
    /// # Errors
    ///
    /// See [`Migrator::run_sqlite`], plus [`Error::Irreversible`].
    #[tracing::instrument(skip_all, fields(steps))]
    pub async fn revert_sqlite(&self, pool: &SqlitePool, steps: usize) -> Result<RevertReport> {
        let (mut conn, keepalive) = self.locked_sqlite_connection(pool).await?;
        let result = self.revert_sqlite_locked(&mut conn, steps).await;
        close_quietly(conn).await;
        drop(keepalive);
        result
    }

    /// Reports applied and pending migrations on SQLite without
    /// changing anything (never creates the tracking table).
    ///
    /// Any transaction raw SQL left open on the pooled
    /// connection is rolled back best-effort before the
    /// read (audit9 M1), so uncommitted phantom tracking
    /// state never reads as applied; if the read hits
    /// contention, all idle connections are drained,
    /// rolled back, and held until the read completes,
    /// so a poisoned idle connection cannot block status
    /// from behind clean idle ones (audit12 M1). The
    /// read itself is `main.`-qualified against a temp
    /// shadow of the tracking table. The connection is
    /// neither detached (closing the only connection of
    /// an in-memory pool would drop its database) nor
    /// session-reset, so status stays usable on a
    /// read-only database.
    ///
    /// # Errors
    ///
    /// Returns [`Error::LockTimeout`] when lock
    /// contention (or pool exhaustion by a concurrent
    /// migrator) outlasts `lock_timeout`, or
    /// [`Error::Database`] on query failure.
    pub async fn status_sqlite(&self, pool: &SqlitePool) -> Result<Status> {
        self.options().validate()?;
        // Bounded by `lock_timeout` like the locked paths
        // (audit11 M1): under a shared-cache schema lock
        // the tracking read fails `SQLITE_LOCKED`
        // instantly, bypassing `busy_timeout`, and a pool
        // exhausted by a concurrent migrator would
        // otherwise wait the pool's acquire timeout.
        // Contention past the deadline is
        // [`Error::LockTimeout`], not a cryptic database
        // or pool error.
        let deadline = lock_deadline(self.options());
        let mut conn =
            acquire_before_deadline(pool, deadline, self.options(), "acquire connection").await?;
        // Audit12 M1: contention may come from a poisoned
        // idle connection hiding behind clean idle ones
        // while this connection is clean — retrying this
        // connection alone would wait on the pool's own
        // poison until `LockTimeout`. On contention,
        // drain *all* idle connections, roll each back,
        // and hold them until the read completes (so a
        // drained connection cannot be re-poisoned or
        // re-checked-out mid-read); repeat on every
        // contended retry, since a connection returned
        // to the pool during the wait can be the poison.
        // Checked-out connections are never touched.
        let mut drained_idle: Vec<PoolConnection<Sqlite>> = Vec::new();
        let mut backoff = std::time::Duration::from_millis(2);
        let applied = loop {
            rollback_open_transaction(&mut conn).await;
            match fetch_applied_sqlite(&mut conn, false).await {
                Ok(applied) => break applied,
                Err(error) if is_busy(&error) => {
                    if drain_idle_connections(pool, &mut drained_idle).await > 0 {
                        continue;
                    }
                    if !sleep_before_lock_retry(deadline, &mut backoff).await {
                        return Err(Error::LockTimeout {
                            timeout_ms: self.options().lock_timeout_ms(),
                        });
                    }
                }
                Err(error) => return Err(error),
            }
        };
        drop(drained_idle);
        Ok(self.status_from(applied))
    }

    /// Validates applied state on SQLite without changing
    /// anything.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure. Validation
    /// problems are reported in the returned report.
    pub async fn validate_sqlite(&self, pool: &SqlitePool) -> Result<ValidationReport> {
        let status = self.status_sqlite(pool).await?;
        let issues = self.validation_issues(&status.applied);
        Ok(ValidationReport {
            applied_count: status.applied.len(),
            pending_count: status.pending.len(),
            issues,
        })
    }

    /// Repairs checksum mismatches and dirty state on SQLite,
    /// recording `reason`. See `Migrator::repair` (Postgres).
    ///
    /// # Errors
    ///
    /// Returns [`Error::RepairReasonRequired`] for an empty
    /// reason, plus lock, database, and
    /// [`Error::InMemoryPoolTooSmall`] errors (see
    /// [`Migrator::run_sqlite`]).
    #[tracing::instrument(skip_all, fields(version = ?version))]
    pub async fn repair_sqlite(
        &self,
        pool: &SqlitePool,
        version: Option<i64>,
        reason: &str,
    ) -> Result<Vec<RepairOutcome>> {
        if reason.trim().is_empty() {
            return Err(Error::RepairReasonRequired);
        }
        let (mut conn, keepalive) = self.locked_sqlite_connection(pool).await?;
        let result = self.repair_sqlite_locked(&mut conn, version, reason).await;
        close_quietly(conn).await;
        drop(keepalive);
        result
    }
}

/// Drains *all* currently idle pooled connections
/// (audit12 M1): `try_acquire` in a loop until none are
/// left, rolling back any transaction raw SQL left open
/// on each, and appends them to `drained`, which the
/// caller holds until entry (or the status read)
/// completes. Draining only one idle connection is not
/// enough — a poisoned connection can sit behind clean
/// idle ones in the queue and keep holding the lock
/// while entry waits on its own pool. Holding the
/// drained connections (rather than returning each
/// after its rollback) keeps them from being
/// re-checked-out and re-poisoned mid-entry, and one
/// of them can serve as the in-memory keepalive.
/// Checked-out connections are never touched, so a
/// concurrent migrator holding the lock is waited out,
/// not rolled back. Returns how many connections this
/// call newly drained; callers retry immediately when
/// it is non-zero (the poison may just have cleared)
/// and repeat the drain on every contended retry (a
/// connection returned to the pool during the wait can
/// be the poison). Bounded by the pool size: drained
/// connections are held, so the loop cannot spin.
async fn drain_idle_connections(
    pool: &SqlitePool,
    drained: &mut Vec<PoolConnection<Sqlite>>,
) -> usize {
    let mut newly_drained = 0;
    while let Some(mut idle) = pool.try_acquire() {
        rollback_open_transaction(&mut idle).await;
        drained.push(idle);
        newly_drained += 1;
    }
    newly_drained
}

/// Acquires a pooled connection before the entry lock
/// deadline (audit11 M1). Pool exhaustion — a concurrent
/// migrator holding the runner + keepalive connections,
/// or every connection checked out — is lock contention
/// for entry purposes: waiting past `lock_timeout` (or
/// the pool's own shorter acquire timeout) surfaces
/// [`Error::LockTimeout`], not a hang or a cryptic pool
/// error. Other acquire failures keep the caller's
/// actionable operation label.
async fn acquire_before_deadline(
    pool: &SqlitePool,
    deadline: tokio::time::Instant,
    options: &crate::report::MigratorOptions,
    operation: &str,
) -> Result<PoolConnection<Sqlite>> {
    let mut backoff = std::time::Duration::from_millis(2);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, pool.acquire()).await {
            Ok(Ok(conn)) => return Ok(conn),
            Ok(Err(sqlx::Error::PoolTimedOut)) | Err(_) => {
                return Err(Error::LockTimeout {
                    timeout_ms: options.lock_timeout_ms(),
                });
            }
            // Opening a fresh connection under a held
            // shared-cache schema lock fails its connect
            // pragmas with `SQLITE_LOCKED` instantly;
            // that is the same contention, retried until
            // the deadline.
            Ok(Err(error)) if is_busy_sqlx(&error) => {
                if !sleep_before_lock_retry(deadline, &mut backoff).await {
                    return Err(Error::LockTimeout {
                        timeout_ms: options.lock_timeout_ms(),
                    });
                }
            }
            Ok(Err(error)) => return Err(Error::database(operation.to_owned(), error)),
        }
    }
}

/// Whether a sqlx error is SQLite lock contention
/// (`SQLITE_BUSY`/`SQLITE_LOCKED`, any extended form).
fn is_busy_sqlx(error: &sqlx::Error) -> bool {
    match error {
        sqlx::Error::Database(db_err) => db_err
            .code()
            .and_then(|code| code.parse::<i64>().ok())
            .is_some_and(|code| matches!(code & 0xff, 5 | 6)),
        _ => false,
    }
}
