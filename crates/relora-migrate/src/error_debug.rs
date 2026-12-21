//! Sanitized `Debug` output and value-free sqlx error summaries.
//!
//! Split from `error` for the file-size standard (audit A3-M1);
//! behavior unchanged: Debug/Display never embed source messages
//! that can contain data values (audit A2-M1).

use crate::error::Error;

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
            Self::EmptyUp { version, name } => (
                "EmptyUp",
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
            Self::InvalidOptions { message } => {
                ("InvalidOptions", vec![("message", format!("{message:?}"))])
            }
            Self::TransactionControl {
                version,
                name,
                statement,
            } => (
                "TransactionControl",
                vec![
                    ("version", version.to_string()),
                    ("name", format!("{name:?}")),
                    ("statement", format!("{statement:?}")),
                ],
            ),
            Self::ForeignKeyCheckFailed {
                version,
                name,
                violations,
            } => (
                "ForeignKeyCheckFailed",
                vec![
                    ("version", version.to_string()),
                    ("name", format!("{name:?}")),
                    ("violations", violations.to_string()),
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
            _ => self.debug_parts3(),
        }
    }

    /// Variant name and sanitized fields for Debug output (part 3).
    fn debug_parts3(&self) -> (&str, Vec<(&str, String)>) {
        match self {
            Self::SessionPragma {
                version,
                name,
                pragma,
            } => (
                "SessionPragma",
                vec![
                    ("version", version.to_string()),
                    ("name", format!("{name:?}")),
                    ("pragma", format!("{pragma:?}")),
                ],
            ),
            Self::InMemoryPoolTooSmall { max_connections } => (
                "InMemoryPoolTooSmall",
                vec![("max_connections", max_connections.to_string())],
            ),
            Self::InMemoryPrivateCache => ("InMemoryPrivateCache", Vec::new()),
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
            #[cfg(feature = "postgres")]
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
