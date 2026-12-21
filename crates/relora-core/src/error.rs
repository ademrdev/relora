//! The single typed error for Relora.
//!
//! Every variant is safe to log and display: messages carry only
//! structural metadata (table, column, constraint names, SQLSTATE
//! codes) and never fetched data values, SQL text, or parameter
//! values. The one deliberate exception is
//! [`Error::Conflict`]'s `id`: the primary key the caller itself
//! supplied, included so the conflicting row can be identified in
//! logs the caller controls — unless the primary-key column is
//! `sensitive`, in which case `id` is `"<redacted>"`.
//! Database errors keep the underlying driver error in the
//! [`std::error::Error::source`] chain for callers who explicitly opt
//! in; neither `Display` nor `Debug` prints it, because driver
//! messages can embed conflicting key values.

use std::fmt;

/// The category of a database constraint violation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ConstraintKind {
    /// Unique index / primary-key violation (SQLSTATE 23505).
    Unique,
    /// Foreign-key violation (SQLSTATE 23503).
    ForeignKey,
    /// NOT NULL violation (SQLSTATE 23502).
    NotNull,
    /// CHECK constraint violation (SQLSTATE 23514).
    Check,
    /// Exclusion constraint violation (SQLSTATE 23P01).
    Exclusion,
    /// Any other integrity constraint violation (SQLSTATE class 23).
    Other,
}

impl ConstraintKind {
    /// Maps a SQLSTATE code to a constraint kind, if it is an
    /// integrity-constraint violation (class `23`).
    #[must_use]
    pub fn from_sqlstate(code: &str) -> Option<Self> {
        match code {
            "23505" => Some(Self::Unique),
            "23503" => Some(Self::ForeignKey),
            "23502" => Some(Self::NotNull),
            "23514" => Some(Self::Check),
            "23P01" => Some(Self::Exclusion),
            other if other.starts_with("23") => Some(Self::Other),
            _ => None,
        }
    }

    /// Short human-readable label, e.g. `unique`.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Unique => "unique",
            Self::ForeignKey => "foreign key",
            Self::NotNull => "not null",
            Self::Check => "check",
            Self::Exclusion => "exclusion",
            Self::Other => "constraint",
        }
    }
}

impl fmt::Display for ConstraintKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Details of a database constraint violation.
///
/// Carries only structural metadata reported by the database
/// (constraint, table, and column names plus the SQLSTATE code);
/// never the offending values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConstraintViolation {
    /// Which kind of constraint was violated.
    pub kind: ConstraintKind,
    /// Constraint name, when the database reports one.
    pub constraint: Option<String>,
    /// Table name, when the database reports one.
    pub table: Option<String>,
    /// Column name, when the database reports one.
    pub column: Option<String>,
    /// SQLSTATE code, e.g. `23505`.
    pub sqlstate: String,
}

impl fmt::Display for ConstraintViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} constraint violation", self.kind)?;
        if let Some(constraint) = &self.constraint {
            write!(f, " ({constraint})")?;
        }
        if let Some(table) = &self.table {
            write!(f, " on table {table}")?;
            if let Some(column) = &self.column {
                write!(f, ".{column}")?;
            }
        }
        write!(f, " [SQLSTATE {}]", self.sqlstate)
    }
}

