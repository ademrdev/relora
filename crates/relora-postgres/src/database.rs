//! [`Database`]: the connection pool and entry point for queries
//! and transactions.

use std::str::FromStr as _;

use relora_core::{
    AssertSqlSafe, Error, Executor, Model, ModelStream, OwnedSql, RawRow, Result, Sql, Value,
};
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};

use crate::error_map::map_error;
use crate::execute::{
    execute_on, fetch_models_on, fetch_rows_on, fetch_scalar_i64_on, fetch_values_on,
};
use crate::stream::{StreamItem, produce_on, spawn_stream};
use crate::transaction::{Transaction, TxOptions};

mod options;

pub use options::DatabaseOptions;
pub(crate) use options::statement_timeout_ms;

/// A Postgres database handle backed by a sqlx connection pool.
///
/// Clone is cheap (the pool is reference-counted). Implements
/// [`Executor`], so builder and Active Record calls take `&db`
/// exactly as they take `&tx` inside a transaction.
#[derive(Debug, Clone)]
pub struct Database {
    pool: PgPool,
}

impl Database {
    /// Connects with default pool options.
    ///
    /// `url` is a Postgres connection string
    /// (`postgres://user:pass@host:5432/dbname`). It is never
    /// logged or included in errors.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidConfig`] for a malformed URL and
    /// [`Error::Database`] / [`Error::PoolTimeout`] when connecting
    /// fails.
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
        let mut connect_options = PgConnectOptions::from_str(url)
            .map_err(|_| Error::invalid_config("malformed Postgres connection string"))?;
        if let Some(timeout) = options.statement_timeout {
            // Validated above; ceil to whole ms so sub-ms never
            // becomes 0 (which disables the timeout in Postgres).
            let ms = statement_timeout_ms(timeout)?;
            connect_options = connect_options.options([("statement_timeout", ms.to_string())]);
        }
        let pool = PgPoolOptions::new()
            .max_connections(options.max_connections)
            .min_connections(options.min_connections)
            .acquire_timeout(options.acquire_timeout)
            .idle_timeout(options.idle_timeout)
            .max_lifetime(options.max_lifetime)
            .test_before_acquire(options.test_before_acquire)
            .connect_with(connect_options)
            .await
            .map_err(|err| map_error("connect to database", err))?;
        tracing::info!("connected to database");
        Ok(Self { pool })
    }

    /// Wraps an existing sqlx pool (bring your own pool).
    #[must_use]
    pub fn from_pool(pool: PgPool) -> Self {
        Self { pool }
    }

    /// The underlying sqlx pool, for interop (migrations, listeners,
    /// sqlx-native queries).
    #[must_use]
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Closes the pool, waiting for in-flight queries to
    /// finish. Idempotent: closing an already-closed handle
    /// (or a clone of one) is a no-op. Clones share the pool:
    /// closing through one clone closes it for all of them.
    pub async fn close(&self) {
        self.pool.close().await;
    }

    /// Returns `true` after [`Database::close`].
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.pool.is_closed()
    }

    /// Begins a transaction with default options. Prefer the
    /// closure form [`Database::transaction`], which commits or
    /// rolls back automatically; a manually begun transaction rolls
    /// back on drop if neither committed nor rolled back.
    ///
    /// # Errors
    ///
    /// Returns [`Error::PoolTimeout`] or [`Error::Database`] when
    /// no connection is available or `BEGIN` fails.
    pub async fn begin(&self) -> Result<Transaction> {
        self.begin_with(TxOptions::default()).await
    }

    /// Begins a transaction with isolation / read-only options.
    ///
    /// # Errors
    ///
    /// See [`Database::begin`]; also [`Error::InvalidConfig`] for
    /// invalid option combinations.
    #[tracing::instrument(skip_all)]
    pub async fn begin_with(&self, options: TxOptions) -> Result<Transaction> {
        options.validate()?;
        let tx = self
            .pool
            .begin()
            .await
            .map_err(|err| map_error("begin transaction", err))?;
        let mut transaction = Transaction::new(tx);
        transaction.apply_options(&options).await?;
        Ok(transaction)
    }

    /// Runs `f` in a transaction: commits when the closure returns
    /// `Ok`, rolls back when it returns `Err` (including via `?`
    /// early return).
    ///
    /// Catching a statement error inside the closure and
    /// returning `Ok` does **not** commit: any statement error
    /// aborts the transaction in Postgres, so the commit
    /// rolls back and this returns the original statement
    /// error. Recover inside the transaction with
    /// [`Transaction::savepoint`](crate::Transaction::savepoint),
    /// which rolls back to before the error and restores the
    /// outer transaction.
    ///
    /// Cancellation: dropping/aborting this future before commit
    /// rolls the transaction back and leaves the pool usable; if
    /// cancellation races the final `COMMIT`, the outcome is
    /// unknown (see the cancellation notes on
    /// [`Transaction`](crate::Transaction)). *Caught*
    /// cancellation inside the closure — a statement future
    /// dropped mid-flight, then `Ok` — likewise does not
    /// commit: it rolls back with
    /// [`Error::UnknownOutcome`], or the statement's actual
    /// error if that is drained from the connection. For
    /// automatic retry
    /// on serialization failure / deadlock, see
    /// [`Database::transaction_with_retry`].
    ///
    /// ```no_run
    /// # async fn run(db: &relora_postgres::Database) -> relora_core::Result<()> {
    /// let total = db
    ///     .transaction(async |tx| {
    ///         tx.raw_execute(
    ///             relora_core::AssertSqlSafe("UPDATE accounts SET balance = balance - $1"),
    ///             vec![relora_core::Value::I64(100)],
    ///         )
    ///         .await?;
    ///         Ok(100)
    ///     })
    ///     .await?;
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

    /// Like [`Database::transaction`] with isolation / read-only
    /// options.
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

    /// Raw SQL escape hatch: executes asserted-safe SQL with bound
    /// parameters, returning rows affected.
    ///
    /// # Errors
    ///
    /// Returns the mapped database error on failure.
    pub async fn raw_execute(&self, sql: AssertSqlSafe<'_>, params: Vec<Value>) -> Result<u64> {
        self.execute(sql.into(), params).await
    }

    /// Raw SQL escape hatch: fetches raw rows.
    ///
    /// # Errors
    ///
    /// Returns the mapped database error, or [`Error::Decode`] for
    /// unsupported column types.
    pub async fn raw_fetch_rows(
        &self,
        sql: AssertSqlSafe<'_>,
        params: Vec<Value>,
    ) -> Result<Vec<RawRow>> {
        self.fetch_rows(sql.into(), params).await
    }

    /// Raw SQL escape hatch: fetches models. The query must select
    /// exactly `M`'s columns in metadata order.
    ///
    /// # Errors
    ///
    /// Returns the mapped database error or [`Error::Decode`].
    pub async fn raw_fetch_models<M: Model>(
        &self,
        sql: AssertSqlSafe<'_>,
        params: Vec<Value>,
    ) -> Result<Vec<M>> {
        self.fetch_models(sql.into(), params).await
    }

    /// Raw SQL escape hatch: streams models row by row. The
    /// query must select exactly `M`'s columns in metadata
    /// order. Same semantics as `Query::fetch_stream`: nothing
    /// executes until first poll, one pooled connection is held
    /// until the stream is exhausted or dropped, the first
    /// `Err` item is terminal.
    pub fn raw_fetch_stream<M: Model + 'static>(
        &self,
        sql: AssertSqlSafe<'_>,
        params: Vec<Value>,
    ) -> ModelStream<'_, M> {
        self.stream_models(sql.into(), params)
    }

    /// Raw SQL escape hatch: fetches an `i64` scalar.
    ///
    /// # Errors
    ///
    /// Returns the mapped database error or [`Error::Decode`].
    pub async fn raw_fetch_scalar_i64(
        &self,
        sql: AssertSqlSafe<'_>,
        params: Vec<Value>,
    ) -> Result<Option<i64>> {
        self.fetch_scalar_i64(sql.into(), params).await
    }

    /// Acquires a pooled connection, mapping timeout to
    /// [`Error::PoolTimeout`].
    async fn acquire(&self) -> Result<sqlx::pool::PoolConnection<sqlx::Postgres>> {
        self.pool
            .acquire()
            .await
            .map_err(|err| map_error("acquire connection", err))
    }
}

