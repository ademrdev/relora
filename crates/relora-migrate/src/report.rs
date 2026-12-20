//! Report and option types returned by the migration runner.

use std::time::Duration;

use crate::migration::Migration;

/// Runner options.
#[derive(Debug, Clone)]
pub struct MigratorOptions {
    /// Allow pending migrations older than the latest applied version.
    pub allow_out_of_order: bool,
    /// How long to wait for the advisory lock before failing.
    pub lock_timeout: Duration,
}

impl Default for MigratorOptions {
    fn default() -> Self {
        Self {
            allow_out_of_order: false,
            lock_timeout: Duration::from_secs(30),
        }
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