/// Errors returned by Relora operations.
#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A query expected exactly one row but found none.
    #[error("no row found in table {table}")]
    NotFound {
        /// Table that was queried (empty when unknown, e.g. raw SQL).
        table: String,
    },

    /// A query expected at most one row but found several.
    #[error("expected at most one row in table {table}, found multiple")]
    MultipleRows {
        /// Table that was queried (empty when unknown, e.g. raw SQL).
        table: String,
    },

    /// Optimistic-locking conflict: the row's version no longer
    /// matches, or the row was concurrently modified or deleted.
    ///
    /// `id` is the primary key rendered as text; it is an identifier
    /// the caller already supplied, not a fetched data value. A
    /// `sensitive` primary key renders as `"<redacted>"`.
    #[error("version conflict updating {table} row {id}")]
    Conflict {
        /// Table being updated.
        table: String,
        /// Primary key of the conflicting row, rendered as text
        /// (`"<redacted>"` for a sensitive primary key).
        id: String,
    },

    /// No pooled connection became available within the acquire
    /// timeout.
    #[error("timed out waiting for a database connection from the pool")]
    PoolTimeout,

    /// Serialization failure (SQLSTATE 40001): a concurrent
    /// transaction made this one unserializable. Retry the whole
    /// transaction.
    #[error("serialization failure; retry the transaction [SQLSTATE 40001]")]
    SerializationFailure,

    /// Deadlock detected (SQLSTATE 40P01): Postgres aborted this
    /// transaction to break a lock cycle. Retry the whole
    /// transaction.
    #[error("deadlock detected; retry the transaction [SQLSTATE 40P01]")]
    Deadlock,

    /// A lock could not be acquired within the configured wait:
    /// Postgres SQLSTATE 55P03 (e.g. `NOWAIT` row locking or a
    /// `lock_timeout` expiry), or SQLite `SQLITE_BUSY` /
    /// `SQLITE_LOCKED` past `busy_timeout`. Retryable.
    #[error("could not acquire lock within the configured timeout; retry the operation")]
    LockTimeout,

    /// The statement exceeded the configured statement timeout
    /// (SQLSTATE 57014).
    #[error("statement timed out [SQLSTATE 57014]")]
    QueryTimeout,

    /// A statement (or savepoint/stream producer) inside a
    /// transaction was dropped mid-flight — caught
    /// cancellation/timeout, or producer death — so whether it
    /// succeeded, failed, or aborted the transaction
    /// server-side is unknown. The transaction is rolled back
    /// and this error returned instead of risking a silent
    /// rollback reported as success (or committing work the
    /// caller believed cancelled). It is deliberately
    /// distinguishable from every known statement error and
    /// is *not* [`Error::is_retryable`]: the unknown cause
    /// might be a serialization failure a retry would fix,
    /// but might equally be a constraint violation or timeout
    /// it would not, so automatic retry does not trigger on
    /// it. (When the actual statement error is later drained
    /// from the connection, that known error replaces this
    /// one and its retryability is preserved.) Retrying the
    /// whole transaction manually is safe with respect to
    /// this transaction — it was rolled back — if the caller
    /// knows the work is re-runnable. `operation` names the
    /// in-flight operation only, never SQL or values.
    #[error(
        "transaction rolled back: {operation} was cancelled or lost \
         mid-flight, so its outcome is unknown"
    )]
    UnknownOutcome {
        /// In-flight operation label, e.g. `execute query`.
        operation: String,
    },

    /// A database integrity constraint was violated.
    #[error("{0}")]
    Constraint(Box<ConstraintViolation>),

    /// A database operation failed for a reason other than a
    /// constraint violation. See [`DatabaseError`] for the
    /// sanitization rules.
    #[error("{0}")]
    Database(#[source] Box<DatabaseError>),

    /// A query could not be built or is not valid to execute
    /// (for example an update with no fields, or an invalid
    /// identifier). The message never contains data values.
    #[error("invalid query: {message}")]
    InvalidQuery {
        /// What is wrong with the query.
        message: String,
    },

    /// Configuration is invalid (for example a malformed connection
    /// string or an out-of-range pool option). The message never
    /// contains credentials.
    #[error("invalid configuration: {message}")]
    InvalidConfig {
        /// What is wrong with the configuration.
        message: String,
    },

    /// A database value could not be decoded into the model's field
    /// type. The message names types only, never the value itself.
    #[error("cannot decode column {column}: {message}")]
    Decode {
        /// Column being decoded.
        column: String,
        /// Why decoding failed (type names only).
        message: String,
    },

    /// A value could not be encoded for the database. The message
    /// names types only, never the value itself.
    #[error("cannot encode value: {message}")]
    Encode {
        /// Why encoding failed (type names only).
        message: String,
    },
}

