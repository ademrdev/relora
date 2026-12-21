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
use sqlx::sqlite::SqliteConnection;
use sqlx::{Sqlite, SqlitePool};

use crate::error::{Error, Result};
use crate::migration::Migration;
use crate::migrator::Migrator;
use crate::report::{
    AppliedMigration, RepairOutcome, RevertReport, RunReport, Status, ValidationReport,
};

mod db;
mod keepalive;

use db::{
    apply_one_sqlite, close_quietly, commit, commit_quietly, fetch_applied_sqlite, is_busy,
    lock_deadline, reset_session, retry_busy, revert_one_sqlite, rollback_open_transaction,
    rollback_quietly, sleep_before_lock_retry,
};
use keepalive::main_is_in_memory;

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

    /// Detached connection with `busy_timeout` set from
    /// `lock_timeout` and `BEGIN IMMEDIATE` held, plus —
    /// for an in-memory database — a keepalive pooled
    /// connection the caller must hold until after the
    /// detached connection closes (audit10 M1, see module
    /// docs). Detaching keeps the changed pragma out of
    /// the pool; dropping the connection releases the
    /// write lock.
    async fn locked_sqlite_connection(
        &self,
        pool: &SqlitePool,
    ) -> Result<(SqliteConnection, Option<PoolConnection<Sqlite>>)> {
        self.options().validate()?;
        // One deadline bounds the whole entry (audit11
        // M1): pool acquires, in-memory detection,
        // keepalive acquire, entry rollback/reset, and
        // `BEGIN IMMEDIATE`. Shared-cache in-memory locks
        // return `SQLITE_LOCKED` immediately, bypassing
        // the `busy_timeout` set from `lock_timeout`, so
        // every step is retried until this deadline and
        // contention past it is [`Error::LockTimeout`] —
        // never an instant cryptic database error, and
        // never a hang on the pool's acquire timeout
        // while a concurrent migrator holds the pool.
        let deadline = lock_deadline(self.options());
        let mut backoff = std::time::Duration::from_millis(2);
        let mut pooled =
            acquire_before_deadline(pool, deadline, self.options(), "acquire connection").await?;
        // Audit10 M1: detect an in-memory `main` before
        // detaching or mutating anything, so the refusal
        // leaves the database exactly as found. Detection
        // itself can hit the schema lock, so it retries
        // until the entry deadline.
        // Idle connections drained to clear poison
        // (audit12 M1), held until entry completes: one
        // becomes the keepalive if one is needed, the
        // rest return to the pool only after
        // `BEGIN IMMEDIATE` is held, so none can be
        // re-checked-out and re-poisoned mid-entry.
        let mut drained_idle: Vec<PoolConnection<Sqlite>> = Vec::new();
        let in_memory = loop {
            match main_is_in_memory(&mut pooled).await {
                Ok(in_memory) => break in_memory,
                Err(error) if is_busy(&error) => {
                    // The lock may be held by a poisoned
                    // idle connection (open transaction
                    // returned to the pool) while the
                    // runner connection is clean: detection
                    // itself is schema-locked, so entry
                    // cannot even learn whether it needs a
                    // keepalive. Drain *all* idle
                    // connections and roll each one's
                    // poison back, then retry detection —
                    // draining only one leaves a poisoned
                    // connection hiding behind clean idle
                    // ones holding the lock (audit12 M1).
                    // Repeat on every contended retry: a
                    // connection returned to the pool
                    // during the wait can be the poison.
                    // Checked-out connections are never
                    // touched — a concurrent migrator
                    // holding the lock is waited out below.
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
        // The keepalive is acquired second and held open
        // for the whole run; it returns to the pool after
        // the detached connection closes. On the error
        // paths below it drops after `conn` (reverse
        // declaration order), so the database survives
        // the detached connection's close either way.
        if in_memory && pool.options().get_max_connections() < 2 {
            return Err(Error::InMemoryPoolTooSmall {
                max_connections: pool.options().get_max_connections(),
            });
        }
        // Roll back poison on the runner connection
        // before acquiring the keepalive: a poisoned idle
        // connection holding the schema lock would
        // otherwise block the keepalive's connect (its
        // connect pragmas hit `SQLITE_LOCKED`) and entry
        // would wait on its own poison (audit11 M1).
        // The max-connections refusal above still leaves
        // the database untouched.
        rollback_open_transaction(&mut pooled).await;
        let mut keepalive = if in_memory {
            match drained_idle.pop() {
                Some(candidate) => Some(candidate),
                None => Some(
                    acquire_before_deadline(
                        pool,
                        deadline,
                        self.options(),
                        "acquire keepalive connection for in-memory database \
                         (raise max_connections or release pooled connections)",
                    )
                    .await?,
                ),
            }
        } else {
            // A file database needs no keepalive; the
            // drained idle connections stay held until
            // entry completes (below), then return to
            // the pool.
            None
        };
        if let Some(keepalive) = keepalive.as_mut() {
            // A poisoned idle connection can be the
            // keepalive: if raw SQL left a transaction
            // open on it, it holds the very lock entry is
            // about to wait for, and holding it unqueried
            // would self-deadlock until the deadline.
            // Roll the poison back, exactly as entry does
            // on the runner connection (audit9 M1); a
            // pooled connection has no legitimate owner
            // mid-transaction.
            rollback_open_transaction(keepalive).await;
        }
        let mut conn = pooled.detach();
        loop {
            // Audit9 M1: roll back a transaction raw SQL
            // left open on the pooled connection first —
            // inside it the reset below is not actually
            // outside a transaction (`foreign_keys`
            // no-ops, clearing `temp_store_directory` can
            // fail, `synchronous` cannot change) and
            // `BEGIN IMMEDIATE` cannot start. Best-effort:
            // no open transaction is the normal case and
            // `ROLLBACK` errors then.
            rollback_open_transaction(&mut conn).await;
            // Baseline session state before BEGIN (the
            // only point where `foreign_keys` takes
            // effect): a pooled connection poisoned by
            // earlier raw SQL, or a previous migration,
            // must not leak into this run. The connection
            // is detached, so the reset never leaks back
            // into the pool either. Reset and BEGIN are
            // one retry unit: both are idempotent, and
            // either can hit the shared-cache lock.
            let entry = async {
                reset_session(&mut conn, self.options(), true).await?;
                db::exec(&mut conn, "BEGIN IMMEDIATE", "begin immediate").await
            }
            .await;
            match entry {
                Ok(()) => break,
                Err(error) if is_busy(&error) => {
                    // Same audit12 M1 drain as detection:
                    // a poisoned idle connection can block
                    // reset/`BEGIN IMMEDIATE` without ever
                    // blocking detection (e.g. an open
                    // write transaction with no DDL), and
                    // one returned to the pool during the
                    // wait can be the poison. Drain all
                    // idle, roll each back, hold until
                    // entry completes; checked-out
                    // connections (a concurrent migrator)
                    // are waited out.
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
        }
        if let Some(keepalive) = keepalive.as_mut() {
            // `cache=private` detection (audit11 M1 low):
            // while the runner holds `BEGIN IMMEDIATE`, a
            // shared-cache keepalive cannot begin its own
            // write transaction; a private-cache one can,
            // because it is a different database. Refuse
            // before anything applies instead of migrating
            // one connection's private database. Any other
            // probe outcome (read-only, …) is inconclusive
            // and the run proceeds to its normal error.
            if db::exec(keepalive, "BEGIN IMMEDIATE", "probe shared cache")
                .await
                .is_ok()
            {
                rollback_open_transaction(keepalive).await;
                rollback_quietly(&mut conn).await;
                return Err(Error::InMemoryPrivateCache);
            }
        }
        // Entry complete: `BEGIN IMMEDIATE` is held (and
        // the private-cache probe passed), so the drained
        // idle connections can return to the pool. The
        // keepalive, if any, is held by the caller for
        // the whole run.
        drop(drained_idle);
        Ok((conn, keepalive))
    }

    async fn run_sqlite_locked(&self, conn: &mut SqliteConnection) -> Result<RunReport> {
        let applied = retry_busy(conn, self.options(), |conn| {
            Box::pin(async move { fetch_applied_sqlite(conn, true).await })
        })
        .await?;
        if let Err(error) = self.check_strict(&applied) {
            rollback_quietly(conn).await;
            return Err(error);
        }
        let pending: Vec<Migration> = self
            .migrations()
            .iter()
            .filter(|m| !applied.iter().any(|a| a.version == m.version))
            .cloned()
            .collect();
        // Reject transaction-control / session-pragma SQL in
        // every pending
        // migration before any of them executes, so a bad
        // later file cannot leave earlier ones applied.
        for migration in &pending {
            if let Err(error) =
                check_migration_sql(migration, &migration.up_sql, migration.up_no_transaction())
            {
                rollback_quietly(conn).await;
                return Err(error);
            }
        }
        let mut report = RunReport::default();
        for migration in &pending {
            match apply_one_sqlite(conn, migration, self.options()).await {
                Ok(record) => report.applied.push(record),
                Err(error) => {
                    // Persist earlier migrations (Postgres
                    // parity), then surface the failure.
                    commit_quietly(conn, self.options()).await;
                    return Err(error);
                }
            }
        }
        commit(conn, self.options(), "commit migration run").await?;
        tracing::info!(
            applied = report.applied.len(),
            "sqlite migration run complete"
        );
        Ok(report)
    }

    async fn revert_sqlite_locked(
        &self,
        conn: &mut SqliteConnection,
        steps: usize,
    ) -> Result<RevertReport> {
        let applied = retry_busy(conn, self.options(), |conn| {
            Box::pin(async move { fetch_applied_sqlite(conn, true).await })
        })
        .await?;
        let plan = match self.revert_plan(&applied, steps) {
            Ok(plan) => plan,
            Err(error) => {
                rollback_quietly(conn).await;
                return Err(error);
            }
        };
        let mut report = RevertReport {
            requested: steps,
            ..RevertReport::default()
        };
        for (_, migration) in &plan {
            if let Err(error) = check_migration_sql(
                migration,
                &migration.down_sql,
                migration.down_no_transaction(),
            ) {
                rollback_quietly(conn).await;
                return Err(error);
            }
        }
        for (target, migration) in plan {
            match revert_one_sqlite(conn, migration, self.options()).await {
                Ok(()) => report.reverted.push(target.clone()),
                Err(error) => {
                    commit_quietly(conn, self.options()).await;
                    return Err(error);
                }
            }
        }
        commit(conn, self.options(), "commit migration revert").await?;
        tracing::info!(
            reverted = report.reverted.len(),
            "sqlite migration revert complete"
        );
        Ok(report)
    }

    /// Strict check plus irreversibility pre-validation,
    /// shared shape with the Postgres revert.
    fn revert_plan<'a>(
        &'a self,
        applied: &'a [AppliedMigration],
        steps: usize,
    ) -> Result<Vec<(&'a AppliedMigration, &'a Migration)>> {
        self.check_strict(applied)?;
        let mut plan = Vec::new();
        for target in applied.iter().rev().take(steps) {
            let migration = self
                .migrations()
                .iter()
                .find(|m| m.version == target.version)
                .ok_or_else(|| Error::MissingApplied {
                    version: target.version,
                    name: target.name.clone(),
                })?;
            if let Some(reason) = migration.irreversible_reason() {
                return Err(Error::Irreversible {
                    version: migration.version,
                    name: migration.name.clone(),
                    reason,
                });
            }
            plan.push((target, migration));
        }
        Ok(plan)
    }

    async fn repair_sqlite_locked(
        &self,
        conn: &mut SqliteConnection,
        version: Option<i64>,
        reason: &str,
    ) -> Result<Vec<RepairOutcome>> {
        let applied = retry_busy(conn, self.options(), |conn| {
            Box::pin(async move { fetch_applied_sqlite(conn, true).await })
        })
        .await?;
        if let Some(target) = version {
            let in_applied = applied.iter().any(|a| a.version == target);
            let in_source = self.migrations().iter().any(|m| m.version == target);
            if !in_applied || !in_source {
                rollback_quietly(conn).await;
                return Err(Error::RepairUnknownVersion { version: target });
            }
        }
        let mut outcomes = Vec::new();
        for record in &applied {
            if version.is_some_and(|v| v != record.version) {
                continue;
            }
            let Some(migration) = self
                .migrations()
                .iter()
                .find(|m| m.version == record.version)
            else {
                continue;
            };
            let new_checksum = migration.checksum();
            if new_checksum == record.checksum && record.success && migration.name == record.name {
                continue;
            }
            let version = record.version;
            let name = migration.name.clone();
            let checksum = new_checksum.clone();
            let reason = reason.to_owned();
            retry_busy(conn, self.options(), |conn| {
                let name = name.clone();
                let checksum = checksum.clone();
                let reason = reason.clone();
                Box::pin(async move {
                    sqlx::query(
                        "UPDATE main._relora_migrations \
                         SET checksum = ?, name = ?, success = 1, \
                             repair_note = ?, \
                             repaired_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') \
                         WHERE version = ?",
                    )
                    .bind(checksum)
                    .bind(name)
                    .bind(reason)
                    .bind(version)
                    .execute(conn)
                    .await
                    .map_err(|e| Error::database(format!("repair migration {version}"), e))?;
                    Ok(())
                })
            })
            .await?;
            tracing::warn!(
                version = record.version,
                name = %migration.name,
                "sqlite migration repaired"
            );
            outcomes.push(RepairOutcome {
                version: record.version,
                name: migration.name.clone(),
                old_checksum: record.checksum.clone(),
                new_checksum,
                was_dirty: !record.success,
            });
        }
        commit(conn, self.options(), "commit repair").await?;
        Ok(outcomes)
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

/// Rejects transaction-control and session-pragma SQL in
/// one migration direction before execution (see module
/// docs).
fn check_migration_sql(migration: &Migration, sql: &str, no_transaction: bool) -> Result<()> {
    if let Some(statement) = crate::markers::find_transaction_control(sql, no_transaction) {
        return Err(Error::TransactionControl {
            version: migration.version,
            name: migration.name.clone(),
            statement,
        });
    }
    if let Some(pragma) = crate::markers::find_session_pragma(sql) {
        return Err(Error::SessionPragma {
            version: migration.version,
            name: migration.name.clone(),
            pragma,
        });
    }
    Ok(())
}
