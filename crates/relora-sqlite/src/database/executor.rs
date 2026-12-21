//! `Executor` implementation for the pooled [`Database`]:
//! each operation pins one pooled connection; the atomic
//! batch hook runs its statements in one transaction on
//! that connection.

use relora_core::{
    AssertSqlSafe, Dialect, Executor, Model, ModelStream, OwnedSql, RawRow, Result, Sql, Value,
};

use super::Database;
use crate::execute::{
    execute_on, fetch_models_on, fetch_rows_atomic_on, fetch_rows_on, fetch_scalar_i64_on,
    fetch_values_on,
};
use crate::stream::{StreamItem, produce_on, spawn_stream};

impl Executor for Database {
    fn dialect(&self) -> Dialect {
        Dialect::Sqlite
    }

    #[tracing::instrument(skip_all, fields(table = M::TABLE.name))]
    async fn fetch_models<'a, M: Model + 'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> Result<Vec<M>> {
        let mut conn = self.acquire().await?;
        fetch_models_on(&mut conn, self.busy_timeout, sql.as_str(), params).await
    }

    #[tracing::instrument(skip_all, fields(params = params.len()))]
    async fn execute<'a>(&'a self, sql: Sql<'a>, params: Vec<Value>) -> Result<u64> {
        let mut conn = self.acquire().await?;
        execute_on(&mut conn, self.busy_timeout, sql.as_str(), params).await
    }

    #[tracing::instrument(skip_all, fields(params = params.len()))]
    async fn fetch_scalar_i64<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> Result<Option<i64>> {
        let mut conn = self.acquire().await?;
        fetch_scalar_i64_on(&mut conn, self.busy_timeout, sql.as_str(), params).await
    }

    #[tracing::instrument(skip_all, fields(params = params.len()))]
    async fn fetch_rows<'a>(&'a self, sql: Sql<'a>, params: Vec<Value>) -> Result<Vec<RawRow>> {
        let mut conn = self.acquire().await?;
        fetch_rows_on(&mut conn, self.busy_timeout, sql.as_str(), params).await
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
        fetch_values_on(&mut conn, self.busy_timeout, sql.as_str(), params).await
    }

    /// Atomic batch on one pinned pooled connection under a
    /// savepoint (see `fetch_rows_atomic_on`): a failing
    /// statement rolls back the whole batch, even though each
    /// statement would otherwise check out its own connection.
    #[tracing::instrument(skip_all, fields(statements = statements.len()))]
    async fn fetch_rows_atomic<'a, V>(
        &'a self,
        statements: Vec<(OwnedSql, Vec<Value>)>,
        validate: V,
    ) -> Result<Vec<Vec<RawRow>>>
    where
        V: FnOnce(&[Vec<RawRow>]) -> Result<()> + Send + 'a,
    {
        let mut conn = self.acquire().await?;
        fetch_rows_atomic_on(&mut conn, self.busy_timeout, statements, validate).await
    }

    fn stream_models<M: Model + 'static>(
        &self,
        sql: OwnedSql,
        params: Vec<Value>,
    ) -> ModelStream<'_, M> {
        let db = self.clone();
        spawn_stream(move |sender| async move {
            let acquired = tokio::select! {
                biased;
                () = sender.closed() => return,
                acquired = db.acquire() => acquired,
            };
            match acquired {
                Ok(mut conn) => {
                    produce_on(&mut conn, db.busy_timeout, sql.as_str(), params, sender).await;
                }
                Err(error) => {
                    let _ = sender.send(StreamItem::Row(Err(error))).await;
                }
            }
        })
    }
}

impl Database {
    /// Raw SQL escape hatch: executes asserted-safe SQL with
    /// bound parameters, returning rows affected.
    ///
    /// # Errors
    ///
    /// Returns the mapped database error on failure.
    pub async fn raw_execute(&self, sql: AssertSqlSafe<'_>, params: Vec<Value>) -> Result<u64> {
        self.execute(sql.into(), params).await
    }

    /// Raw SQL escape hatch: fetches raw rows (storage-class
    /// decoding).
    ///
    /// # Errors
    ///
    /// Returns the mapped database error, or [`Error::Decode`](relora_core::Error::Decode)
    /// for unsupported storage classes.
    pub async fn raw_fetch_rows(
        &self,
        sql: AssertSqlSafe<'_>,
        params: Vec<Value>,
    ) -> Result<Vec<RawRow>> {
        self.fetch_rows(sql.into(), params).await
    }

