//! [`Transaction`]: one connection, explicit commit/rollback,
//! savepoints for nesting, and begin-mode options.

use std::sync::Arc;

use relora_core::{
    AssertSqlSafe, Dialect, Error, Executor, Model, ModelStream, OwnedSql, RawRow, Result, Sql,
    Value,
};
use sqlx::Sqlite;
use tokio::sync::Mutex;

use crate::error_map::map_error;
use crate::execute::{
    execute_on, fetch_models_on, fetch_rows_atomic_on, fetch_rows_on, fetch_scalar_i64_on,
    fetch_values_on, retry_locked,
};
use crate::stream::{StreamItem, produce_on, spawn_stream};

/// How a transaction acquires SQLite's database lock at
/// `BEGIN`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TxMode {
    /// `BEGIN` (deferred): no lock until the first statement;
    /// a read-then-write upgrade can fail with
    /// [`Error::LockTimeout`] (`SQLITE_BUSY_SNAPSHOT`) if
    /// another writer committed meanwhile. The default, and
    /// right for read-only or write-first transactions.
    #[default]
    Deferred,
    /// `BEGIN IMMEDIATE`: takes the reserved write lock up
    /// front (waiting up to `busy_timeout`), so no other
    /// writer can commit until this transaction ends. This is
    /// the SQLite replacement for Postgres row locking
    /// (`for_update`): use it for read-modify-write sequences
    /// that must not interleave with other writers.
    Immediate,
    /// `BEGIN EXCLUSIVE`: like `Immediate`, plus blocks
    /// readers in rollback-journal mode (in WAL mode readers
    /// still proceed). Rarely needed; prefer `Immediate`.
    Exclusive,
}

impl TxMode {
    /// The `BEGIN` statement for this mode.
    pub(crate) const fn begin_sql(self) -> &'static str {
        match self {
            Self::Deferred => "BEGIN",
            Self::Immediate => "BEGIN IMMEDIATE",
            Self::Exclusive => "BEGIN EXCLUSIVE",
        }
    }
}

/// Transaction options for
/// [`Database::begin_with`](crate::Database::begin_with) and
/// [`Database::transaction_with`](crate::Database::transaction_with).
#[derive(Debug, Clone, Copy, Default)]
pub struct TxOptions {
    /// Lock acquisition mode at `BEGIN`. Default
    /// [`TxMode::Deferred`].
    pub mode: TxMode,
}

impl TxOptions {
    /// Options with the given mode.
    #[must_use]
    pub const fn with_mode(mode: TxMode) -> Self {
        Self { mode }
    }

    /// Immediate-mode options (write lock up front).
    #[must_use]
    pub const fn immediate() -> Self {
        Self::with_mode(TxMode::Immediate)
    }
}

/// An open SQLite transaction on a single connection.
///
/// Implements [`Executor`] with `&self` methods (internally
/// serialized), so the same builder/Active Record code runs
/// inside and outside transactions. [`Transaction::commit`]
/// and [`Transaction::rollback`] consume the transaction — use
/// after commit is a compile error. Dropping without either
/// rolls back (sqlx queues the rollback; prefer explicit
/// handling or the closure form
/// [`Database::transaction`](crate::Database::transaction)).
///
/// Nesting is via [`Transaction::savepoint`], not nested
/// `BEGIN`.
///
/// Unlike Postgres, a statement error does not abort the whole
/// SQLite transaction: the failed statement rolls back, the
/// transaction stays usable, and catching the error and
/// committing commits the rest. (Exceptions: `SQLITE_FULL`,
/// `SQLITE_IOERR`, and a few others can force a rollback of
/// the whole transaction; commit then fails.) There are no
/// isolation levels to choose: SQLite transactions are
/// serializable with respect to writers, and WAL readers see a
/// snapshot as of their first read.
pub struct Transaction {
    // `Arc` so a streaming producer task can own the mutex
    // (and thus the connection) while the consumer holds only
    // the stream; the stream still borrows `&Transaction`, so
    // commit/rollback cannot race a live stream in safe code.
    inner: Arc<Mutex<Option<sqlx::Transaction<'static, Sqlite>>>>,
    savepoint_counter: u64,
    /// Lock wait for statements on this transaction: the
    /// pool's `busy_timeout`, applied as a bounded retry
    /// deadline for shared-cache `SQLITE_LOCKED`
    /// contention the busy handler does not cover
    /// (audit11 M1).
    busy_timeout: std::time::Duration,
}

impl std::fmt::Debug for Transaction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transaction")
            .field("savepoints_created", &self.savepoint_counter)
            .finish_non_exhaustive()
    }
}

