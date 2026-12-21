//! Report and option types returned by the migration runner.

use std::time::Duration;

use crate::migration::Migration;

/// Runner options.
#[derive(Debug, Clone)]
pub struct MigratorOptions {
    /// Allow pending migrations older than the latest applied version.
    pub allow_out_of_order: bool,
    /// How long to wait for the migration lock before failing
    /// (Postgres advisory lock; SQLite write lock via
    /// `busy_timeout`, plus a bounded retry deadline for
    /// shared-cache in-memory `SQLITE_LOCKED` contention,
    /// which `busy_timeout` does not cover — audit11 M1).
    /// Zero fails immediately on contention; at most 24
    /// hours (see [`MigratorOptions::validate`]).
    pub lock_timeout: Duration,
    /// SQLite only: run migrations with `foreign_keys = OFF`
    /// (set before `BEGIN IMMEDIATE`, the only point where the
    /// pragma takes effect), verifying integrity with
    /// `PRAGMA foreign_key_check` after each migration and
    /// rolling that migration back on any violation.
    ///
    /// This is the SQLite-recommended procedure for table
    /// rebuilds (create new table, copy, drop old, rename),
    /// which are otherwise impossible when other tables
    /// reference the rebuilt table: with enforcement on, the
    /// `DROP` violates the referencing rows, and
    /// `defer_foreign_keys` does not save the commit either.
    /// Default `false`: enforcement stays on and foreign-key
    /// actions (cascades) fire during migrations. Enable it
    /// only for migration sets that need rebuilds — cascades
    /// do not fire while it is on, and the database must pass
    /// `foreign_key_check` beforehand: the check's scope is
    /// the whole `main` database (every table, not just the
    /// ones a migration touched; attached databases are not
    /// checked), so pre-existing violations also fail the
    /// check and roll the migration back. Ignored on
    /// Postgres.
    pub sqlite_disable_foreign_keys: bool,
}

impl Default for MigratorOptions {
    fn default() -> Self {
        Self {
            allow_out_of_order: false,
            lock_timeout: Duration::from_secs(30),
            sqlite_disable_foreign_keys: false,
        }
    }
}

impl MigratorOptions {
    /// Validates option bounds before a run/revert/repair.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::InvalidOptions`] when
    /// `lock_timeout` exceeds 24 hours (beyond that a lock
    /// wait is indistinguishable from a hang, and the
    /// millisecond conversion for SQLite's `busy_timeout`
    /// would overflow).
    pub fn validate(&self) -> crate::Result<()> {
        if self.lock_timeout > Duration::from_hours(24) {
            return Err(crate::Error::InvalidOptions {
                message: "lock_timeout must be at most 24 hours".to_owned(),
            });
        }
        Ok(())
    }

    /// `lock_timeout` in whole milliseconds, rounded up so a
    /// positive sub-millisecond timeout never becomes 0
    /// (which would mean fail-immediately on SQLite).
    #[cfg_attr(not(any(feature = "postgres", feature = "sqlite")), allow(dead_code))]
    pub(crate) fn lock_timeout_ms(&self) -> u64 {
        let millis = self.lock_timeout.as_millis();
        let ceil = millis + u128::from(!self.lock_timeout.as_nanos().is_multiple_of(1_000_000));
        u64::try_from(ceil).unwrap_or(u64::MAX)
    }
}

/// A migration recorded in `_relora_migrations`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedMigration {
    /// Timestamp version.
    pub version: i64,
    /// Slug name recorded at apply time.
    pub name: String,
    /// Checksum recorded at apply time.
    pub checksum: String,
    /// Apply timestamp (database clock, text form).
    pub applied_at: String,
    /// Execution time in milliseconds, if recorded.
    pub execution_ms: Option<i64>,
    /// False if a no-transaction migration failed partway.
    pub success: bool,
}

/// Outcome of a `run`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunReport {
    /// Migrations applied by this run, in order.
    pub applied: Vec<AppliedMigration>,
}

/// Outcome of a `revert`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RevertReport {
    /// Migrations reverted by this call, in revert order.
    pub reverted: Vec<AppliedMigration>,
    /// Steps requested; greater than `reverted.len()` when fewer
    /// migrations were applied than requested.
    pub requested: usize,
}

/// Applied and pending migrations.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    /// Migrations recorded in the database.
    pub applied: Vec<AppliedMigration>,
    /// Source migrations not yet applied, in version order.
    pub pending: Vec<Migration>,
}

/// One validation problem.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ValidationIssue {
    /// Applied migration files changed after applying.
    ChecksumMismatch {
        /// Migration version.
        version: i64,
        /// Migration name.
        name: String,
    },
    /// Applied migration missing from source.
    MissingApplied {
        /// Migration version.
        version: i64,
        /// Migration name.
        name: String,
    },
    /// Pending migration older than latest applied.
    OutOfOrder {
        /// Migration version.
        version: i64,
        /// Migration name.
        name: String,
        /// Latest applied version.
        latest_applied: i64,
    },
    /// Applied migration renamed in the source.
    NameMismatch {
        /// Migration version.
        version: i64,
        /// Name recorded when applied.
        applied_name: String,
        /// Name in the current source.
        source_name: String,
    },
    /// Previous no-transaction migration failed partway.
    DirtyState {
        /// Migration version.
        version: i64,
        /// Migration name.
        name: String,
    },
}

impl std::fmt::Display for ValidationIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ChecksumMismatch { version, name } => {
                write!(
                    f,
                    "checksum mismatch for applied migration {version}_{name}"
                )
            }
            Self::MissingApplied { version, name } => {
                write!(f, "applied migration {version}_{name} missing from source")
            }
            Self::OutOfOrder {
                version,
                name,
                latest_applied,
            } => write!(
                f,
                "pending migration {version}_{name} is out of order (latest applied {latest_applied})"
            ),
            Self::NameMismatch {
                version,
                applied_name,
                source_name,
            } => write!(
                f,
                "applied migration {version} renamed: recorded '{applied_name}', source '{source_name}'"
            ),
            Self::DirtyState { version, name } => write!(
                f,
                "migration {version}_{name} previously failed outside a transaction"
            ),
        }
    }
}

/// Outcome of `validate`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ValidationReport {
    /// Number of applied migrations.
    pub applied_count: usize,
    /// Number of pending migrations.
    pub pending_count: usize,
    /// Problems found; empty means valid.
    pub issues: Vec<ValidationIssue>,
}

impl ValidationReport {
    /// Whether validation found no problems.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.issues.is_empty()
    }
}

/// One repaired migration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairOutcome {
    /// Migration version.
    pub version: i64,
    /// Migration name.
    pub name: String,
    /// Checksum before repair.
    pub old_checksum: String,
    /// Checksum after repair.
    pub new_checksum: String,
    /// True if the record was dirty (unsuccessful) before repair.
    /// Repair marks it applied; for a dirty no-transaction revert
    /// the down SQL may already have executed, so the operator must
    /// have restored the applied state first.
    pub was_dirty: bool,
}
