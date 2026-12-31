//! Applying and reverting one SQLite migration.

use std::time::{Duration, Instant};

use sqlx::sqlite::SqliteConnection;

use super::records::{
    begin_immediate, commit, elapsed_ms, exec, fetch_record, insert_record, is_busy,
    rollback_to_savepoint,
};
use super::session::{
    check_foreign_keys, reset_session, reset_session_quietly, reset_session_quietly_until,
};
use super::{lock_deadline, map_lock_timeout, retry_busy, sleep_before_lock_retry};
use crate::error::{Error, Result};
use crate::migration::Migration;
use crate::report::AppliedMigration;

/// Applies one migration. On entry and exit the connection
/// holds `BEGIN IMMEDIATE`; a `no-transaction` migration
/// temporarily commits and re-acquires it (see module docs).
pub(in crate::sqlite) async fn apply_one_sqlite(
    conn: &mut SqliteConnection,
    migration: &Migration,
    options: &crate::report::MigratorOptions,
) -> Result<AppliedMigration> {
    let started = Instant::now();
    if migration.up_no_transaction() {
        // Persist prior work, then dirty-record under a fresh
        // write lock before releasing it for execution.
        commit(conn, options, "commit before no-transaction migration").await?;
        begin_immediate(conn, options).await?;
        insert_record(conn, migration, options, None, false)
            .await
            .map_err(|source| dirty_record_failed(migration, source))?;
        commit(conn, options, "commit dirty record").await?;
        if let Err(error) = exec(
            conn,
            &migration.up_sql,
            &format!("apply migration {}", migration.version),
        )
        .await
        {
            reset_session_quietly(conn, options, true).await;
            // Re-acquire the write lock so the caller's
            // commit/rollback bookkeeping has a transaction to
            // end; the dirty row stays and blocks later runs.
            let _ = begin_immediate(conn, options).await;
            // No-transaction SQL cannot be retried safely
            // (it may have partially applied), but lock
            // contention is still LockTimeout, not a
            // cryptic database error.
            return Err(map_lock_timeout(error, options));
        }
        if let Err(error) = check_foreign_keys(conn, migration, options).await {
            reset_session_quietly(conn, options, true).await;
            let _ = begin_immediate(conn, options).await;
            return Err(error);
        }
        // Session state the migration changed (attachments,
        // temp objects, any pragma form the pre-scan cannot
        // see) is reset while still outside a transaction —
        // the only point `foreign_keys` can be restored —
        // before the tracking update re-acquires the lock.
        if let Err(error) = retry_busy(conn, options, |conn| {
            let options = options.clone();
            Box::pin(async move { reset_session(conn, &options, true).await })
        })
        .await
        {
            let _ = begin_immediate(conn, options).await;
            return Err(error);
        }
        begin_immediate(conn, options).await?;
        let elapsed = elapsed_ms(started);
        let version = migration.version;
        retry_busy(conn, options, |conn| {
            Box::pin(async move {
                sqlx::query(
                    "UPDATE main._relora_migrations SET success = 1, execution_ms = ? WHERE version = ?",
                )
                .bind(elapsed)
                .bind(version)
                .execute(conn)
                .await
                .map_err(|e| Error::database("mark migration successful", e))?;
                Ok(())
            })
        })
        .await
        .map_err(|source| dirty_record_failed(migration, source))?;
        return fetch_record(conn, options, migration.version).await;
    }
    // Transactional migration under lock contention
    // (audit11 M1): a pre-existing reader on a table the
    // migration touches makes its SQL fail
    // `SQLITE_LOCKED` instantly on a shared-cache
    // in-memory database, bypassing `busy_timeout`.
    // Rolling back to the savepoint makes retrying the
    // whole migration safe, so contention is waited out
    // until the lock deadline instead of surfacing as a
    // cryptic database error.
    let deadline = lock_deadline(options);
    let mut backoff = Duration::from_millis(2);
    loop {
        exec(conn, "SAVEPOINT relora_migration", "savepoint").await?;
        let result = async {
            exec(
                conn,
                &migration.up_sql,
                &format!("apply migration {}", migration.version),
            )
            .await?;
            check_foreign_keys(conn, migration, options).await?;
            insert_record(conn, migration, options, Some(elapsed_ms(started)), true).await
        }
        .await;
        match result {
            Ok(()) => {
                retry_busy(conn, options, |conn| {
                    Box::pin(async move {
                        exec(conn, "RELEASE relora_migration", "release savepoint").await
                    })
                })
                .await?;
                retry_busy(conn, options, |conn| {
                    let options = options.clone();
                    Box::pin(async move { reset_session(conn, &options, false).await })
                })
                .await?;
                return fetch_record(conn, options, migration.version).await;
            }
            Err(error) => {
                rollback_to_savepoint(conn, options, deadline).await;
                reset_session_quietly_until(conn, options, false, deadline).await;
                if is_busy(&error) && sleep_before_lock_retry(deadline, &mut backoff).await {
                    continue;
                }
                return Err(map_lock_timeout(error, options));
            }
        }
    }
}