impl Transaction {
    /// Wraps a begun sqlx transaction.
    pub(crate) fn new(
        tx: sqlx::Transaction<'static, Sqlite>,
        busy_timeout: std::time::Duration,
    ) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Some(tx))),
            savepoint_counter: 0,
            busy_timeout,
        }
    }

    /// Locks the transaction connection for one statement.
    async fn lock_conn(
        &self,
    ) -> Result<tokio::sync::MutexGuard<'_, Option<sqlx::Transaction<'static, Sqlite>>>> {
        Ok(self.inner.lock().await)
    }

    /// Executes one internal statement (savepoint control).
    /// The SQL is Relora-generated with a counter-derived
    /// savepoint name, never caller input.
    async fn execute_internal(&self, sql: &str) -> Result<()> {
        let mut guard = self.lock_conn().await?;
        let tx = guard
            .as_mut()
            .ok_or_else(|| Error::invalid_query("transaction already finished"))?;
        retry_locked(tx, self.busy_timeout, |conn| {
            let sql = sql.to_owned();
            Box::pin(async move {
                sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                    .execute(conn)
                    .await
                    .map_err(|err| map_error("transaction control", err))
            })
        })
        .await?;
        Ok(())
    }

    /// Commits the transaction, consuming it.
    ///
    /// # Errors
    ///
    /// Returns a database error when `COMMIT` fails (for
    /// example `SQLITE_BUSY` if a reader blocks a
    /// rollback-journal commit past `busy_timeout`, or a
    /// deferred foreign-key violation). On failure the
    /// transaction is rolled back by sqlx on drop of the
    /// connection handle; the outcome is *not* committed.
    #[tracing::instrument(skip_all)]
    pub async fn commit(self) -> Result<()> {
        let mut tx = self.take()?;
        // `COMMIT` under shared-cache lock contention
        // fails `SQLITE_LOCKED` instantly, bypassing
        // `busy_timeout`; a failed commit leaves the
        // transaction open, so retrying it until the
        // busy deadline is safe (audit11 M1). The raw
        // commit bypasses sqlx's transaction-depth
        // tracking, so dropping `tx` afterwards queues a
        // rollback that finds no transaction and is
        // ignored by the worker / pool reset; on a
        // non-lock commit failure that same drop rolls
        // the still-open transaction back, matching the
        // documented not-committed outcome.
        retry_locked(&mut tx, self.busy_timeout, |conn| {
            Box::pin(async move {
                sqlx::raw_sql(sqlx::AssertSqlSafe("COMMIT"))
                    .execute(conn)
                    .await
                    .map_err(|err| map_error("commit transaction", err))
            })
        })
        .await?;
        drop(tx);
        tracing::debug!("transaction committed");
        Ok(())
    }

    /// Rolls back the transaction, consuming it.
    ///
    /// # Errors
    ///
    /// Returns a database error when `ROLLBACK` fails.
    #[tracing::instrument(skip_all)]
    pub async fn rollback(self) -> Result<()> {
        let mut tx = self.take()?;
        // Same bounded lock retry as `commit`; dropping
        // `tx` afterwards queues a no-op rollback (see
        // there).
        retry_locked(&mut tx, self.busy_timeout, |conn| {
            Box::pin(async move {
                sqlx::raw_sql(sqlx::AssertSqlSafe("ROLLBACK"))
                    .execute(conn)
                    .await
                    .map_err(|err| map_error("rollback transaction", err))
            })
        })
        .await?;
        drop(tx);
        tracing::debug!("transaction rolled back");
        Ok(())
    }

    /// Takes the sqlx transaction out of the mutex for
    /// commit/rollback.
    fn take(&self) -> Result<sqlx::Transaction<'static, Sqlite>> {
        // `try_lock` cannot block here in practice: commit
        // consumes `self`, and a live stream borrows
        // `&Transaction`, so no producer can hold the mutex
        // while commit runs in safe code. A contended lock
        // means a concurrent `&self` statement is in flight;
        // report it instead of deadlocking.
        let mut guard = self
            .inner
            .try_lock()
            .map_err(|_| Error::invalid_query("transaction has a statement still in flight"))?;
        guard
            .take()
            .ok_or_else(|| Error::invalid_query("transaction already finished"))
    }

    /// Runs `f` in a savepoint: releases it when the closure
    /// returns `Ok`, rolls back to it (and releases it) when
    /// it returns `Err`, leaving the outer transaction usable
    /// either way. This is the nesting mechanism and the way
    /// to recover from a statement error mid-transaction.
    ///
    /// # Errors
    ///
    /// Propagates the closure's error after rolling back to
    /// the savepoint, or a database error from savepoint
    /// control statements.
    pub async fn savepoint<T, F>(&mut self, f: F) -> Result<T>
    where
        F: AsyncFnOnce(&mut Transaction) -> Result<T>,
    {
        self.savepoint_counter += 1;
        let name = format!("relora_sp_{}", self.savepoint_counter);
        self.execute_internal(&format!("SAVEPOINT {name}")).await?;
        match f(self).await {
            Ok(value) => {
                self.execute_internal(&format!("RELEASE {name}")).await?;
                Ok(value)
            }
            Err(err) => {
                // Roll back to the savepoint, then release it:
                // ROLLBACK TO alone keeps the savepoint (and
                // its locks) alive.
                if let Err(rollback_err) =
                    self.execute_internal(&format!("ROLLBACK TO {name}")).await
                {
                    tracing::warn!(
                        error = %rollback_err,
                        "savepoint rollback failed; propagating original error"
                    );
                } else if let Err(release_err) =
                    self.execute_internal(&format!("RELEASE {name}")).await
                {
                    tracing::warn!(
                        error = %release_err,
                        "savepoint release after rollback failed; propagating original error"
                    );
                }
                Err(err)
            }
        }
    }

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
    /// Returns the mapped database error, or [`Error::Decode`]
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
    /// order.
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
}

