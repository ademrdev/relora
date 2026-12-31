//! [`Database`]: the connection pool and entry point for
//! queries and transactions.

use relora_core::{Error, Result};
use sqlx::sqlite::SqlitePool;

use crate::error_map::map_error;
use crate::transaction::{Transaction, TxOptions};

mod connect;
mod executor;
mod options;
mod reset;
mod url;

#[cfg(test)]
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
#[cfg(test)]
use std::str::FromStr as _;
#[cfg(test)]
use url::{UrlFacts, normalize_url};

pub use options::DatabaseOptions;

/// A SQLite database handle backed by a sqlx connection pool.
///
/// Clone is cheap (the pool is reference-counted). Implements
/// [`Executor`](relora_core::Executor), so builder and Active Record calls take `&db`
/// exactly as they take `&tx` inside a transaction.
#[derive(Clone)]
pub struct Database {
    pool: SqlitePool,
    /// Configured lock wait: SQLite's `busy_timeout` for
    /// file databases, and Relora's bounded retry deadline
    /// for shared-cache `SQLITE_LOCKED` contention, which
    /// the busy handler does not cover (audit11 M1). For
    /// `from_pool` this is the sqlx default (5s); for
    /// `from_pool_verified` it is read back from the
    /// pooled connection's `busy_timeout` pragma.
    busy_timeout: std::time::Duration,
    /// Pool acquire timeout, bounding the reset-gate
    /// discard/retry loop in `acquire` (connect paths
    /// only; foreign pools keep their own).
    acquire_timeout: std::time::Duration,
    /// Reset-gate configuration for pools Relora built:
    /// `(busy_timeout_ms, journal_wal)` as passed to
    /// `reset_connection` on every checkout. `None` for
    /// foreign pools (`from_pool` /
    /// `from_pool_verified`), whose connections Relora
    /// does not reset per checkout.
    reset_config: Option<(Option<u64>, Option<bool>)>,
    /// For in-memory databases: a dedicated connection held
    /// open for the handle's lifetime. A shared-cache memory
    /// database is dropped when its last connection closes,
    /// and pooled connections can all close transiently (idle
    /// timeout, detach by the migrator), which would silently
    /// reset the database. This connection is outside the
    /// pool, so it never starves queries. `None` for file
    /// databases and `from_pool`.
    keepalive: Option<std::sync::Arc<tokio::sync::Mutex<Option<sqlx::sqlite::SqliteConnection>>>>,
}

impl std::fmt::Debug for Database {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Database")
            .field("in_memory", &self.keepalive.is_some())
            .finish_non_exhaustive()
    }
}

impl Database {
    /// The underlying sqlx pool, for interop (migrations,
    /// sqlx-native queries).
    #[must_use]
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Closes the pool, waiting for in-flight queries to
    /// finish. Idempotent: closing an already-closed handle
    /// (or a clone of one) is a no-op. For an in-memory
    /// database this drops the keepalive connection, so the
    /// database itself is discarded once the last pooled
    /// connection closes — there is no separate cleanup step,
    /// and nothing to delete on disk. Clones share the pool:
    /// closing through one clone closes it for all of them.
    pub async fn close(&self) {
        if let Some(keepalive) = &self.keepalive
            && let Some(conn) = keepalive.lock().await.take()
        {
            use sqlx::Connection as _;
            let _ = conn.close().await;
        }
        self.pool.close().await;
    }