/// No-transaction revert: dirty-record, execute outside
/// a transaction, delete the record (see module docs).
async fn revert_one_no_transaction(
    conn: &mut SqliteConnection,
    migration: &Migration,
    options: &crate::report::MigratorOptions,
) -> Result<()> {
    commit(conn, options, "commit before no-transaction revert").await?;
    begin_immediate(conn, options).await?;
    let version = migration.version;
    retry_busy(conn, options, |conn| {
        Box::pin(async move {
            sqlx::query("UPDATE main._relora_migrations SET success = 0 WHERE version = ?")
                .bind(version)
                .execute(conn)
                .await
                .map_err(|e| Error::database("mark migration dirty", e))?;
            Ok(())
        })
    })
    .await
    .map_err(|source| dirty_record_failed(migration, source))?;
    commit(conn, options, "commit dirty record").await?;
    if let Err(error) = exec(
        conn,
        &migration.down_sql,
        &format!("revert migration {}", migration.version),
    )
    .await
    {
        reset_session_quietly(conn, options, true).await;
        let _ = begin_immediate(conn, options).await;
        // No-transaction SQL cannot be retried safely
        // (it may have partially applied), but lock
        // contention is still LockTimeout, not a
        // cryptic database error.
        return Err(map_lock_timeout(error, options));
    }
    if let Err(error) = check_foreign_keys(conn, migration, options).await {
        reset_session_quietly(conn, options, true).await;
        let _ = begin_immediate(conn, options).await;
        return Err(error);
    }
    if let Err(error) = retry_busy(conn, options, |conn| {
        let options = options.clone();
        Box::pin(async move { reset_session(conn, &options, true).await })
    })
    .await
    {
        let _ = begin_immediate(conn, options).await;
        return Err(error);
    }
    begin_immediate(conn, options).await?;
    let version = migration.version;
    retry_busy(conn, options, |conn| {
        Box::pin(async move {
            sqlx::query("DELETE FROM main._relora_migrations WHERE version = ?")
                .bind(version)
                .execute(conn)
                .await
                .map_err(|e| Error::database("delete migration record", e))?;
            Ok(())
        })
    })
    .await
    .map_err(|source| dirty_record_failed(migration, source))?;
    Ok(())
}

/// Reverts one migration; same transaction contract as
/// [`apply_one_sqlite`].
pub(in crate::sqlite) async fn revert_one_sqlite(
    conn: &mut SqliteConnection,
    migration: &Migration,
    options: &crate::report::MigratorOptions,
) -> Result<()> {
    if migration.down_no_transaction() {
        return revert_one_no_transaction(conn, migration, options).await;
    }
    // Same savepoint-retry under lock contention as
    // `apply_one_sqlite` (audit11 M1).
    let deadline = lock_deadline(options);
    let mut backoff = Duration::from_millis(2);
    loop {
        exec(conn, "SAVEPOINT relora_migration", "savepoint").await?;
        let result = async {
            exec(
                conn,
                &migration.down_sql,
                &format!("revert migration {}", migration.version),
            )
            .await?;
            check_foreign_keys(conn, migration, options).await?;
            sqlx::query("DELETE FROM main._relora_migrations WHERE version = ?")
                .bind(migration.version)
                .execute(&mut *conn)
                .await
                .map_err(|e| Error::database("delete migration record", e))?;
            Ok(())
        }
        .await;
        match result {
            Ok(()) => {
                retry_busy(conn, options, |conn| {
                    Box::pin(async move {
                        exec(conn, "RELEASE relora_migration", "release savepoint").await
                    })
                })
                .await?;
                return retry_busy(conn, options, |conn| {
                    let options = options.clone();
                    Box::pin(async move { reset_session(conn, &options, false).await })
                })
                .await;
            }
            Err(error) => {
                rollback_to_savepoint(conn, options, deadline).await;
                reset_session_quietly_until(conn, options, false, deadline).await;
                if is_busy(&error) && sleep_before_lock_retry(deadline, &mut backoff).await {
                    continue;
                }
                return Err(map_lock_timeout(error, options));
            }
        }
    }
}

/// Wraps a tracking-record failure around a no-transaction
/// migration: the database state is unknown/dirty and needs
/// manual inspection plus repair.
fn dirty_record_failed(migration: &Migration, source: Error) -> Error {
    Error::DirtyRecordFailed {
        version: migration.version,
        name: migration.name.clone(),
        source: Box::new(source),
    }
}