impl Executor for Transaction {
    fn dialect(&self) -> Dialect {
        Dialect::Sqlite
    }

    #[tracing::instrument(skip_all, fields(table = M::TABLE.name))]
    async fn fetch_models<'a, M: Model + 'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> Result<Vec<M>> {
        let mut guard = self.lock_conn().await?;
        let tx = finished(&mut guard)?;
        fetch_models_on::<M>(tx, self.busy_timeout, sql.as_str(), params).await
    }

    #[tracing::instrument(skip_all, fields(params = params.len()))]
    async fn execute<'a>(&'a self, sql: Sql<'a>, params: Vec<Value>) -> Result<u64> {
        let mut guard = self.lock_conn().await?;
        let tx = finished(&mut guard)?;
        execute_on(tx, self.busy_timeout, sql.as_str(), params).await
    }

    #[tracing::instrument(skip_all, fields(params = params.len()))]
    async fn fetch_scalar_i64<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> Result<Option<i64>> {
        let mut guard = self.lock_conn().await?;
        let tx = finished(&mut guard)?;
        fetch_scalar_i64_on(tx, self.busy_timeout, sql.as_str(), params).await
    }

    #[tracing::instrument(skip_all, fields(params = params.len()))]
    async fn fetch_rows<'a>(&'a self, sql: Sql<'a>, params: Vec<Value>) -> Result<Vec<RawRow>> {
        let mut guard = self.lock_conn().await?;
        let tx = finished(&mut guard)?;
        fetch_rows_on(tx, self.busy_timeout, sql.as_str(), params).await
    }

    /// Index-decode fast path (no column-name clones); see
    /// `Executor::fetch_values`.
    #[tracing::instrument(skip_all, fields(params = params.len()))]
    async fn fetch_values<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> Result<Vec<Vec<Value>>> {
        let mut guard = self.lock_conn().await?;
        let tx = finished(&mut guard)?;
        fetch_values_on(tx, self.busy_timeout, sql.as_str(), params).await
    }

    /// Atomic batch under a savepoint inside this
    /// transaction: failure rolls back only the batch, the
    /// outer transaction stays usable.
    #[tracing::instrument(skip_all, fields(statements = statements.len()))]
    async fn fetch_rows_atomic<'a, V>(
        &'a self,
        statements: Vec<(OwnedSql, Vec<Value>)>,
        validate: V,
    ) -> Result<Vec<Vec<RawRow>>>
    where
        V: FnOnce(&[Vec<RawRow>]) -> Result<()> + Send + 'a,
    {
        let mut guard = self.lock_conn().await?;
        let tx = finished(&mut guard)?;
        fetch_rows_atomic_on(tx, self.busy_timeout, statements, validate).await
    }

    fn stream_models<M: Model + 'static>(
        &self,
        sql: OwnedSql,
        params: Vec<Value>,
    ) -> ModelStream<'_, M> {
        // The producer owns the transaction mutex (and thus
        // the connection) until the stream is exhausted or
        // dropped; other statements on this transaction
        // serialize behind it. The stream borrows
        // `&Transaction`, so commit cannot race it.
        let inner = Arc::clone(&self.inner);
        let busy_timeout = self.busy_timeout;
        spawn_stream(move |sender| async move {
            let acquired = tokio::select! {
                biased;
                () = sender.closed() => return,
                guard = inner.lock() => guard,
            };
            let mut guard = acquired;
            match guard.as_mut() {
                Some(tx) => produce_on(tx, busy_timeout, sql.as_str(), params, sender).await,
                None => {
                    let _ = sender
                        .send(StreamItem::Row(Err(Error::invalid_query(
                            "transaction already finished",
                        ))))
                        .await;
                }
            }
        })
    }
}

/// The locked transaction connection, or an error when the
/// transaction already finished (commit/rollback took it).
fn finished<'a>(
    guard: &'a mut tokio::sync::MutexGuard<'_, Option<sqlx::Transaction<'static, Sqlite>>>,
) -> Result<&'a mut sqlx::sqlite::SqliteConnection> {
    guard
        .as_mut()
        .map(|tx| &mut **tx)
        .ok_or_else(|| Error::invalid_query("transaction already finished"))
}