    /// Returns `true` after [`Database::close`].
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.pool.is_closed()
    }

    /// Begins a transaction with default (deferred) options.
    /// Prefer the closure form [`Database::transaction`],
    /// which commits or rolls back automatically; a manually
    /// begun transaction rolls back on drop if neither
    /// committed nor rolled back.
    ///
    /// # Errors
    ///
    /// Returns [`Error::PoolTimeout`] or [`Error::Database`]
    /// when no connection is available or `BEGIN` fails.
    pub async fn begin(&self) -> Result<Transaction> {
        self.begin_with(TxOptions::default()).await
    }

    /// Begins a transaction with the given mode. Use
    /// [`TxOptions::immediate`] for read-modify-write work
    /// that must exclude other writers (the SQLite substitute
    /// for row locking).
    ///
    /// # Errors
    ///
    /// See [`Database::begin`]; [`Error::LockTimeout`] when an
    /// immediate/exclusive begin cannot take the write lock
    /// within `busy_timeout`.
    #[tracing::instrument(skip_all, fields(mode = ?options.mode))]
    pub async fn begin_with(&self, options: TxOptions) -> Result<Transaction> {
        // `BEGIN IMMEDIATE`/`EXCLUSIVE` on a shared-cache
        // in-memory database returns `SQLITE_LOCKED`
        // immediately when another connection holds the
        // write/schema lock — `busy_timeout` does not cover
        // it — so the begin itself is retried until the
        // busy deadline, exactly like a statement
        // (audit11 M1). Each attempt checks out through
        // the reset gate; a failed begin returns its
        // connection to the pool.
        let deadline = tokio::time::Instant::now() + self.busy_timeout;
        let mut backoff = std::time::Duration::from_millis(2);
        loop {
            let conn = self.acquire().await?;
            match sqlx::Transaction::begin(
                sqlx::pool::MaybePoolConnection::PoolConnection(conn),
                Some(sqlx::SqlSafeStr::into_sql_str(sqlx::AssertSqlSafe(
                    options.mode.begin_sql(),
                ))),
            )
            .await
            {
                Ok(tx) => return Ok(Transaction::new(tx, self.busy_timeout)),
                Err(err) if crate::error_map::is_busy_locked(&err) => {
                    let now = tokio::time::Instant::now();
                    if now >= deadline {
                        return Err(Error::LockTimeout);
                    }
                    tokio::time::sleep(backoff.min(deadline - now)).await;
                    backoff = (backoff * 2).min(std::time::Duration::from_millis(25));
                }
                Err(err) => return Err(map_error("begin transaction", err)),
            }
        }
    }

    /// Runs `f` in a transaction: commits when the closure
    /// returns `Ok`, rolls back when it returns `Err`
    /// (including via `?` early return).
    ///
    /// A statement error caught inside the closure does not
    /// abort the transaction (unlike Postgres): returning `Ok`
    /// afterwards commits the remaining work. Use
    /// [`Transaction::savepoint`] to roll back just the
    /// fallible part.
    ///
    /// ```no_run
    /// # async fn run(db: &relora_sqlite::Database) -> relora_core::Result<()> {
    /// let total = db
    /// .transaction(async |tx| {
    /// tx.raw_execute(
    /// relora_core::AssertSqlSafe("UPDATE accounts SET balance = balance - ?"),
    /// vec![relora_core::Value::I64(100)],
    /// )
    /// .await?;
    /// Ok(100)
    /// })
    /// .await?;
    /// # let _ = total;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Propagates the closure's error after rolling back, or a
    /// database error from begin/commit.
    pub async fn transaction<T, F>(&self, f: F) -> Result<T>
    where
        F: AsyncFnOnce(&mut Transaction) -> Result<T>,
    {
        self.transaction_with(TxOptions::default(), f).await
    }

    /// Like [`Database::transaction`] with explicit options
    /// (for example immediate mode).
    ///
    /// # Errors
    ///
    /// See [`Database::transaction`].
    #[tracing::instrument(skip_all)]
    pub async fn transaction_with<T, F>(&self, options: TxOptions, f: F) -> Result<T>
    where
        F: AsyncFnOnce(&mut Transaction) -> Result<T>,
    {
        let mut tx = self.begin_with(options).await?;
        match f(&mut tx).await {
            Ok(value) => {
                tx.commit().await?;
                Ok(value)
            }
            Err(err) => {
                if let Err(rollback_err) = tx.rollback().await {
                    tracing::warn!(
                        error = %rollback_err,
                        "transaction rollback failed; propagating original error"
                    );
                }
                Err(err)
            }
        }
    }
}

#[cfg(test)]
mod tests;
