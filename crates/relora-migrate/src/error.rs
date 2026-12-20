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

/// Manual `Debug`: derived Debug would embed the sqlx source error,
/// whose message/detail can contain data values (audit A2-M1).
/// Debug output is therefore sanitized exactly like Display; the
/// full source remains available via `std::error::Error::source()`
/// for callers who explicitly opt in.
impl Error {
    /// Variant name and sanitized fields for Debug output (part 1).
    fn debug_parts(&self) -> (&str, Vec<(&str, String)>) {
        match self {
            Self::InvalidFileName { file_name } => (
                "InvalidFileName",
                vec![("file_name", format!("{file_name:?}"))],
            ),
            Self::InvalidVersion { version } => {
                ("InvalidVersion", vec![("version", version.to_string())])
            }
            Self::InvalidIrreversibleMarker { version, name } => (
                "InvalidIrreversibleMarker",
                vec![
                    ("version", version.to_string()),
                    ("name", format!("{name:?}")),
                ],
            ),
            Self::EmptyDown { version, name } => (
                "EmptyDown",
                vec![
                    ("version", version.to_string()),
                    ("name", format!("{name:?}")),
                ],
            ),
            Self::NameMismatch {
                version,
                applied_name,
                source_name,
            } => (
                "NameMismatch",
                vec![
                    ("version", version.to_string()),
                    ("applied_name", format!("{applied_name:?}")),
                    ("source_name", format!("{source_name:?}")),
                ],
            ),
            Self::RepairUnknownVersion { version } => (
                "RepairUnknownVersion",
                vec![("version", version.to_string())],
            ),
            Self::DirtyRecordFailed { version, name, .. } => (
                "DirtyRecordFailed",
                vec![
                    ("version", version.to_string()),
                    ("name", format!("{name:?}")),
                    ("source", "\"<redacted>\"".to_owned()),
                ],
            ),
            Self::InvalidName { name } => ("InvalidName", vec![("name", format!("{name:?}"))]),
            Self::DuplicateVersion { version } => {
                ("DuplicateVersion", vec![("version", version.to_string())])
            }
            Self::MissingDown { version, name } => (
                "MissingDown",
                vec![
                    ("version", version.to_string()),
                    ("name", format!("{name:?}")),
                ],
            ),
            Self::MissingUp { version, name } => (
                "MissingUp",
                vec![
                    ("version", version.to_string()),
                    ("name", format!("{name:?}")),
                ],
            ),
            Self::ReadDir { path, .. } => (
                "ReadDir",
                vec![
                    ("path", format!("\"{}\"", path.display())),
                    ("source", "\"<redacted>\"".to_owned()),
                ],
            ),
            Self::ReadFile { path, .. } => (
                "ReadFile",
                vec![
                    ("path", format!("\"{}\"", path.display())),
                    ("source", "\"<redacted>\"".to_owned()),
                ],
            ),
            _ => self.debug_parts2(),
        }
    }

    /// Variant name and sanitized fields for Debug output (part 2).
    fn debug_parts2(&self) -> (&str, Vec<(&str, String)>) {
        match self {
            Self::ChecksumMismatch {
                version,
                name,
                applied_checksum,
                source_checksum,
            } => (
                "ChecksumMismatch",
                vec![
                    ("version", version.to_string()),
                    ("name", format!("{name:?}")),
                    ("applied_checksum", format!("{applied_checksum:?}")),
                    ("source_checksum", format!("{source_checksum:?}")),
                ],
            ),
            Self::MissingApplied { version, name } => (
                "MissingApplied",
                vec![
                    ("version", version.to_string()),
                    ("name", format!("{name:?}")),
                ],
            ),
            Self::OutOfOrder {
                version,
                name,
                latest_applied,
            } => (
                "OutOfOrder",
                vec![
                    ("version", version.to_string()),
                    ("name", format!("{name:?}")),
                    ("latest_applied", latest_applied.to_string()),
                ],
            ),
            Self::Irreversible {
                version,
                name,
                reason,
            } => (
                "Irreversible",
                vec![
                    ("version", version.to_string()),
                    ("name", format!("{name:?}")),
                    ("reason", format!("{reason:?}")),
                ],
            ),
            Self::DirtyState { version, name } => (
                "DirtyState",
                vec![
                    ("version", version.to_string()),
                    ("name", format!("{name:?}")),
                ],
            ),
            Self::LockTimeout { timeout_ms } => {
                ("LockTimeout", vec![("timeout_ms", timeout_ms.to_string())])
            }
            Self::InternalState { message } => {
                ("InternalState", vec![("message", format!("{message:?}"))])
            }
            Self::RepairReasonRequired => ("RepairReasonRequired", Vec::new()),
            Self::Database {
                operation, detail, ..
            } => (
                "Database",
                vec![
                    ("operation", format!("{operation:?}")),
                    ("detail", format!("{detail:?}")),
                    ("source", "\"<redacted>\"".to_owned()),
                ],
            ),
            _ => ("Error", Vec::new()),
        }
    }
}

impl std::fmt::Debug for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // (variant name, safe fields). Sources are always redacted.
        let (name, fields) = self.debug_parts();
        let mut builder = f.debug_struct(name);
        for (field, value) in &fields {
            builder.field(field, &DebugValue(value));
        }
        builder.finish()
    }
}

/// Prints a pre-formatted field value verbatim in Debug output.
struct DebugValue<'a>(&'a str);

impl std::fmt::Debug for DebugValue<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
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

/// Builds a value-free summary of a sqlx error for Display/tracing.
///
/// Only metadata that cannot contain user data is included: SQLSTATE
/// and constraint name (schema identifiers), or the error category.
#[must_use]
pub fn sanitized_detail(source: &sqlx::Error) -> String {
    match source {
        sqlx::Error::Database(db) => {
            let mut parts = Vec::new();
            if let Some(code) = db.code() {
                parts.push(format!("SQLSTATE {code}"));
            }
            if let Some(constraint) = db.constraint() {
                parts.push(format!("constraint {constraint}"));
            }
            if let Some(table) = db.table() {
                parts.push(format!("table {table}"));
            }
            // Schema identifiers and cursor position cannot contain
            // data values; detail/message/hint can, so they stay out.
            if let Some(pg) = db
                .as_error()
                .downcast_ref::<sqlx::postgres::PgDatabaseError>()
            {
                if let Some(column) = pg.column() {
                    parts.push(format!("column {column}"));
                }
                if let Some(sqlx::postgres::PgErrorPosition::Original(position)) = pg.position() {
                    parts.push(format!("position {position}"));
                }
            }
            if parts.is_empty() {
                " (database error)".to_owned()
            } else {
                format!(" ({})", parts.join(", "))
            }
        }
        sqlx::Error::Io(_) => " (io error)".to_owned(),
        sqlx::Error::Tls(_) => " (tls error)".to_owned(),
        sqlx::Error::Protocol(_) => " (protocol error)".to_owned(),
        sqlx::Error::RowNotFound => " (row not found)".to_owned(),
        sqlx::Error::PoolTimedOut => " (pool timeout)".to_owned(),
        sqlx::Error::PoolClosed => " (pool closed)".to_owned(),
        sqlx::Error::WorkerCrashed => " (worker crashed)".to_owned(),
        _ => " (database error)".to_owned(),
    }
}
