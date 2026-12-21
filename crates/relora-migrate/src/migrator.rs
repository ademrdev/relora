//! The migration runner: strict validation, advisory locking, and
//! transactional execution against Postgres.
//!
//! Safety model: an advisory lock serializes migrators, checksums of
//! applied migrations are validated before anything runs, each
//! migration runs in its own transaction unless it opts out with
//! `-- relora:no-transaction`, and out-of-order pending migrations are
//! an error unless explicitly allowed.

#[cfg(feature = "postgres")]
use sqlx::{PgConnection, PgPool};
use std::path::Path;

#[cfg(feature = "postgres")]
use crate::db::{apply_one, fetch_applied, fetch_applied_readonly, revert_one};
use crate::error::{Error, Result};
use crate::migration::Migration;
use crate::report::{AppliedMigration, MigratorOptions, Status, ValidationIssue};
#[cfg(feature = "postgres")]
use crate::report::{RepairOutcome, RevertReport, RunReport, ValidationReport};
use crate::source::{EmbeddedMigration, load_embedded, load_filesystem};

/// Migration runner over a fixed, validated set of migrations.
#[derive(Debug, Clone)]
pub struct Migrator {
    migrations: Vec<Migration>,
    options: MigratorOptions,
}

impl Migrator {
    /// Creates a migrator from migrations, sorting and checking
    /// duplicates.
    ///
    /// # Errors
    ///
    /// Returns [`Error::DuplicateVersion`] on repeated versions.
    pub fn new(mut migrations: Vec<Migration>) -> Result<Self> {
        for migration in &migrations {
            migration.validate()?;
        }
        crate::migration::sort_and_check_duplicates(&mut migrations)?;
        Ok(Self {
            migrations,
            options: MigratorOptions::default(),
        })
    }

    /// Creates a migrator from a filesystem directory of paired files.
    ///
    /// # Errors
    ///
    /// See [`load_filesystem`].
    pub fn from_dir(dir: &Path) -> Result<Self> {
        Self::new(load_filesystem(dir)?)
    }

    /// Creates a migrator from embedded migrations.
    ///
    /// # Errors
    ///
    /// See [`load_embedded`].
    pub fn embedded(embedded: &[EmbeddedMigration]) -> Result<Self> {
        Self::new(load_embedded(embedded)?)
    }

    /// Sets runner options.
    #[must_use]
    pub fn with_options(mut self, options: MigratorOptions) -> Self {
        self.options = options;
        self
    }

    /// Runner options (crate-internal: the SQLite runner reads
    /// `lock_timeout` for its `busy_timeout`).
    #[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
    pub(crate) fn options(&self) -> &MigratorOptions {
        &self.options
    }

    /// Source migrations in version order.
    #[must_use]
    pub fn migrations(&self) -> &[Migration] {
        &self.migrations
    }

    /// Applies all pending migrations in version order.
    ///
    /// Validates checksums, missing applied migrations, dirty state,
    /// and ordering before applying anything. Each migration runs in
    /// its own transaction unless marked `no-transaction`.
    ///
    /// # Errors
    ///
    /// Returns validation errors ([`Error::ChecksumMismatch`],
    /// [`Error::MissingApplied`], [`Error::OutOfOrder`],
    /// [`Error::DirtyState`]), [`Error::LockTimeout`], or
    /// [`Error::Database`] if a migration fails (that migration is
    /// rolled back unless it opted out of transactions; earlier
    /// migrations in the same run stay applied).
    #[cfg(feature = "postgres")]
    #[tracing::instrument(skip_all)]
    pub async fn run(&self, pool: &PgPool) -> Result<RunReport> {
        let session = crate::lock::locked_connection(pool, &self.options).await?;
        let mut guard = session.guard().await;
        let result = match guard.conn() {
            Ok(conn) => self.run_locked(conn).await,
            Err(error) => Err(error),
        };
        drop(guard);
        session.finish().await;
        result
    }

    /// Reverts the most recently applied `steps` migrations.
    ///
    /// All targeted migrations are checked for irreversibility before
    /// any revert runs.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Irreversible`] if a targeted migration is
    /// marked irreversible, plus the validation and database errors
    /// described for [`Migrator::run`].
    #[cfg(feature = "postgres")]
    #[tracing::instrument(skip_all, fields(steps))]
    pub async fn revert(&self, pool: &PgPool, steps: usize) -> Result<RevertReport> {
        let session = crate::lock::locked_connection(pool, &self.options).await?;
        let mut guard = session.guard().await;
        let result = match guard.conn() {
            Ok(conn) => self.revert_locked(conn, steps).await,
            Err(error) => Err(error),
        };
        drop(guard);
        session.finish().await;
        result
    }

