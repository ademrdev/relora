//! SQLite tracking-table and per-migration execution helpers
//! for [`super`].

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use sqlx::sqlite::SqliteConnection;

use crate::error::{Error, Result};

mod apply;
mod readback;
mod records;
mod session;

// Tracking-table references are `main.`-qualified
// throughout: a temp table of the same name on a
// poisoned pooled connection must never shadow the
// real tracking table (audit9 M1, status read).
const CREATE_TABLE: &str = "CREATE TABLE IF NOT EXISTS main._relora_migrations (\
    version INTEGER PRIMARY KEY, \
    name TEXT NOT NULL, \
    checksum TEXT NOT NULL, \
    applied_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')), \
    execution_ms INTEGER, \
    success INTEGER NOT NULL DEFAULT 1 CHECK (success IN (0,1)), \
    repair_note TEXT, \
    repaired_at TEXT)";

/// Deadline for one lock wait: `lock_timeout` from now.
pub(super) fn lock_deadline(options: &crate::report::MigratorOptions) -> tokio::time::Instant {
    tokio::time::Instant::now() + options.lock_timeout
}

/// Sleeps one backoff step before a lock retry, capped
/// at the deadline. Returns `false` when the deadline
/// has passed and the caller must surface
/// [`Error::LockTimeout`].
pub(super) async fn sleep_before_lock_retry(
    deadline: tokio::time::Instant,
    backoff: &mut Duration,
) -> bool {
    let now = tokio::time::Instant::now();
    if now >= deadline {
        return false;
    }
    tokio::time::sleep((*backoff).min(deadline - now)).await;
    *backoff = (*backoff * 2).min(Duration::from_millis(25));
    true
}

/// Maps lock contention to [`Error::LockTimeout`],
/// passing other errors (and an existing
/// [`Error::LockTimeout`]) through.
pub(super) fn map_lock_timeout(error: Error, options: &crate::report::MigratorOptions) -> Error {
    if matches!(error, Error::LockTimeout { .. }) {
        error
    } else if is_busy(&error) {
        Error::LockTimeout {
            timeout_ms: options.lock_timeout_ms(),
        }
    } else {
        error
    }
}

/// Runs one idempotent step, retrying SQLite lock
/// contention until `deadline`, then surfaces
/// [`Error::LockTimeout`] (audit11 M1).
///
/// Shared-cache in-memory table/schema locks return
/// `SQLITE_LOCKED_SHAREDCACHE` immediately — SQLite's
/// busy handler, and thus the `busy_timeout` the runner
/// sets from `lock_timeout`, does not cover them — so
/// without this retry a contended migrator entry
/// (reset, `BEGIN IMMEDIATE`, tracking-table read)
/// failed instantly with a cryptic database error
/// instead of waiting `lock_timeout`, and a concurrent
/// migrator never got the chance to proceed after the
/// first committed. On a file database the busy handler
/// already waits inside the first attempt and the
/// deadline has passed when it returns, so no retry
/// happens and the total wait is unchanged. Only
/// idempotent steps (single statements, reads, resets,
/// lock acquires) go through here; migration SQL is
/// retried only inside its savepoint, where rollback
/// makes the retry safe.
pub(super) async fn retry_busy_until<T, F>(
    conn: &mut SqliteConnection,
    options: &crate::report::MigratorOptions,
    deadline: tokio::time::Instant,
    mut attempt: F,
) -> Result<T>
where
    F: for<'a> FnMut(
        &'a mut SqliteConnection,
    ) -> Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>,
{
    let mut backoff = Duration::from_millis(2);
    loop {
        match attempt(&mut *conn).await {
            Err(error) if is_busy(&error) => {
                if !sleep_before_lock_retry(deadline, &mut backoff).await {
                    return Err(Error::LockTimeout {
                        timeout_ms: options.lock_timeout_ms(),
                    });
                }
            }
            result => return result,
        }
    }
}

/// [`retry_busy_until`] with a fresh `lock_timeout`
/// deadline.
pub(super) async fn retry_busy<T, F>(
    conn: &mut SqliteConnection,
    options: &crate::report::MigratorOptions,
    attempt: F,
) -> Result<T>
where
    F: for<'a> FnMut(
        &'a mut SqliteConnection,
    ) -> Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>,
{
    retry_busy_until(conn, options, lock_deadline(options), attempt).await
}

pub(super) use apply::{apply_one_sqlite, revert_one_sqlite};
pub(super) use records::{
    close_quietly, commit, commit_quietly, exec, fetch_applied_sqlite, is_busy, rollback_quietly,
};
pub(super) use session::{reset_session, rollback_open_transaction};