impl Executor for Database {
    #[tracing::instrument(skip_all, fields(table = M::TABLE.name))]
    async fn fetch_models<'a, M: Model + 'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> Result<Vec<M>> {
        let mut conn = self.acquire().await?;
        fetch_models_on(&mut conn, sql.as_str(), params).await
    }

    #[tracing::instrument(skip_all, fields(params = params.len()))]
    async fn execute<'a>(&'a self, sql: Sql<'a>, params: Vec<Value>) -> Result<u64> {
        let mut conn = self.acquire().await?;
        execute_on(&mut conn, sql.as_str(), params).await
    }

    #[tracing::instrument(skip_all, fields(params = params.len()))]
    async fn fetch_scalar_i64<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> Result<Option<i64>> {
        let mut conn = self.acquire().await?;
        fetch_scalar_i64_on(&mut conn, sql.as_str(), params).await
    }

    #[tracing::instrument(skip_all, fields(params = params.len()))]
    async fn fetch_rows<'a>(&'a self, sql: Sql<'a>, params: Vec<Value>) -> Result<Vec<RawRow>> {
        let mut conn = self.acquire().await?;
        fetch_rows_on(&mut conn, sql.as_str(), params).await
    }

    /// Index-decode fast path (no column-name clones); see
    /// `Executor::fetch_values`.
    #[tracing::instrument(skip_all, fields(params = params.len()))]
    async fn fetch_values<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> Result<Vec<Vec<Value>>> {
        let mut conn = self.acquire().await?;
        fetch_values_on(&mut conn, sql.as_str(), params).await
    }

    /// Atomic batch in a fresh transaction on one pinned
    /// pooled connection: a failing statement rolls back the
    /// whole batch (`insert_many` all-or-nothing).
    #[tracing::instrument(skip_all, fields(statements = statements.len()))]
    async fn fetch_rows_atomic<'a, V>(
        &'a self,
        statements: Vec<(OwnedSql, Vec<Value>)>,
        validate: V,
    ) -> Result<Vec<Vec<RawRow>>>
    where
        V: FnOnce(&[Vec<RawRow>]) -> Result<()> + Send + 'a,
    {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|err| map_error("begin atomic batch", err))?;
        let mut batches = Vec::with_capacity(statements.len());
        let mut failure = None;
        for (sql, params) in statements {
            match fetch_rows_on(&mut tx, sql.as_str(), params).await {
                Ok(rows) => batches.push(rows),
                Err(err) => {
                    failure = Some(err);
                    break;
                }
            }
        }
        let failure = failure.or_else(|| validate(&batches).err());
        match failure {
            None => {
                tx.commit()
                    .await
                    .map_err(|err| map_error("commit atomic batch", err))?;
                Ok(batches)
            }
            Some(err) => {
                if let Err(rollback_err) = tx.rollback().await {
                    tracing::warn!(
                        error = %map_error("roll back atomic batch", rollback_err),
                        "atomic batch rollback failed; propagating original error"
                    );
                }
                Err(err)
            }
        }
    }

    fn stream_models<M: Model + 'static>(
        &self,
        sql: OwnedSql,
        params: Vec<Value>,
    ) -> ModelStream<'_, M> {
        // The producer owns a pool clone and acquires its
        // connection on first poll; the stream itself borrows
        // nothing, but the signature keeps the `&self` lifetime
        // so callers cannot outlive the handle they named.
        let pool = self.pool.clone();
        spawn_stream(move |sender| async move {
            // Observe consumer drop while waiting for a pooled
            // connection (audit MEDIUM): a stream dropped
            // during a long pool wait must not later grab a
            // connection and run its query into a dead channel.
            let acquired = tokio::select! {
                biased;
                () = sender.closed() => return,
                acquired = pool.acquire() => acquired,
            };
            match acquired {
                Ok(mut conn) => produce_on(&mut conn, sql.as_str(), params, sender, None).await,
                Err(error) => {
                    let _ = sender
                        .send(StreamItem::Row(Err(map_error("acquire connection", error))))
                        .await;
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn malformed_url_is_invalid_config_without_echo() {
        let err = Database::connect("not a url with secret-password")
            .await
            .unwrap_err();
        assert!(matches!(err, Error::InvalidConfig { .. }));
        assert!(!err.to_string().contains("secret-password"));
    }
}
