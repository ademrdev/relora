//! Database execution helpers: locking, tracking table, apply/revert.
//!
//! All SQL that touches user migration files runs through
//! `sqlx::raw_sql` with an explicit `AssertSqlSafe` wrapper: migration
//! files are trusted developer-authored SQL, never user input.

use std::time::Instant;

use sqlx::{Acquire, Connection, PgConnection, Row};

use crate::error::{Error, Result};
use crate::migration::Migration;
use crate::report::AppliedMigration;

/// Advisory lock key for Relora migrations (arbitrary constant).
pub(crate) const LOCK_KEY: i64 = 0x5245_4c4f_5241_0001;

const CREATE_TABLE: &str = "CREATE TABLE IF NOT EXISTS _relora_migrations (\
    version BIGINT PRIMARY KEY, \
    name TEXT NOT NULL, \
    checksum TEXT NOT NULL, \
    applied_at TIMESTAMPTZ NOT NULL DEFAULT now(), \
    execution_ms BIGINT, \
    success BOOLEAN NOT NULL DEFAULT TRUE, \
    repair_note TEXT, \
    repaired_at TIMESTAMPTZ)";

/// Releases the advisory lock; returns false if unlock failed or the
/// lock was not held. Never logs the underlying error message, which
/// can embed data values (audit H3).
pub(crate) async fn unlock(conn: &mut PgConnection) -> bool {
    match sqlx::query_scalar::<_, bool>("SELECT pg_advisory_unlock($1)")
        .bind(LOCK_KEY)
        .fetch_one(&mut *conn)
        .await
    {
        Ok(true) => true,
        Ok(false) => {
            tracing::warn!("migration advisory lock was not held at unlock");
            false
        }
        Err(error) => {
            tracing::warn!(
                detail = %crate::error::sanitized_detail(&error),
                "failed to release migration advisory lock"
            );
            false
        }
    }
}

/// Ends a locked session: unlock, and if that fails close the
/// connection so Postgres releases the session lock. The connection
/// is detached from the pool (see `Migrator::locked_connection`), so
/// it is never returned to the pool while possibly holding the lock.
/// If the surrounding future is cancelled instead, dropping the
/// detached connection closes the session with the same effect.
pub(crate) async fn finish_locked(mut conn: PgConnection, lock_acquired: bool) {
    // Only unlock when the lock was actually acquired: unlocking a
    // never-locked session returns false and emitted a misleading
    // warn on the lock-timeout path (audit A3 low).
    if !lock_acquired || !unlock(&mut conn).await {
        let _ = conn.close().await;
    }
}

/// Owns the detached locked connection and guarantees cleanup.
///
/// Normal completion calls [`LockedSession::finish`]. If the
/// surrounding future is cancelled/dropped instead, `Drop` spawns a
/// cleanup task that unlocks or closes the session — dropping a
/// `PgConnection` alone does not promptly terminate a session busy
/// running a query, which would strand the advisory lock (audit H2).
pub(crate) struct LockedSession {
    conn: std::sync::Arc<tokio::sync::Mutex<Option<PgConnection>>>,
    pool: sqlx::PgPool,
    backend_pid: i32,
    /// `backend_start` of the locked session, text form. Together
    /// with the pid and application-name marker this identifies the
    /// exact backend, so Drop cleanup cannot terminate an innocent
    /// session that recycled the pid (audit A2-M3).
    backend_start: String,
    /// Unique `application_name` marker set on the locked session.
    app_marker: String,
    /// Whether the advisory lock was actually acquired.
    lock_acquired: std::sync::atomic::AtomicBool,
}

impl LockedSession {
    pub(crate) fn new(
        conn: PgConnection,
        pool: sqlx::PgPool,
        backend_pid: i32,
        backend_start: String,
        app_marker: String,
    ) -> Self {
        Self {
            conn: std::sync::Arc::new(tokio::sync::Mutex::new(Some(conn))),
            pool,
            backend_pid,
            backend_start,
            app_marker,
            lock_acquired: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Records that the advisory lock was acquired, so `finish`
    /// unlocks instead of silently closing (audit A3 low).
    pub(crate) fn mark_lock_acquired(&self) {
        self.lock_acquired
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Locks and returns a guard borrowing the connection.
    pub(crate) async fn guard(&self) -> LockedGuard<'_> {
        LockedGuard {
            guard: self.conn.lock().await,
        }
    }

    /// Unlocks (or closes) and consumes the session.
    pub(crate) async fn finish(self) {
        let conn = self.conn.lock().await.take();
        if let Some(conn) = conn {
            let acquired = self.lock_acquired.load(std::sync::atomic::Ordering::SeqCst);
            finish_locked(conn, acquired).await;
        }
    }
}

/// Guard borrowing the locked connection.
pub(crate) struct LockedGuard<'a> {
    guard: tokio::sync::MutexGuard<'a, Option<PgConnection>>,
}

impl LockedGuard<'_> {
    /// The locked connection.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InternalState`] if used after `finish`
    /// (instead of panicking; audit low).
    pub(crate) fn conn(&mut self) -> Result<&mut PgConnection> {
        self.guard.as_mut().ok_or_else(|| Error::InternalState {
            message: "locked session used after finish".to_owned(),
        })
    }
}