/// Details of a database operation failure.
///
/// `Display` and `Debug` are sanitized: they show the operation
/// plus safe metadata (SQLSTATE, constraint, table, column) and
/// never the underlying driver message, which can embed data
/// values. The driver error remains available through
/// [`std::error::Error::source`] on [`Error::Database`] for
/// explicit opt-in.
pub struct DatabaseError {
    /// Operation being performed, e.g. `fetch models`.
    /// Never contains SQL text or values.
    pub operation: String,
    /// SQLSTATE code, when the database reported one.
    pub sqlstate: Option<String>,
    /// Constraint name, when reported.
    pub constraint: Option<String>,
    /// Table name, when reported.
    pub table: Option<String>,
    /// Column name, when reported.
    pub column: Option<String>,
    /// Underlying driver error (excluded from Display/Debug).
    pub source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl std::error::Error for DatabaseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_ref()
            .map(|source| &**source as &(dyn std::error::Error + 'static))
    }
}

impl fmt::Display for DatabaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "database error during {}{}",
            self.operation,
            database_detail(
                self.sqlstate.as_deref(),
                self.constraint.as_deref(),
                self.table.as_deref(),
                self.column.as_deref(),
            )
        )
    }
}

impl fmt::Debug for DatabaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DatabaseError")
            .field("operation", &self.operation)
            .field("sqlstate", &self.sqlstate)
            .field("constraint", &self.constraint)
            .field("table", &self.table)
            .field("column", &self.column)
            .field(
                "source",
                &self.source.as_ref().map(|_| "<redacted driver error>"),
            )
            .finish()
    }
}

/// Builds the sanitized ` (SQLSTATE ..., constraint ...)` suffix for
/// [`Error::Database`].
fn database_detail(
    sqlstate: Option<&str>,
    constraint: Option<&str>,
    table: Option<&str>,
    column: Option<&str>,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(code) = sqlstate {
        parts.push(format!("SQLSTATE {code}"));
    }
    if let Some(name) = constraint {
        parts.push(format!("constraint {name}"));
    }
    if let Some(name) = table {
        match column {
            Some(col) => parts.push(format!("table {name}.{col}")),
            None => parts.push(format!("table {name}")),
        }
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" ({})", parts.join(", "))
    }
}

/// Coarse category of an [`Error`], for matching without caring
/// about payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// [`Error::NotFound`].
    NotFound,
    /// [`Error::MultipleRows`].
    MultipleRows,
    /// [`Error::Conflict`].
    Conflict,
    /// [`Error::PoolTimeout`].
    PoolTimeout,
    /// [`Error::SerializationFailure`].
    SerializationFailure,
    /// [`Error::Deadlock`].
    Deadlock,
    /// [`Error::LockTimeout`].
    LockTimeout,
    /// [`Error::QueryTimeout`].
    QueryTimeout,
    /// [`Error::UnknownOutcome`].
    UnknownOutcome,
    /// [`Error::Constraint`].
    Constraint,
    /// [`Error::Database`].
    Database,
    /// [`Error::InvalidQuery`].
    InvalidQuery,
    /// [`Error::InvalidConfig`].
    InvalidConfig,
    /// [`Error::Decode`].
    Decode,
    /// [`Error::Encode`].
    Encode,
}

