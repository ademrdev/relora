//! [`Database`]: the connection pool and entry point for
//! queries and transactions.

use std::str::FromStr as _;

use relora_core::{Error, Result};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};

use crate::error_map::map_error;
use crate::transaction::{Transaction, TxOptions};

mod executor;
mod options;
mod reset;
mod url;

use reset::{reset_connection, reset_connection_deferring_lock};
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
    /// Connects with default pool options.
    ///
    /// `url` is a SQLite connection string: `sqlite:app.db`,
    /// `sqlite://app.db`, `sqlite:///abs/path.db`,
    /// `sqlite::memory:` for an in-memory database (the
    /// `file::memory:` and percent-encoded spellings are
    /// recognized as the same shared-cache in-memory
    /// database; `cache=private` in-memory URLs are rejected
    /// because pooled connections would each see a different
    /// empty database), optionally
    /// with query parameters (`?mode=ro`). The scheme is
    /// case-insensitive. A bare path without the `sqlite:`
    /// prefix is also accepted and treated as a file path
    /// (a `?` in it starts query parameters, as in any URL —
    /// percent-encode it as `%3F`, or use
    /// [`Database::connect_path`] for a literal filesystem
    /// path; a percent-encoded `?` inside a `file:`
    /// filename is rejected, since it would embed URI
    /// parameters SQLite honors over the declared ones).
    /// URL parameters are honored, never silently
    /// overridden by [`DatabaseOptions`]: `mode=ro` opens
    /// read-only and fails on a missing file instead of
    /// creating it, `mode=rw` fails on a missing file,
    /// `mode=rwc` creates it, and `mode=memory` is an
    /// in-memory database. The URL is never logged or
    /// included in errors.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidConfig`] for a malformed URL and
    /// [`Error::Database`] / [`Error::PoolTimeout`] when
    /// connecting fails.
    #[tracing::instrument(skip_all)]
    pub async fn connect(url: &str) -> Result<Self> {
        Self::connect_with(url, DatabaseOptions::default()).await
    }

    /// Connects with explicit pool options.
    ///
    /// # Errors
    ///
    /// See [`Database::connect`]; also [`Error::InvalidConfig`]
    /// for invalid options.
    #[tracing::instrument(skip_all, fields(max_connections = options.max_connections))]
    pub async fn connect_with(url: &str, options: DatabaseOptions) -> Result<Self> {
        options.validate()?;
        let normalized = normalize_url(url);
        let facts = UrlFacts::parse(&normalized)?;
        // URL parameters win over DatabaseOptions where they
        // speak (mode=ro/rw/rwc/memory, immutable); a direct
        // contradiction is an error, never a silent override
        // in either direction.
        let (read_only, create_if_missing) = facts.resolve_access(&options)?;
        if facts.in_memory() && facts.cache_private {
            return Err(Error::invalid_config(
                "cache=private in-memory databases cannot be pooled: each connection would see a different empty database; use cache=shared (the default for :memory:)",
            ));
        }
        // Canonicalize every `:memory:` filename spelling
        // (`file::memory:`, percent-encoded forms) to the
        // exact form sqlx treats as shared-cache in-memory;
        // handed to SQLite as-is, those spellings would be
        // private-cache databases, one per pooled connection
        // (audit2 H2). Query parameters carry over.
        let normalized = if facts.filename_memory {
            match normalized.split_once('?') {
                Some((_, params)) => format!("sqlite::memory:?{params}"),
                None => "sqlite::memory:".to_owned(),
            }
        } else {
            normalized
        };
        let mut connect_options = SqliteConnectOptions::from_str(&normalized)
            .map_err(|_| Error::invalid_config("malformed SQLite connection string"))?
            .busy_timeout(options.busy_timeout)
            .foreign_keys(true)
            .pragma("case_sensitive_like", "ON")
            .create_if_missing(create_if_missing)
            .read_only(read_only);
        let journal_wal =
            (!facts.in_memory() && !read_only && !facts.immutable).then_some(options.wal);
        if let Some(wal) = journal_wal {
            connect_options = connect_options.journal_mode(if wal {
                SqliteJournalMode::Wal
            } else {
                SqliteJournalMode::Delete
            });
        }
        Self::connect_options(connect_options, facts.in_memory(), journal_wal, options).await
    }

    /// Connects to a filesystem path directly, with no URL
    /// parsing: `?`, `#`, `%`, and spaces in the path are
    /// literal filename characters, never query parameters or
    /// escapes. Prefer this over
    /// [`Database::connect`] whenever the path comes from the
    /// filesystem (temp files, user-chosen locations) rather
    /// than from configuration text. An empty path and
    /// `":memory:"` are rejected with
    /// [`Error::InvalidConfig`] rather than silently opening
    /// an in-memory database — use [`Database::in_memory`]
    /// or [`Database::connect`] for that.
    ///
    /// # Errors
    ///
    /// See [`Database::connect`]. A non-UTF8 path is
    /// [`Error::InvalidConfig`]: sqlx builds a URI internally
    /// and cannot represent non-UTF8 filenames, so Relora
    /// rejects them cleanly instead of opening a
    /// lossy-converted wrong file.
    #[tracing::instrument(skip_all, fields(max_connections = options.max_connections))]
    pub async fn connect_path(
        path: impl AsRef<std::path::Path>,
        options: DatabaseOptions,
    ) -> Result<Self> {
        options.validate()?;
        let path = path.as_ref();
        if path.to_str().is_none() {
            return Err(Error::invalid_config(
                "non-UTF8 SQLite paths are not supported by the sqlx driver",
            ));
        }
        if path.as_os_str().is_empty() || path == std::path::Path::new(":memory:") {
            return Err(Error::invalid_config(
                "connect_path takes a literal file path; use Database::in_memory or Database::connect for an in-memory database",
            ));
        }
        // A relative path starting `file:` would be read by
        // SQLite as a URI (the driver opens with the URI
        // flag), not as the literal filename; anchor it with
        // `./` so it stays literal.
        let literal_path;
        let path = if path.is_relative()
            && path.to_str().is_some_and(|text| {
                text.get(..5)
                    .is_some_and(|p| p.eq_ignore_ascii_case("file:"))
            }) {
            literal_path = std::path::PathBuf::from(".").join(path);
            &literal_path
        } else {
            path
        };
        let read_only = options.read_only;
        let mut connect_options = SqliteConnectOptions::new()
            .filename(path)
            .busy_timeout(options.busy_timeout)
            .foreign_keys(true)
            .pragma("case_sensitive_like", "ON")
            .create_if_missing(options.create_if_missing && !read_only)
            .read_only(read_only);
        let journal_wal = (!read_only).then_some(options.wal);
        if let Some(wal) = journal_wal {
            connect_options = connect_options.journal_mode(if wal {
                SqliteJournalMode::Wal
            } else {
                SqliteJournalMode::Delete
            });
        }
        Self::connect_options(connect_options, false, journal_wal, options).await
    }

    /// Shared pool construction for URL and path connects:
    /// keepalive for in-memory databases, and pool hooks that
    /// reset connection state (see [`reset_connection`]) so raw
    /// SQL on one checkout cannot poison the next.
    async fn connect_options(
        connect_options: SqliteConnectOptions,
        in_memory: bool,
        journal_wal: Option<bool>,
        options: DatabaseOptions,
    ) -> Result<Self> {
        // An in-memory database lives as long as one connection
        // is open (shared cache): keep one pooled connection
        // and never idle-close, plus the dedicated keepalive
        // connection below, or the database could vanish when
        // pooled connections close transiently.
        let (min_connections, idle_timeout) = if in_memory {
            (options.min_connections.max(1), None)
        } else {
            (options.min_connections, options.idle_timeout)
        };
        // Open the keepalive connection first so the memory
        // database exists before the pool connects.
        let keepalive = if in_memory {
            use sqlx::Connection as _;
            let conn = sqlx::sqlite::SqliteConnection::connect_with(&connect_options)
                .await
                .map_err(|err| map_error("connect to database", err))?;
            Some(std::sync::Arc::new(tokio::sync::Mutex::new(Some(conn))))
        } else {
            None
        };
        let busy_timeout_ms =
            Some(u64::try_from(options.busy_timeout.as_millis()).unwrap_or(u64::MAX));
        let busy_timeout = options.busy_timeout;
        let pool = SqlitePoolOptions::new()
            .max_connections(options.max_connections)
            .min_connections(min_connections)
            .acquire_timeout(options.acquire_timeout)
            .idle_timeout(idle_timeout)
            .max_lifetime(options.max_lifetime)
            // Raw SQL can change per-connection state (PRAGMAs,
            // an open transaction, ATTACH, temp objects). Reset
            // it when a connection returns to the pool and again
            // before it is handed out; a connection that cannot
            // be reset is discarded, never reused poisoned.
            // Write/lock-taking resets (`max_page_count`,
            // `auto_vacuum`, the `default_cache_size`
            // cookie) run only at the synchronous
            // `before_acquire` gate, not the background
            // `after_release` reset (see
            // `reset_connection`).
            .after_release(move |conn, _meta| {
                Box::pin(async move {
                    reset_connection_deferring_lock(
                        conn,
                        busy_timeout_ms,
                        journal_wal,
                        false,
                        std::time::Duration::ZERO,
                    )
                    .await
                })
            })
            .before_acquire(move |conn, _meta| {
                Box::pin(async move {
                    reset_connection_deferring_lock(
                        conn,
                        busy_timeout_ms,
                        journal_wal,
                        true,
                        busy_timeout,
                    )
                    .await
                })
            })
            .connect_with(connect_options)
            .await
            .map_err(|err| map_error("connect to database", err))?;
        tracing::info!(in_memory, "connected to database");
        Ok(Self {
            pool,
            busy_timeout: options.busy_timeout,
            acquire_timeout: options.acquire_timeout,
            reset_config: Some((busy_timeout_ms, journal_wal)),
            keepalive,
        })
    }

    /// Opens an in-memory database with default options: the
    /// fastest way to try Relora or run tests without a file.
    /// The database vanishes when the pool closes.
    ///
    /// # Errors
    ///
    /// Returns a database error when connecting fails.
    pub async fn in_memory() -> Result<Self> {
        Self::connect("sqlite::memory:").await
    }

    /// Wraps an existing sqlx pool (bring your own pool).
    ///
    /// The pool keeps its own connection settings and hooks:
    /// Relora cannot retroactively install its pragma/reset
    /// behavior on connections the pool creates later, so the
    /// pool must itself be built with `foreign_keys = ON`,
    /// `case_sensitive_like = ON`, and a `busy_timeout`, or
    /// Relora's semantics (referential integrity, Postgres-like
    /// `LIKE`, lock errors instead of hangs) do not hold.
    /// Prefer [`Database::from_pool_verified`], which applies
    /// and verifies the pragmas on a pooled connection, or
    /// [`Database::connect`] / [`Database::connect_path`],
    /// which configure everything. The bounded lock-retry
    /// deadline (audit11 M1) assumes sqlx's default 5s
    /// `busy_timeout` for a foreign pool;
    /// `from_pool_verified` reads the real value back.
    #[must_use]
    pub fn from_pool(pool: SqlitePool) -> Self {
        Self {
            pool,
            // sqlx's default busy_timeout; the foreign
            // pool's own setting is unknowable here, and
            // the bounded lock retry keys on this value.
            // Prefer `from_pool_verified`, which reads the
            // real one back.
            busy_timeout: std::time::Duration::from_secs(5),
            acquire_timeout: std::time::Duration::from_secs(30),
            reset_config: None,
            keepalive: None,
        }
    }

    /// Like [`Database::from_pool`], but first acquires one
    /// pooled connection, rolls back any transaction raw SQL
    /// left open on it, applies Relora's pragmas
    /// (`foreign_keys`, `case_sensitive_like`,
    /// `defer_foreign_keys = OFF`, `query_only = OFF`,
    /// `ignore_check_constraints = OFF`,
    /// `writable_schema = OFF`), and verifies them
    /// behaviorally before wrapping the pool.
    ///
    /// Honest limit: this covers the acquired connection.
    /// Other idle connections, and connections the pool opens
    /// later from its own connect options, keep whatever
    /// settings the pool was built with — build the pool with
    /// the pragmas above (e.g. via `SqliteConnectOptions`) for
    /// the guarantee to cover every checkout. A pool with
    /// `max_connections = 1` is fully covered by the check.
    ///
    /// # Errors
    ///
    /// Returns a database error when acquiring or resetting
    /// fails, or [`Error::InvalidConfig`] when verification
    /// shows the pragmas did not take effect.
    pub async fn from_pool_verified(pool: SqlitePool) -> Result<Self> {
        let mut conn = pool
            .acquire()
            .await
            .map_err(|err| map_error("acquire connection", err))?;
        // busy_timeout and journal mode are the pool's own
        // settings; pass `None` to leave them untouched.
        let reset = reset_connection(&mut conn, None, None, true)
            .await
            .map_err(|err| map_error("reset pooled connection", err))?;
        if !reset {
            return Err(Error::invalid_config(
                "pooled connection could not be reset to Relora's pragma settings",
            ));
        }
        let foreign_keys: Option<i64> = sqlx::query_scalar("PRAGMA foreign_keys")
            .fetch_optional(&mut *conn)
            .await
            .map_err(|err| map_error("verify foreign_keys", err))?;
        let like_folds_case: Option<i64> = sqlx::query_scalar("SELECT 'A' LIKE 'a'")
            .fetch_optional(&mut *conn)
            .await
            .map_err(|err| map_error("verify case_sensitive_like", err))?;
        let busy_timeout_ms: Option<i64> = sqlx::query_scalar("PRAGMA busy_timeout")
            .fetch_optional(&mut *conn)
            .await
            .map_err(|err| map_error("verify busy_timeout", err))?;
        if foreign_keys != Some(1) || like_folds_case != Some(0) {
            return Err(Error::invalid_config(
                "pooled connection does not honor foreign_keys = ON and case_sensitive_like = ON; build the pool with those pragmas",
            ));
        }
        drop(conn);
        Ok(Self {
            pool,
            busy_timeout: busy_timeout_ms
                .and_then(|ms| u64::try_from(ms).ok())
                .map_or(
                    std::time::Duration::from_secs(5),
                    std::time::Duration::from_millis,
                ),
            acquire_timeout: std::time::Duration::from_secs(30),
            reset_config: None,
            keepalive: None,
        })
    }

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
