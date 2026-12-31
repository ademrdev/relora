//! Locked execution: run/revert/repair under the entry lock.

use sqlx::sqlite::SqliteConnection;

use super::db::{
    apply_one_sqlite, commit, commit_quietly, fetch_applied_sqlite, retry_busy, revert_one_sqlite,
    rollback_quietly,
};
use crate::error::{Error, Result};
use crate::migration::Migration;
use crate::migrator::Migrator;
use crate::report::{AppliedMigration, RepairOutcome, RevertReport, RunReport};

impl Migrator {
    pub(super) async fn run_sqlite_locked(&self, conn: &mut SqliteConnection) -> Result<RunReport> {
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

    pub(super) async fn revert_sqlite_locked(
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

    pub(super) async fn repair_sqlite_locked(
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