impl Error {
    /// The coarse category of this error.
    #[must_use]
    pub const fn kind(&self) -> ErrorKind {
        match self {
            Self::NotFound { .. } => ErrorKind::NotFound,
            Self::MultipleRows { .. } => ErrorKind::MultipleRows,
            Self::Conflict { .. } => ErrorKind::Conflict,
            Self::PoolTimeout => ErrorKind::PoolTimeout,
            Self::SerializationFailure => ErrorKind::SerializationFailure,
            Self::Deadlock => ErrorKind::Deadlock,
            Self::LockTimeout => ErrorKind::LockTimeout,
            Self::QueryTimeout => ErrorKind::QueryTimeout,
            Self::UnknownOutcome { .. } => ErrorKind::UnknownOutcome,
            Self::Constraint(_) => ErrorKind::Constraint,
            Self::Database(_) => ErrorKind::Database,
            Self::InvalidQuery { .. } => ErrorKind::InvalidQuery,
            Self::InvalidConfig { .. } => ErrorKind::InvalidConfig,
            Self::Decode { .. } => ErrorKind::Decode,
            Self::Encode { .. } => ErrorKind::Encode,
        }
    }

    /// `true` when retrying the whole operation/transaction may
    /// succeed: serialization failures, deadlocks, lock timeouts,
    /// and pool timeouts. (Query timeouts are excluded: the same
    /// statement would presumably time out again.
    /// [`Error::UnknownOutcome`] is excluded too: its cause is
    /// unknown, so a blind retry cannot be assumed to help.)
    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::SerializationFailure | Self::Deadlock | Self::LockTimeout | Self::PoolTimeout
        )
    }

    /// Convenience constructor for [`Error::InvalidQuery`].
    #[must_use]
    pub fn invalid_query(message: impl Into<String>) -> Self {
        Self::InvalidQuery {
            message: message.into(),
        }
    }

    /// Convenience constructor for [`Error::InvalidConfig`].
    #[must_use]
    pub fn invalid_config(message: impl Into<String>) -> Self {
        Self::InvalidConfig {
            message: message.into(),
        }
    }

    /// Convenience constructor for [`Error::Decode`].
    #[must_use]
    pub fn decode(column: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Decode {
            column: column.into(),
            message: message.into(),
        }
    }

    /// Returns `true` for a unique-constraint violation.
    #[must_use]
    pub fn is_unique_violation(&self) -> bool {
        matches!(
            self,
            Self::Constraint(v) if v.kind == ConstraintKind::Unique
        )
    }
}

/// Manual `Debug` so the boxed driver source of [`Error::Database`]
/// (whose message can embed data values) is never printed.
impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound { table } => f.debug_struct("NotFound").field("table", table).finish(),
            Self::MultipleRows { table } => f
                .debug_struct("MultipleRows")
                .field("table", table)
                .finish(),
            Self::Conflict { table, id } => f
                .debug_struct("Conflict")
                .field("table", table)
                .field("id", id)
                .finish(),
            Self::PoolTimeout => f.write_str("PoolTimeout"),
            Self::SerializationFailure => f.write_str("SerializationFailure"),
            Self::Deadlock => f.write_str("Deadlock"),
            Self::LockTimeout => f.write_str("LockTimeout"),
            Self::QueryTimeout => f.write_str("QueryTimeout"),
            Self::UnknownOutcome { operation } => f
                .debug_struct("UnknownOutcome")
                .field("operation", operation)
                .finish(),
            Self::Constraint(violation) => f.debug_tuple("Constraint").field(violation).finish(),
            Self::Database(details) => f.debug_tuple("Database").field(details).finish(),
            Self::InvalidQuery { message } => f
                .debug_struct("InvalidQuery")
                .field("message", message)
                .finish(),
            Self::InvalidConfig { message } => f
                .debug_struct("InvalidConfig")
                .field("message", message)
                .finish(),
            Self::Decode { column, message } => f
                .debug_struct("Decode")
                .field("column", column)
                .field("message", message)
                .finish(),
            Self::Encode { message } => f.debug_struct("Encode").field("message", message).finish(),
        }
    }
}

