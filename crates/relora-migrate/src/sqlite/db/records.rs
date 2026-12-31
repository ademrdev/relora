//! Tracking-table records and the small execution primitives
//! (`exec`, `commit`, savepoint rollback, busy detection).

use std::time::Instant;

use sqlx::sqlite::SqliteConnection;
use sqlx::{AssertSqlSafe, Row as _};

use super::{CREATE_TABLE, retry_busy, retry_busy_until};
use crate::error::{Error, Result};
use crate::migration::Migration;
use crate::report::AppliedMigration;

pub(super) async fn insert_record(
    conn: &mut SqliteConnection,
    migration: &Migration,
    options: &crate::report::MigratorOptions,
    execution_ms: Option<i64>,
    success: bool,
) -> Result<()> {
    let version = migration.version;
    let name = migration.name.clone();
    let checksum = migration.checksum();
    retry_busy(conn, options, |conn| {
        let name = name.clone();
        let checksum = checksum.clone();
        Box::pin(async move {
            sqlx::query(
                "INSERT INTO main._relora_migrations \
                 (version, name, checksum, execution_ms, success) VALUES (?, ?, ?, ?, ?)",
            )
            .bind(version)
            .bind(name)
            .bind(checksum)
            .bind(execution_ms)
            .bind(i64::from(success))
            .execute(conn)
            .await
            .map_err(|e| Error::database("record migration", e))?;
            Ok(())
        })
    })
    .await
}

pub(in crate::sqlite) async fn fetch_applied_sqlite(
    conn: &mut SqliteConnection,
    create: bool,
) -> Result<Vec<AppliedMigration>> {
    if create {
        exec(conn, CREATE_TABLE, "create tracking table").await?;
    } else {
        let exists: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM main.sqlite_master WHERE type = 'table' AND name = '_relora_migrations'",
        )
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| Error::database("check tracking table", e))?;
        if exists.is_none() {
            return Ok(Vec::new());
        }
    }
    let rows = sqlx::query(
        "SELECT version, name, checksum, applied_at, execution_ms, success \
         FROM main._relora_migrations ORDER BY version ASC",
    )
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| Error::database("fetch applied migrations", e))?;
    rows.iter().map(record_from_row).collect()
}

pub(super) async fn fetch_record(
    conn: &mut SqliteConnection,
    options: &crate::report::MigratorOptions,
    version: i64,
) -> Result<AppliedMigration> {
    let row = retry_busy(conn, options, |conn| {
        Box::pin(async move {
            sqlx::query(
                "SELECT version, name, checksum, applied_at, execution_ms, success \
                 FROM main._relora_migrations WHERE version = ?",
            )
            .bind(version)
            .fetch_one(conn)
            .await
            .map_err(|e| Error::database("fetch migration record", e))
        })
    })
    .await?;
    record_from_row(&row)
}

fn record_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<AppliedMigration> {
    let decode = |e: sqlx::Error| Error::database("decode migration record", e);
    Ok(AppliedMigration {
        version: row.try_get("version").map_err(decode)?,
        name: row.try_get("name").map_err(decode)?,
        checksum: row.try_get("checksum").map_err(decode)?,
        applied_at: row.try_get("applied_at").map_err(decode)?,
        execution_ms: row.try_get("execution_ms").map_err(decode)?,
        success: row.try_get::<i64, _>("success").map_err(decode)? != 0,
    })
}

pub(in crate::sqlite) async fn exec(
    conn: &mut SqliteConnection,
    sql: &str,
    operation: &str,
) -> Result<()> {
    sqlx::raw_sql(AssertSqlSafe(sql))
        .execute(&mut *conn)
        .await
        .map_err(|e| Error::database(operation.to_owned(), e))?;
    Ok(())
}

