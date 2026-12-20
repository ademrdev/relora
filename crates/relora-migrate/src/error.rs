//! Typed errors for the migration runner.
//!
//! Every variant carries the context needed to act on it (migration
//! version, file name) without embedding SQL text or parameter values,
//! so errors are safe to log and display.

use std::path::PathBuf;

/// Errors returned by the migration runner.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A migration file name does not match
    /// `<version>_<name>.up.sql` / `<version>_<name>.down.sql`.
    #[error("invalid migration file name: {file_name}")]
    InvalidFileName {
        /// The offending file name.
        file_name: String,
    },

    /// A migration name is not a valid slug (`[a-z0-9_]+`).
    #[error("invalid migration name '{name}': use lowercase letters, digits, and underscores")]
    InvalidName {
        /// The offending name.
        name: String,
    },

    /// Two migrations share the same version.
    #[error("duplicate migration version {version}")]
    DuplicateVersion {
        /// The duplicated version.
        version: i64,
    },

    /// An up migration has no matching down migration.
    #[error("migration {version}_{name} is missing its .down.sql file")]
    MissingDown {
        /// Migration version.
        version: i64,
        /// Migration name.
        name: String,
    },

    /// A down migration exists without its up migration.
    #[error("down migration {version}_{name} has no matching .up.sql file")]
    MissingUp {
        /// Migration version.
        version: i64,
        /// Migration name.
        name: String,
    },

    /// The migrations directory could not be read.
    #[error("cannot read migrations directory {path}: {source}")]
    ReadDir {
        /// Directory that could not be read.
        path: PathBuf,
        /// Underlying IO error.
        #[source]
        source: std::io::Error,
    },

    /// A migration file could not be read.
    #[error("cannot read migration file {path}: {source}")]
    ReadFile {
        /// File that could not be read.
        path: PathBuf,
        /// Underlying IO error.
        #[source]
        source: std::io::Error,
    },

    /// An already-applied migration's files changed after it was applied.
    ///
    /// Write a new migration instead of editing an applied one, or run
    /// repair with an explicit reason if the edit was legitimate.
    #[error(
        "checksum mismatch for applied migration {version}_{name}: \
         applied {applied_checksum}, source {source_checksum}"
    )]
    ChecksumMismatch {
        /// Migration version.
        version: i64,
        /// Migration name.
        name: String,
        /// Checksum stored when the migration was applied.
        applied_checksum: String,
        /// Checksum of the current source files.
        source_checksum: String,
    },

    /// A migration recorded as applied is missing from the source.
    #[error("applied migration {version}_{name} is missing from the migration source")]
    MissingApplied {
        /// Migration version.
        version: i64,
        /// Migration name as recorded when applied.
        name: String,
    },

    /// A pending migration is older than the latest applied migration.
    #[error(
        "pending migration {version}_{name} is out of order \
         (latest applied version is {latest_applied}); \
         pass allow_out_of_order to run it anyway"
    )]
    OutOfOrder {
        /// Pending migration version.
        version: i64,
        /// Pending migration name.
        name: String,
        /// Latest applied version in the database.
        latest_applied: i64,
    },

    /// Reverting would cross a migration marked irreversible.
    #[error("migration {version}_{name} is irreversible: {reason}")]
    Irreversible {
        /// Migration version.
        version: i64,
        /// Migration name.
        name: String,
        /// Reason recorded in the down file marker.
        reason: String,
    },

    /// A previous no-transaction migration failed partway and is recorded
    /// as not successful. Manual intervention plus repair is required.
    #[error(
        "migration {version}_{name} previously failed outside a transaction \
         and is recorded as unsuccessful; fix the database manually, then repair"
    )]
    DirtyState {
        /// Migration version.
        version: i64,
        /// Migration name.
        name: String,
    },

    /// The advisory lock could not be acquired within the timeout.
    #[error("timed out after {timeout_ms}ms waiting for the migration advisory lock")]
    LockTimeout {
        /// Configured lock timeout in milliseconds.
        timeout_ms: u64,
    },

    /// Repair was requested without a reason.
    #[error("repair requires a non-empty reason")]
    RepairReasonRequired,

    /// A database operation failed.
    #[error("database error during {operation}: {source}")]
    Database {
        /// Operation being performed, e.g. `apply migration 20261220220000`.
        operation: String,
        /// Underlying sqlx error.
        #[source]
        source: sqlx::Error,
    },
}

impl Error {
    /// Wraps a sqlx error with operation context.
    pub(crate) fn database(operation: impl Into<String>, source: sqlx::Error) -> Self {
        Self::Database {
            operation: operation.into(),
            source,
        }
    }
}

/// Result type for migration operations.
pub type Result<T> = std::result::Result<T, Error>;