impl Drop for LockedSession {
    fn drop(&mut self) {
        // If finish() already took the connection there is nothing to
        // clean. Otherwise spawn cleanup; it waits for any in-flight
        // work guard to drop, then unlocks/closes the session.
        let needs_cleanup = self.conn.try_lock().map_or(true, |guard| guard.is_some());
        if !needs_cleanup {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let conn = std::sync::Arc::clone(&self.conn);
            let pool = self.pool.clone();
            let backend_pid = self.backend_pid;
            let backend_start = self.backend_start.clone();
            let app_marker = self.app_marker.clone();
            handle.spawn(async move {
                // Terminate the backend from another connection: an
                // unlock/close on the locked connection itself queues
                // behind whatever statement cancellation interrupted
                // (e.g. pg_sleep), stranding the lock. Identity is
                // verified (pid + backend_start + application_name
                // marker) so a recycled pid is never terminated
                // (audit A2-M3). Residual risk: if no Tokio runtime
                // is available in Drop (runtime shutdown), cleanup
                // cannot spawn and the lock is released only when
                // Postgres notices the dead client connection.
                let _ = sqlx::query_scalar::<_, bool>(
                    "SELECT pg_terminate_backend(pid) FROM pg_stat_activity                      WHERE pid = $1 AND backend_start = $2::timestamptz                      AND application_name = $3",
                )
                .bind(backend_pid)
                .bind(&backend_start)
                .bind(&app_marker)
                .fetch_optional(&pool)
                .await;
                let taken = conn.lock().await.take();
                if let Some(conn) = taken {
                    let _ = conn.close().await;
                }
            });
        }
    }
}

pub(crate) async fn ensure_table(conn: &mut PgConnection) -> Result<()> {
    sqlx::raw_sql(sqlx::AssertSqlSafe(CREATE_TABLE))
        .execute(&mut *conn)
        .await
        .map_err(|e| Error::database("create _relora_migrations table", e))?;
    Ok(())
}

pub(crate) async fn fetch_applied(conn: &mut PgConnection) -> Result<Vec<AppliedMigration>> {
    let rows = sqlx::query(
        "SELECT version, name, checksum, applied_at::text AS applied_at, \
         execution_ms, success FROM _relora_migrations ORDER BY version",
    )
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| Error::database("read applied migrations", e))?;
    let mut applied = Vec::with_capacity(rows.len());
    for row in rows {
        applied.push(AppliedMigration {
            version: row
                .try_get("version")
                .map_err(|e| Error::database("decode applied migration", e))?,
            name: row
                .try_get("name")
                .map_err(|e| Error::database("decode applied migration", e))?,
            checksum: row
                .try_get("checksum")
                .map_err(|e| Error::database("decode applied migration", e))?,
            applied_at: row
                .try_get("applied_at")
                .map_err(|e| Error::database("decode applied migration", e))?,
            execution_ms: row
                .try_get("execution_ms")
                .map_err(|e| Error::database("decode applied migration", e))?,
            success: row
                .try_get("success")
                .map_err(|e| Error::database("decode applied migration", e))?,
        });
    }
    Ok(applied)
}

/// Reads applied migrations without creating the tracking table:
/// a missing table means nothing has been applied (audit M1, so
/// `status`/`validate` work for read-only database users).
pub(crate) async fn fetch_applied_readonly(
    conn: &mut PgConnection,
) -> Result<Vec<AppliedMigration>> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM information_schema.tables \
         WHERE table_schema = current_schema() \
         AND table_name = '_relora_migrations')",
    )
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| Error::database("check _relora_migrations table", e))?;
    if exists {
        fetch_applied(conn).await
    } else {
        Ok(Vec::new())
    }
}

#[tracing::instrument(skip_all, fields(version = migration.version, name = %migration.name))]
pub(crate) async fn apply_one(
    conn: &mut PgConnection,
    migration: &Migration,
) -> Result<AppliedMigration> {
    let started = Instant::now();
    let record = if migration.up_no_transaction() {
        // Record dirty state BEFORE executing (audit A2-H1, mirroring
        // no-transaction revert): cancellation or process crash
        // mid-apply then leaves a blocking dirty record instead of
        // partial DDL with no trace that a retry would double-apply.
        // If the dirty record cannot be written, do not execute.
        insert_record(conn, migration, 0, false)
            .await
            .map_err(|dirty_error| Error::DirtyRecordFailed {
                version: migration.version,
                name: migration.name.clone(),
                source: Box::new(dirty_error),
            })?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(migration.up_sql.as_str()))
            .execute(&mut *conn)
            .await
            .map_err(|e| Error::database(format!("apply migration {}", migration.id()), e))?;
        // Flip to success; on failure the dirty record remains and
        // blocks later runs until repaired.
        mark_success(conn, migration, elapsed_ms(started))
            .await
            .map_err(|record_error| Error::DirtyRecordFailed {
                version: migration.version,
                name: migration.name.clone(),
                source: Box::new(record_error),
            })?
    } else {
        let mut tx = Acquire::begin(&mut *conn)
            .await
            .map_err(|e| Error::database("begin migration transaction", e))?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(migration.up_sql.as_str()))
            .execute(&mut *tx)
            .await
            .map_err(|e| Error::database(format!("apply migration {}", migration.id()), e))?;
        let record = insert_record(&mut tx, migration, elapsed_ms(started), true).await?;
        tx.commit()
            .await
            .map_err(|e| Error::database("commit migration transaction", e))?;
        record
    };
    tracing::info!(
        version = migration.version,
        name = %migration.name,
        "migration applied"
    );
    Ok(record)
}

