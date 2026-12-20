//! Database execution helpers: locking, tracking table, apply/revert.
//!
//! All SQL that touches user migration files runs through
//! `sqlx::raw_sql` with an explicit `AssertSqlSafe` wrapper: migration
//! files are trusted developer-authored SQL, never user input.

use std::time::Instant;

use sqlx::{Acquire, PgConnection, Row};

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

pub(crate) async fn unlock(conn: &mut PgConnection) {
    let result = sqlx::query_scalar::<_, bool>("SELECT pg_advisory_unlock($1)")
        .bind(LOCK_KEY)
        .fetch_one(&mut *conn)
        .await;
    if let Err(error) = result {
        tracing::warn!(%error, "failed to release migration advisory lock");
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

#[tracing::instrument(skip_all, fields(version = migration.version, name = %migration.name))]
pub(crate) async fn apply_one(
    conn: &mut PgConnection,
    migration: &Migration,
) -> Result<AppliedMigration> {
    let started = Instant::now();
    if migration.up_no_transaction() {
        let exec = sqlx::raw_sql(sqlx::AssertSqlSafe(migration.up_sql.as_str()))
            .execute(&mut *conn)
            .await;
        let execution_ms = elapsed_ms(started);
        match exec {
            Ok(_) => insert_record(conn, migration, execution_ms, true).await?,
            Err(error) => {
                // Record the dirty state so later runs stop and demand
                // manual intervention plus repair.
                let _ = insert_record(conn, migration, execution_ms, false).await;
                return Err(Error::database(
                    format!("apply migration {}", migration.id()),
                    error,
                ));
            }
        }
    } else {
        let mut tx = conn
            .begin()
            .await
            .map_err(|e| Error::database("begin migration transaction", e))?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(migration.up_sql.as_str()))
            .execute(&mut *tx)
            .await
            .map_err(|e| Error::database(format!("apply migration {}", migration.id()), e))?;
        let execution_ms = elapsed_ms(started);
        insert_record(&mut tx, migration, execution_ms, true).await?;
        tx.commit()
            .await
            .map_err(|e| Error::database("commit migration transaction", e))?;
    }
    tracing::info!(
        version = migration.version,
        name = %migration.name,
        "migration applied"
    );
    Ok(AppliedMigration {
        version: migration.version,
        name: migration.name.clone(),
        checksum: migration.checksum(),
        applied_at: String::new(),
        execution_ms: Some(elapsed_ms(started)),
        success: true,
    })
}

#[tracing::instrument(skip_all, fields(version = migration.version, name = %migration.name))]
pub(crate) async fn revert_one(conn: &mut PgConnection, migration: &Migration) -> Result<()> {
    if migration.down_no_transaction() {
        sqlx::raw_sql(sqlx::AssertSqlSafe(migration.down_sql.as_str()))
            .execute(&mut *conn)
            .await
            .map_err(|e| Error::database(format!("revert migration {}", migration.id()), e))?;
        delete_record(conn, migration.version).await?;
    } else {
        let mut tx = conn
            .begin()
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
) -> Result<()> {
    sqlx::query(
        "INSERT INTO _relora_migrations (version, name, checksum, execution_ms, success) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(migration.version)
    .bind(&migration.name)
    .bind(migration.checksum())
    .bind(execution_ms)
    .bind(success)
    .execute(&mut *conn)
    .await
    .map_err(|e| Error::database("record applied migration", e))?;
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
