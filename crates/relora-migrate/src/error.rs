//! Typed errors for the migration runner.
//!
//! Every variant carries the context needed to act on it (migration
//! version, file name) without embedding SQL text or parameter values,
//! so errors are safe to log and display.

use std::path::PathBuf;

/// Errors returned by the migration runner.
#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A migration file name does not match
    /// `<version>_<name>.up.sql` / `<version>_<name>.down.sql`.
    #[error("invalid migration file name: {file_name}")]
    InvalidFileName {
        /// The offending file name.
        file_name: String,
    },

    /// A migration version is not a valid UTC timestamp
    /// (`YYYYMMDDHHMMSS` with a real calendar date and time).
    #[error("invalid migration version {version}: expected a UTC timestamp YYYYMMDDHHMMSS")]
    InvalidVersion {
        /// The offending version.
        version: i64,
    },

    /// The irreversible marker is malformed or mixed with executable SQL.
    #[error(
        "invalid irreversible marker in migration {version}_{name}: \
         the down file must contain only the marker line and comments"
    )]
    InvalidIrreversibleMarker {
        /// Migration version.
        version: i64,
        /// Migration name.
        name: String,
    },

    /// The down file has no executable SQL and no exact irreversible
    /// marker, so reverting would silently do nothing (audit A2-H2).
    #[error(
        "down migration {version}_{name} has no executable SQL and no \
         exact '-- relora:irreversible <reason>' marker; write reverse \
         SQL or mark it irreversible"
    )]
    EmptyDown {
        /// Migration version.
        version: i64,
        /// Migration name.
        name: String,
    },

    /// The up file has no executable SQL, so applying it would
    /// silently do nothing while recording success (audit A3-H1).
    #[error(
        "up migration {version}_{name} has no executable SQL; \
         write forward SQL before running"
    )]
    EmptyUp {
        /// Migration version.
        version: i64,
        /// Migration name.
        name: String,
    },

    /// An applied migration was renamed in the source.
    #[error(
        "applied migration {version} was renamed: recorded as '{applied_name}', \
         source name is '{source_name}'; rename it back or repair with a reason"
    )]
    NameMismatch {
        /// Migration version.
        version: i64,
        /// Name recorded when applied.
        applied_name: String,
        /// Name in the current source.
        source_name: String,
    },

    /// Repair targeted a version that is not applied or not in source.
    #[error("cannot repair migration {version}: not applied or missing from source")]
    RepairUnknownVersion {
        /// Requested version.
        version: i64,
    },

    /// A no-transaction migration failed and its dirty state could not
    /// be recorded, so the database state is unknown.
    #[error(
        "migration {version}_{name} failed outside a transaction and its \
         dirty state could not be recorded; inspect the database manually"
    )]
    DirtyRecordFailed {
        /// Migration version.
        version: i64,
        /// Migration name.
        name: String,
        /// Error recording the dirty state (sanitized in Display).
        #[source]
        source: Box<Error>,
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

    /// Internal invariant violated (a bug in Relora, not user error).
    #[error("internal migration runner error: {message}")]
    InternalState {
        /// What invariant was violated; never contains data values.
        message: String,
    },

    /// Repair was requested without a reason.
    #[error("repair requires a non-empty reason")]
    RepairReasonRequired,

    /// A database operation failed.
    ///
    /// Display is sanitized: it carries the operation plus safe
    /// metadata (SQLSTATE, constraint name) and never the underlying
    /// error message, which can embed data values (for example the
    /// conflicting key in a unique-violation detail). The full error
    /// remains available through the `source()` chain for callers who
    /// explicitly opt in.
    #[error("database error during {operation}{detail}")]
    Database {
        /// Operation being performed, e.g. `apply migration 20261220220000`.
        operation: String,
        /// Sanitized suffix such as ` (SQLSTATE 23505, constraint x)`.
        detail: String,
        /// Underlying sqlx error.
        #[source]
        source: sqlx::Error,
    },
}

impl Error {
    /// Wraps a sqlx error with operation context.
    pub(crate) fn database(operation: impl Into<String>, source: sqlx::Error) -> Self {
        let detail = sanitized_detail(&source);
        Self::Database {
            operation: operation.into(),
            detail,
            source,
        }
    }
}

/// Result type for migration operations.
pub type Result<T> = std::result::Result<T, Error>;

pub use crate::error_debug::sanitized_detail;