#[tracing::instrument(skip_all, fields(version = migration.version, name = %migration.name))]
pub(crate) async fn revert_one(conn: &mut PgConnection, migration: &Migration) -> Result<()> {
    if migration.down_no_transaction() {
        // Mark dirty BEFORE executing: if the down SQL or the record
        // delete fails partway, the dirty record blocks later runs
        // instead of silently retrying a half-reverted migration
        // (audit M2). Repair marks it applied again, so the operator
        // must restore the applied state before repairing.
        mark_dirty(conn, migration.version).await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(migration.down_sql.as_str()))
            .execute(&mut *conn)
            .await
            .map_err(|e| Error::database(format!("revert migration {}", migration.id()), e))?;
        delete_record(conn, migration.version).await?;
    } else {
        let mut tx = Acquire::begin(&mut *conn)
            .await
            .map_err(|e| Error::database("begin migration transaction", e))?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(migration.down_sql.as_str()))
            .execute(&mut *tx)
            .await
            .map_err(|e| Error::database(format!("revert migration {}", migration.id()), e))?;
        delete_record(&mut tx, migration.version).await?;
        tx.commit()
            .await
            .map_err(|e| Error::database("commit migration transaction", e))?;
    }
    tracing::info!(
        version = migration.version,
        name = %migration.name,
        "migration reverted"
    );
    Ok(())
}

async fn insert_record(
    conn: &mut PgConnection,
    migration: &Migration,
    execution_ms: i64,
    success: bool,
) -> Result<AppliedMigration> {
    let row = sqlx::query(
        "INSERT INTO _relora_migrations (version, name, checksum, execution_ms, success) \
         VALUES ($1, $2, $3, $4, $5) \
         RETURNING applied_at::text AS applied_at, execution_ms",
    )
    .bind(migration.version)
    .bind(&migration.name)
    .bind(migration.checksum())
    .bind(execution_ms)
    .bind(success)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| Error::database("record applied migration", e))?;
    Ok(AppliedMigration {
        version: migration.version,
        name: migration.name.clone(),
        checksum: migration.checksum(),
        applied_at: row
            .try_get("applied_at")
            .map_err(|e| Error::database("decode applied migration", e))?,
        execution_ms: row
            .try_get("execution_ms")
            .map_err(|e| Error::database("decode applied migration", e))?,
        success,
    })
}

/// Flips a pre-inserted dirty record to success after a
/// no-transaction apply completes, returning the final record.
async fn mark_success(
    conn: &mut PgConnection,
    migration: &Migration,
    execution_ms: i64,
) -> Result<AppliedMigration> {
    let row = sqlx::query(
        "UPDATE _relora_migrations SET success = TRUE, execution_ms = $1 \
         WHERE version = $2 \
         RETURNING applied_at::text AS applied_at, execution_ms",
    )
    .bind(execution_ms)
    .bind(migration.version)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| Error::database("record applied migration", e))?;
    Ok(AppliedMigration {
        version: migration.version,
        name: migration.name.clone(),
        checksum: migration.checksum(),
        applied_at: row
            .try_get("applied_at")
            .map_err(|e| Error::database("decode applied migration", e))?,
        execution_ms: row
            .try_get("execution_ms")
            .map_err(|e| Error::database("decode applied migration", e))?,
        success: true,
    })
}

async fn mark_dirty(conn: &mut PgConnection, version: i64) -> Result<()> {
    sqlx::query("UPDATE _relora_migrations SET success = FALSE WHERE version = $1")
        .bind(version)
        .execute(&mut *conn)
        .await
        .map_err(|e| Error::database("mark migration dirty", e))?;
    Ok(())
}

async fn delete_record(conn: &mut PgConnection, version: i64) -> Result<()> {
    sqlx::query("DELETE FROM _relora_migrations WHERE version = $1")
        .bind(version)
        .execute(&mut *conn)
        .await
        .map_err(|e| Error::database("delete migration record", e))?;
    Ok(())
}

fn elapsed_ms(started: Instant) -> i64 {
    i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX)
}
