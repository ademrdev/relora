//! Audit10 M1 in-memory detection for [`super`]: the
//! locked paths detach and close their connection, which
//! destroys a shared-cache in-memory database when it was
//! the last connection open, so entry must know whether
//! `main` is in-memory before detaching (see the module
//! docs in [`super`]).

use sqlx::sqlite::SqliteConnection;

use crate::error::{Error, Result};

/// Whether `main` is an in-memory (or temporary) database:
/// `PRAGMA database_list` reports an empty (or NULL) file
/// for one, a filesystem path otherwise. The pragma syntax
/// form is used deliberately — the `pragma_database_list`
/// table-valued function can be shadowed by a temp table
/// of the same name on a poisoned pooled connection,
/// faking a file path past the guard. A missing `main`
/// row cannot happen on a live connection; it is an
/// internal error rather than a silent "file database"
/// that would skip the guard.
pub(super) async fn main_is_in_memory(conn: &mut SqliteConnection) -> Result<bool> {
    let databases: Vec<(i64, String, Option<String>)> = sqlx::query_as("PRAGMA database_list")
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| Error::database("list databases", e))?;
    databases
        .iter()
        .find(|(_, name, _)| name == "main")
        .map(|(_, _, file)| file.as_deref().is_none_or(str::is_empty))
        .ok_or_else(|| Error::InternalState {
            message: "PRAGMA database_list reported no main database".to_owned(),
        })
}
