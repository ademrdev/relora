//! Mapping sqlx errors to Relora's typed, sanitized [`Error`].
//!
//! SQLite constraint violations become [`Error::Constraint`]
//! (kind from the extended result code); `SQLITE_BUSY` /
//! `SQLITE_LOCKED` past `busy_timeout` become
//! [`Error::LockTimeout`] (retryable, like Postgres lock
//! timeouts); pool timeouts become [`Error::PoolTimeout`];
//! everything else becomes [`Error::Database`] whose
//! `Display`/`Debug` never include the driver message (which can
//! embed data values, e.g. the conflicting key in a unique
//! violation). The SQLite extended result code is carried in
//! the `sqlstate` field, documented as such.

use relora_core::{ConstraintKind, ConstraintViolation, DatabaseError, Error};

/// Classifies a SQLite result code (primary or extended).
///
/// Extended codes pack `primary | (subtype << 8)`, so
/// classification keys on the primary byte first: every
/// `SQLITE_BUSY_*` (recovery 261, snapshot 517, timeout 773)
/// and `SQLITE_LOCKED_*` (shared-cache 262, vtab 518) is a
/// lock timeout, and every `SQLITE_CONSTRAINT_*` is a
/// constraint violation whose kind comes from the subtype
/// (check 275, commithook 531, foreignkey 787, function
/// 1043, notnull 1299, primarykey 1555, trigger 1811,
/// unique 2067, vtab 2323, rowid 2579, pinned 2835,
/// datatype 3091; unknown subtypes are `Other`). Matching
/// only the exact codes seen in testing would let the rarer
/// extended forms fall through to a generic database error
/// and lose retryability/kind.
fn classify(code: i64) -> Option<Classified> {
    match code & 0xff {
        // SQLITE_BUSY / SQLITE_LOCKED, any extended form.
        5 | 6 => Some(Classified::LockTimeout),
        // SQLITE_CONSTRAINT, kind by extended subtype.
        19 => Some(Classified::Constraint(match code {
            2067 | 1555 | 2579 => ConstraintKind::Unique,
            787 => ConstraintKind::ForeignKey,
            1299 => ConstraintKind::NotNull,
            275 => ConstraintKind::Check,
            _ => ConstraintKind::Other,
        })),
        _ => None,
    }
}

/// What a SQLite result code means in Relora terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Classified {
    /// Busy/locked past `busy_timeout`: retryable.
    LockTimeout,
    /// Constraint violation of this kind.
    Constraint(ConstraintKind),
}

/// Whether a sqlx error is SQLite lock contention
/// (`SQLITE_BUSY` / `SQLITE_LOCKED`, any extended form):
/// the retryable condition the bounded lock-wait loops
/// key on. Shared-cache table locks return
/// `SQLITE_LOCKED_SHAREDCACHE` immediately — SQLite's
/// busy handler (and thus `busy_timeout`) does not cover
/// them — so waiting out contention on an in-memory
/// database is Relora's job, not the driver's.
pub(crate) fn is_busy_locked(err: &sqlx::Error) -> bool {
    match err {
        sqlx::Error::Database(db_err) => db_err
            .code()
            .and_then(|code| code.parse::<i64>().ok())
            .is_some_and(|code| matches!(code & 0xff, 5 | 6)),
        _ => false,
    }
}

/// Maps a sqlx error to a Relora error for the given operation.
/// `operation` is a static label like `fetch models`; it must
/// never contain SQL text or values.
pub(crate) fn map_error(operation: &'static str, err: sqlx::Error) -> Error {
    match err {
        sqlx::Error::PoolTimedOut => Error::PoolTimeout,
        sqlx::Error::RowNotFound => Error::NotFound {
            table: String::new(),
        },
        sqlx::Error::Database(db_err) => {
            let code_text = db_err.code().map(std::borrow::Cow::into_owned);
            let code = code_text
                .as_deref()
                .and_then(|text| text.parse::<i64>().ok());
            match code.and_then(classify) {
                Some(Classified::LockTimeout) => return Error::LockTimeout,
                Some(Classified::Constraint(kind)) => {
                    return Error::Constraint(Box::new(ConstraintViolation {
                        kind,
                        // SQLite does not report constraint/table/
                        // column names structurally; the message
                        // (which names them, and can embed values)
                        // stays in the source chain only.
                        constraint: None,
                        table: None,
                        column: None,
                        sqlstate: code_text.unwrap_or_default(),
                    }));
                }
                None => {}
            }
            Error::Database(Box::new(DatabaseError {
                operation: operation.to_owned(),
                sqlstate: code_text,
                constraint: None,
                table: None,
                column: None,
                source: Some(db_err.into_error()),
            }))
        }
        other => Error::Database(Box::new(DatabaseError {
            operation: operation.to_owned(),
            sqlstate: None,
            constraint: None,
            table: None,
            column: None,
            source: Some(Box::new(other)),
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_timeout_maps() {
        assert!(matches!(
            map_error("acquire connection", sqlx::Error::PoolTimedOut),
            Error::PoolTimeout
        ));
    }

    #[test]
    fn extended_codes_classify_by_primary_byte() {
        // Every BUSY/LOCKED extended form is a lock timeout.
        for code in [5, 261, 517, 773, 6, 262, 518] {
            assert_eq!(classify(code), Some(Classified::LockTimeout), "{code}");
        }
        // Constraint kinds, including the rarer subtypes.
        for (code, kind) in [
            (19, ConstraintKind::Other),
            (275, ConstraintKind::Check),
            (531, ConstraintKind::Other),
            (787, ConstraintKind::ForeignKey),
            (1043, ConstraintKind::Other),
            (1299, ConstraintKind::NotNull),
            (1555, ConstraintKind::Unique),
            (1811, ConstraintKind::Other),
            (2067, ConstraintKind::Unique),
            (2323, ConstraintKind::Other),
            (2579, ConstraintKind::Unique),
            (2835, ConstraintKind::Other),
            (3091, ConstraintKind::Other),
        ] {
            assert_eq!(classify(code), Some(Classified::Constraint(kind)), "{code}");
        }
        // Non-lock, non-constraint codes stay generic database
        // errors (readonly 8/264, full 13, ioerr 10/266).
        for code in [1, 8, 264, 10, 266, 13, 14] {
            assert_eq!(classify(code), None, "{code}");
        }
    }

    #[test]
    fn other_errors_are_sanitized() {
        let err = map_error(
            "execute query",
            sqlx::Error::Io(std::io::Error::other("secret-path/app.db refused")),
        );
        let display = err.to_string();
        assert!(display.contains("execute query"), "{display}");
        assert!(!display.contains("secret-path"), "{display}");
        assert!(!format!("{err:?}").contains("secret-path"));
    }
}