/// Result type for Relora operations.
pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constraint_kind_from_sqlstate() {
        assert_eq!(
            ConstraintKind::from_sqlstate("23505"),
            Some(ConstraintKind::Unique)
        );
        assert_eq!(
            ConstraintKind::from_sqlstate("23503"),
            Some(ConstraintKind::ForeignKey)
        );
        assert_eq!(
            ConstraintKind::from_sqlstate("23502"),
            Some(ConstraintKind::NotNull)
        );
        assert_eq!(
            ConstraintKind::from_sqlstate("23514"),
            Some(ConstraintKind::Check)
        );
        assert_eq!(
            ConstraintKind::from_sqlstate("23P01"),
            Some(ConstraintKind::Exclusion)
        );
        assert_eq!(
            ConstraintKind::from_sqlstate("23000"),
            Some(ConstraintKind::Other)
        );
        assert_eq!(ConstraintKind::from_sqlstate("42P01"), None);
        assert_eq!(ConstraintKind::from_sqlstate(""), None);
    }

    #[test]
    fn database_display_and_debug_are_sanitized() {
        let secret = "duplicate key value (email)=(victim@example.com)";
        let err = Error::Database(Box::new(DatabaseError {
            operation: "insert row".to_owned(),
            sqlstate: Some("23505".to_owned()),
            constraint: Some("users_email_key".to_owned()),
            table: Some("users".to_owned()),
            column: None,
            source: Some(Box::new(std::io::Error::other(secret))),
        }));
        let display = err.to_string();
        assert!(display.contains("SQLSTATE 23505"), "{display}");
        assert!(display.contains("users_email_key"), "{display}");
        assert!(!display.contains("victim@example.com"), "{display}");
        let debug = format!("{err:?}");
        assert!(!debug.contains("victim@example.com"), "{debug}");
        assert!(debug.contains("<redacted driver error>"), "{debug}");
        // Source remains available on explicit opt-in.
        let source = std::error::Error::source(&err).expect("source present");
        let inner = std::error::Error::source(source).expect("inner source present");
        assert!(inner.to_string().contains("victim@example.com"));
    }

    #[test]
    fn constraint_display_has_metadata_only() {
        let err = Error::Constraint(Box::new(ConstraintViolation {
            kind: ConstraintKind::Unique,
            constraint: Some("users_email_key".to_owned()),
            table: Some("users".to_owned()),
            column: Some("email".to_owned()),
            sqlstate: "23505".to_owned(),
        }));
        assert_eq!(
            err.to_string(),
            "unique constraint violation (users_email_key) on table users.email [SQLSTATE 23505]"
        );
        assert!(err.is_unique_violation());
        assert!(!Error::PoolTimeout.is_unique_violation());
    }

    #[test]
    fn kind_and_retryable() {
        assert_eq!(Error::Deadlock.kind(), ErrorKind::Deadlock);
        assert_eq!(
            Error::SerializationFailure.kind(),
            ErrorKind::SerializationFailure
        );
        assert!(Error::Deadlock.is_retryable());
        assert!(Error::SerializationFailure.is_retryable());
        assert!(Error::LockTimeout.is_retryable());
        assert!(Error::PoolTimeout.is_retryable());
        assert!(!Error::QueryTimeout.is_retryable());
        // Unknown outcome: distinguishable, not auto-retryable
        // (the cancelled statement's cause is unknown).
        let unknown = Error::UnknownOutcome {
            operation: "execute query".to_owned(),
        };
        assert_eq!(unknown.kind(), ErrorKind::UnknownOutcome);
        assert!(!unknown.is_retryable());
        assert!(unknown.to_string().contains("outcome is unknown"));
        assert!(!Error::invalid_query("x").is_retryable());
        // Conflict deliberately carries the caller-supplied pk.
        let conflict = Error::Conflict {
            table: "users".to_owned(),
            id: "42".to_owned(),
        };
        assert_eq!(conflict.kind(), ErrorKind::Conflict);
        assert!(conflict.to_string().contains("42"));
    }
}