/// Re-acquires the write lock after a no-transaction
/// migration released it, waiting out contention until
/// `lock_timeout` exactly like the initial acquire
/// (audit11 M1: shared-cache `SQLITE_LOCKED` bypasses
/// `busy_timeout`, so this must retry, not just map).
pub(super) async fn begin_immediate(
    conn: &mut SqliteConnection,
    options: &crate::report::MigratorOptions,
) -> Result<()> {
    retry_busy(conn, options, |conn| {
        Box::pin(async move { exec(conn, "BEGIN IMMEDIATE", "begin immediate").await })
    })
    .await
}

/// Commits, waiting out lock contention until
/// `lock_timeout`: a `COMMIT` that fails with
/// `SQLITE_LOCKED`/`SQLITE_BUSY` leaves the transaction
/// open, so retrying it is safe (audit11 M1).
pub(in crate::sqlite) async fn commit(
    conn: &mut SqliteConnection,
    options: &crate::report::MigratorOptions,
    operation: &str,
) -> Result<()> {
    let operation = operation.to_owned();
    retry_busy(conn, options, |conn| {
        let operation = operation.clone();
        Box::pin(async move { exec(conn, "COMMIT", &operation).await })
    })
    .await
}

pub(super) async fn rollback_to_savepoint(
    conn: &mut SqliteConnection,
    options: &crate::report::MigratorOptions,
    deadline: tokio::time::Instant,
) {
    let rollback = retry_busy_until(conn, options, deadline, |conn| {
        Box::pin(
            async move { exec(conn, "ROLLBACK TO relora_migration", "rollback savepoint").await },
        )
    })
    .await;
    if let Err(error) = rollback {
        tracing::warn!(%error, "sqlite migration savepoint rollback failed");
    }
    let release = retry_busy_until(conn, options, deadline, |conn| {
        Box::pin(async move { exec(conn, "RELEASE relora_migration", "release savepoint").await })
    })
    .await;
    if let Err(error) = release {
        tracing::warn!(%error, "sqlite migration savepoint release failed");
    }
}

pub(in crate::sqlite) async fn commit_quietly(
    conn: &mut SqliteConnection,
    options: &crate::report::MigratorOptions,
) {
    if let Err(error) = commit(conn, options, "commit").await {
        tracing::warn!(%error, "sqlite migration commit after failure failed");
        rollback_quietly(conn).await;
    }
}

pub(in crate::sqlite) async fn rollback_quietly(conn: &mut SqliteConnection) {
    if let Err(error) = exec(conn, "ROLLBACK", "rollback").await {
        tracing::warn!(%error, "sqlite migration rollback failed");
    }
}

pub(in crate::sqlite) async fn close_quietly(conn: SqliteConnection) {
    use sqlx::Connection as _;
    if let Err(error) = conn.close().await {
        tracing::warn!(%error, "closing sqlite migrator connection failed");
    }
}

/// Whether `error` is lock contention a retry loop
/// should wait out until its deadline. An existing
/// [`Error::LockTimeout`] counts (audit12 M2): a
/// sub-step that mapped contention to `LockTimeout`
/// must not short-circuit an outer retry loop whose
/// deadline has not passed — concurrent migrators
/// racing entry reset got an instant
/// `LockTimeout { timeout_ms: 30000 }` that way. Every
/// retry loop checks its own deadline before retrying,
/// so this cannot extend a wait past it.
pub(in crate::sqlite) fn is_busy(error: &Error) -> bool {
    match error {
        Error::LockTimeout { .. } => true,
        Error::Database { source, .. } => source
            .as_database_error()
            .and_then(sqlx::error::DatabaseError::code)
            .is_some_and(|code| {
                // SQLITE_BUSY / SQLITE_LOCKED, primary or any
                // extended form (primary byte 5/6).
                code.parse::<i64>()
                    .is_ok_and(|code| matches!(code & 0xff, 5 | 6))
            }),
        _ => false,
    }
}

pub(super) fn elapsed_ms(started: Instant) -> i64 {
    i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX)
}