    /// Raw SQL escape hatch: fetches models. The query must
    /// select exactly `M`'s columns in metadata order.
    ///
    /// # Errors
    ///
    /// Returns the mapped database error or [`Error::Decode`](relora_core::Error::Decode).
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
    /// executes until first poll, one pooled connection is
    /// held until the stream is exhausted or dropped, the
    /// first `Err` item is terminal.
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
    /// Returns the mapped database error or [`Error::Decode`](relora_core::Error::Decode).
    pub async fn raw_fetch_scalar_i64(
        &self,
        sql: AssertSqlSafe<'_>,
        params: Vec<Value>,
    ) -> Result<Option<i64>> {
        self.fetch_scalar_i64(sql.into(), params).await
    }

    /// Acquires a pooled connection, mapping timeout to
    /// [`Error::PoolTimeout`](relora_core::Error::PoolTimeout).
    ///
    /// For pools Relora built this is also the reset gate
    /// (audit11 M1): the pool hooks defer a reset that
    /// hits shared-cache lock contention instead of
    /// discarding into a reopen-and-fail-again loop, so
    /// the reset is re-run here — retrying contention
    /// until the busy deadline, then
    /// [`Error::LockTimeout`](relora_core::Error::LockTimeout)
    /// — before any user SQL can reach a possibly
    /// unreset (poisoned) connection. A connection that
    /// cannot be reset for a non-lock reason is detached
    /// and discarded, and checkout retries until the
    /// acquire deadline. The busy deadline starts at
    /// checkout, so time the `before_acquire` hook spent
    /// waiting out the same lock counts toward it.
    pub(crate) async fn acquire(&self) -> Result<sqlx::pool::PoolConnection<sqlx::Sqlite>> {
        let Some((busy_timeout_ms, journal_wal)) = self.reset_config else {
            // Foreign pool: no reset gate, but a fresh
            // connection opening under a held shared-cache
            // schema lock still fails instantly with
            // `SQLITE_LOCKED`; wait that out until the
            // busy deadline like any other contention.
            let deadline = tokio::time::Instant::now() + self.busy_timeout;
            let mut backoff = std::time::Duration::from_millis(2);
            loop {
                match self.pool.acquire().await {
                    Ok(conn) => return Ok(conn),
                    Err(err) if crate::error_map::is_busy_locked(&err) => {
                        let now = tokio::time::Instant::now();
                        if now >= deadline {
                            return Err(relora_core::Error::LockTimeout);
                        }
                        tokio::time::sleep(backoff.min(deadline - now)).await;
                        backoff = (backoff * 2).min(std::time::Duration::from_millis(25));
                    }
                    Err(err) => {
                        return Err(crate::error_map::map_error("acquire connection", err));
                    }
                }
            }
        };
        let lock_deadline = tokio::time::Instant::now() + self.busy_timeout;
        let acquire_deadline = tokio::time::Instant::now() + self.acquire_timeout;
        let mut backoff = std::time::Duration::from_millis(2);
        loop {
            // Opening a fresh connection under a held
            // shared-cache schema lock fails its connect
            // pragmas with `SQLITE_LOCKED` instantly;
            // that is the same contention, retried until
            // the lock deadline instead of surfacing as
            // an instant `LockTimeout`.
            let mut conn = match self.pool.acquire().await {
                Ok(conn) => conn,
                Err(err) if crate::error_map::is_busy_locked(&err) => {
                    let now = tokio::time::Instant::now();
                    if now >= lock_deadline {
                        return Err(relora_core::Error::LockTimeout);
                    }
                    tokio::time::sleep(backoff.min(lock_deadline - now)).await;
                    backoff = (backoff * 2).min(std::time::Duration::from_millis(25));
                    continue;
                }
                Err(err) => {
                    return Err(crate::error_map::map_error("acquire connection", err));
                }
            };
            match super::reset::reset_connection_until(
                &mut conn,
                busy_timeout_ms,
                journal_wal,
                true,
                lock_deadline,
            )
            .await
            {
                Ok(true) => return Ok(conn),
                Ok(false) => {
                    // Cannot be reset: discard it (detach so
                    // it never returns to the pool) and try
                    // another connection, bounded by the
                    // acquire deadline.
                    drop(conn.detach());
                    if tokio::time::Instant::now() >= acquire_deadline {
                        return Err(relora_core::Error::PoolTimeout);
                    }
                }
                Err(err) if crate::error_map::is_busy_locked(&err) => {
                    return Err(relora_core::Error::LockTimeout);
                }
                Err(err) => {
                    return Err(crate::error_map::map_error("reset pooled connection", err));
                }
            }
        }
    }
}
