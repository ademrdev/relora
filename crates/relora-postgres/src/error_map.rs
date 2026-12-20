//! Mapping sqlx errors to Relora's typed, sanitized [`Error`].
//!
//! Constraint violations become [`Error::Constraint`] with
//! structural metadata only; pool timeouts become
//! [`Error::PoolTimeout`]; serialization failures (40001),
//! deadlocks (40P01), lock timeouts (55P03), and statement
//! timeouts (57014) get their own variants so callers can retry
//! deliberately; everything else becomes
//! [`Error::Database`] whose `Display`/`Debug` never include the
//! driver message (which can embed data values).

use relora_core::{ConstraintKind, ConstraintViolation, DatabaseError, Error};
use sqlx::postgres::PgDatabaseError;

/// Maps a sqlx error to a Relora error for the given operation.
/// `operation` is a static label like `fetch models`; it must never
/// contain SQL text or values.
pub(crate) fn map_error(operation: &'static str, err: sqlx::Error) -> Error {
    match err {
        sqlx::Error::PoolTimedOut => Error::PoolTimeout,
        sqlx::Error::RowNotFound => Error::NotFound {
            table: String::new(),
        },
        sqlx::Error::Database(db_err) => {
            let sqlstate = db_err.code().map(std::borrow::Cow::into_owned);
            let constraint = db_err.constraint().map(str::to_owned);
            let table = db_err.table().map(str::to_owned);
            let column = db_err
                .try_downcast_ref::<PgDatabaseError>()
                .and_then(|pg| pg.column())
                .map(str::to_owned);
            match sqlstate.as_deref() {
                Some("40001") => return Error::SerializationFailure,
                Some("40P01") => return Error::Deadlock,
                Some("55P03") => return Error::LockTimeout,
                Some("57014") => return Error::QueryTimeout,
                _ => {}
            }
            if let Some(kind) = sqlstate.as_deref().and_then(ConstraintKind::from_sqlstate) {
                return Error::Constraint(Box::new(ConstraintViolation {
                    kind,
                    constraint,
                    table,
                    column,
                    sqlstate: sqlstate.unwrap_or_default(),
                }));
            }
            Error::Database(Box::new(DatabaseError {
                operation: operation.to_owned(),
                sqlstate,
                constraint,
                table,
                column,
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
    fn row_not_found_maps() {
        assert!(matches!(
            map_error("fetch one", sqlx::Error::RowNotFound),
            Error::NotFound { .. }
        ));
    }

    #[test]
    fn other_errors_are_sanitized() {
        let err = map_error(
            "execute query",
            sqlx::Error::Io(std::io::Error::other("secret-host:5432 refused")),
        );
        let display = err.to_string();
        assert!(display.contains("execute query"), "{display}");
        assert!(!display.contains("secret-host"), "{display}");
        assert!(!format!("{err:?}").contains("secret-host"));
    }
}