    /// Reports applied and pending migrations without changing anything.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure.
    #[cfg(feature = "postgres")]
    pub async fn status(&self, pool: &PgPool) -> Result<Status> {
        let mut conn = pool
            .acquire()
            .await
            .map_err(|e| Error::database("acquire connection", e))?;
        // Read-only: never create the tracking table (audit M1).
        let applied = fetch_applied_readonly(&mut conn).await?;
        Ok(self.status_from(applied))
    }

    /// Validates applied state against the source without changing
    /// anything.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure. Validation
    /// problems are reported in the returned report, not as errors.
    #[cfg(feature = "postgres")]
    pub async fn validate(&self, pool: &PgPool) -> Result<ValidationReport> {
        let status = self.status(pool).await?;
        let issues = self.validation_issues(&status.applied);
        Ok(ValidationReport {
            applied_count: status.applied.len(),
            pending_count: status.pending.len(),
            issues,
        })
    }

    /// Repairs checksum mismatches (and dirty state) after legitimate
    /// manual intervention.
    ///
    /// Updates stored checksums to the current source, records `reason`
    /// and the repair time, and marks dirty migrations successful. If
    /// `version` is given, only that migration is repaired.
    ///
    /// # Errors
    ///
    /// Returns [`Error::RepairReasonRequired`] for an empty reason,
    /// plus lock and database errors.
    #[cfg(feature = "postgres")]
    #[tracing::instrument(skip_all, fields(version = ?version))]
    pub async fn repair(
        &self,
        pool: &PgPool,
        version: Option<i64>,
        reason: &str,
    ) -> Result<Vec<RepairOutcome>> {
        if reason.trim().is_empty() {
            return Err(Error::RepairReasonRequired);
        }
        let session = crate::lock::locked_connection(pool, &self.options).await?;
        let mut guard = session.guard().await;
        let result = match guard.conn() {
            Ok(conn) => self.repair_locked(conn, version, reason).await,
            Err(error) => Err(error),
        };
        drop(guard);
        session.finish().await;
        result
    }

    #[cfg(feature = "postgres")]
    async fn run_locked(&self, conn: &mut PgConnection) -> Result<RunReport> {
        let applied = fetch_applied(conn).await?;
        self.check_strict(&applied)?;
        let pending: Vec<Migration> = self
            .migrations
            .iter()
            .filter(|m| !applied.iter().any(|a| a.version == m.version))
            .cloned()
            .collect();
        let mut report = RunReport::default();
        for migration in &pending {
            let record = apply_one(conn, migration).await?;
            report.applied.push(record);
        }
        tracing::info!(applied = report.applied.len(), "migration run complete");
        Ok(report)
    }

    #[cfg(feature = "postgres")]
    async fn revert_locked(&self, conn: &mut PgConnection, steps: usize) -> Result<RevertReport> {
        let applied = fetch_applied(conn).await?;
        self.check_strict(&applied)?;
        let targets: Vec<&AppliedMigration> = applied.iter().rev().take(steps).collect();
        // Pre-validate irreversibility before reverting anything.
        let mut plan: Vec<(&AppliedMigration, &Migration)> = Vec::new();
        for target in targets {
            let migration = self
                .migrations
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
        let mut report = RevertReport {
            requested: steps,
            ..RevertReport::default()
        };
        for (target, migration) in plan {
            revert_one(conn, migration).await?;
            report.reverted.push(target.clone());
        }
        tracing::info!(
            reverted = report.reverted.len(),
            "migration revert complete"
        );
        Ok(report)
    }

    #[cfg(feature = "postgres")]
    async fn repair_locked(
        &self,
        conn: &mut PgConnection,
        version: Option<i64>,
        reason: &str,
    ) -> Result<Vec<RepairOutcome>> {
        let applied = fetch_applied(conn).await?;
        // A targeted repair of an unknown version is an error, never
        // a silent no-op (audit M7).
        if let Some(target) = version {
            let in_applied = applied.iter().any(|a| a.version == target);
            let in_source = self.migrations.iter().any(|m| m.version == target);
            if !in_applied || !in_source {
                return Err(Error::RepairUnknownVersion { version: target });
            }
        }
        // All repairs in one transaction: all or nothing.
        let mut tx = sqlx::Acquire::begin(&mut *conn)
            .await
            .map_err(|e| Error::database("begin repair transaction", e))?;
        let mut outcomes = Vec::new();
        for record in &applied {
            if version.is_some_and(|v| v != record.version) {
                continue;
            }
            let Some(migration) = self.migrations.iter().find(|m| m.version == record.version)
            else {
                continue;
            };
            let new_checksum = migration.checksum();
            if new_checksum == record.checksum && record.success && migration.name == record.name {
                continue;
            }
            sqlx::query(
                "UPDATE _relora_migrations \
                 SET checksum = $1, name = $2, success = TRUE, \
                     repair_note = $3, repaired_at = now() \
                 WHERE version = $4",
            )
            .bind(&new_checksum)
            .bind(&migration.name)
            .bind(reason)
            .bind(record.version)
            .execute(&mut *tx)
            .await
            .map_err(|e| Error::database(format!("repair migration {}", record.version), e))?;
            tracing::warn!(
                version = record.version,
                name = %migration.name,
                "migration repaired"
            );
            outcomes.push(RepairOutcome {
                version: record.version,
                name: migration.name.clone(),
                old_checksum: record.checksum.clone(),
                new_checksum,
                was_dirty: !record.success,
            });
        }
        tx.commit()
            .await
            .map_err(|e| Error::database("commit repair transaction", e))?;
        Ok(outcomes)
    }

    #[cfg_attr(not(any(feature = "postgres", feature = "sqlite")), allow(dead_code))]
    pub(crate) fn status_from(&self, applied: Vec<AppliedMigration>) -> Status {
        let pending = self
            .migrations
            .iter()
            .filter(|m| !applied.iter().any(|a| a.version == m.version))
            .cloned()
            .collect();
        Status { applied, pending }
    }

    #[cfg_attr(not(any(feature = "postgres", feature = "sqlite")), allow(dead_code))]
    pub(crate) fn validation_issues(&self, applied: &[AppliedMigration]) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        for record in applied {
            match self.migrations.iter().find(|m| m.version == record.version) {
                None => issues.push(ValidationIssue::MissingApplied {
                    version: record.version,
                    name: record.name.clone(),
                }),
                Some(migration) => {
                    if migration.name != record.name {
                        issues.push(ValidationIssue::NameMismatch {
                            version: record.version,
                            applied_name: record.name.clone(),
                            source_name: migration.name.clone(),
                        });
                    }
                    if migration.checksum() != record.checksum {
                        issues.push(ValidationIssue::ChecksumMismatch {
                            version: record.version,
                            name: record.name.clone(),
                        });
                    }
                }
            }
            if !record.success {
                issues.push(ValidationIssue::DirtyState {
                    version: record.version,
                    name: record.name.clone(),
                });
            }
        }
        if !self.options.allow_out_of_order
            && let Some(latest) = applied.iter().map(|a| a.version).max()
        {
            for migration in &self.migrations {
                let is_applied = applied.iter().any(|a| a.version == migration.version);
                if !is_applied && migration.version < latest {
                    issues.push(ValidationIssue::OutOfOrder {
                        version: migration.version,
                        name: migration.name.clone(),
                        latest_applied: latest,
                    });
                }
            }
        }
        issues
    }

    #[cfg_attr(not(any(feature = "postgres", feature = "sqlite")), allow(dead_code))]
    pub(crate) fn check_strict(&self, applied: &[AppliedMigration]) -> Result<()> {
        if let Some(issue) = self.validation_issues(applied).into_iter().next() {
            return Err(match issue {
                ValidationIssue::ChecksumMismatch { version, name } => {
                    let applied_checksum = applied
                        .iter()
                        .find(|a| a.version == version)
                        .map_or_else(String::new, |a| a.checksum.clone());
                    let source_checksum = self
                        .migrations
                        .iter()
                        .find(|m| m.version == version)
                        .map_or_else(String::new, Migration::checksum);
                    Error::ChecksumMismatch {
                        version,
                        name,
                        applied_checksum,
                        source_checksum,
                    }
                }
                ValidationIssue::MissingApplied { version, name } => {
                    Error::MissingApplied { version, name }
                }
                ValidationIssue::OutOfOrder {
                    version,
                    name,
                    latest_applied,
                } => Error::OutOfOrder {
                    version,
                    name,
                    latest_applied,
                },
                ValidationIssue::DirtyState { version, name } => {
                    Error::DirtyState { version, name }
                }
                ValidationIssue::NameMismatch {
                    version,
                    applied_name,
                    source_name,
                } => Error::NameMismatch {
                    version,
                    applied_name,
                    source_name,
                },
            });
        }
        Ok(())
    }
}
