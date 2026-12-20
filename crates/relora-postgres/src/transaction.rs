//! [`Transaction`]: one connection, explicit commit/rollback,
//! savepoints for nesting, and isolation options.

use relora_core::{AssertSqlSafe, Error, Executor, Model, RawRow, Result, Sql, Value};
use sqlx::Postgres;
use tokio::sync::Mutex;

use crate::error_map::map_error;
use crate::execute::{execute_on, fetch_models_on, fetch_rows_on, fetch_scalar_i64_on};

/// Transaction isolation level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IsolationLevel {
    /// Postgres default: each statement sees a new snapshot.
    #[default]
    ReadCommitted,
    /// One snapshot for the whole transaction; serialization
    /// failures possible on write conflicts.
    RepeatableRead,
    /// Full serializability; be ready to retry on SQLSTATE 40001.
    Serializable,
}

impl IsolationLevel {
    /// SQL spelling for `SET TRANSACTION`.
    #[must_use]
    pub const fn as_sql(self) -> &'static str {
        match self {
            Self::ReadCommitted => "READ COMMITTED",
            Self::RepeatableRead => "REPEATABLE READ",
            Self::Serializable => "SERIALIZABLE",
        }
    }
}

/// Options for beginning a transaction.
#[derive(Debug, Clone, Copy, Default)]
pub struct TxOptions {
    /// Isolation level; `None` uses the server default.
    pub isolation: Option<IsolationLevel>,
    /// `READ ONLY` transaction.
    pub read_only: bool,
    /// `DEFERRABLE` (only valid with `SERIALIZABLE` + `READ ONLY`):
    /// waits for a safe snapshot with no serialization failures.
    pub deferrable: bool,
}

impl TxOptions {
    /// Sets the isolation level.
    #[must_use]
    pub const fn isolation(mut self, level: IsolationLevel) -> Self {
        self.isolation = Some(level);
        self
    }

    /// Marks the transaction read-only.
    #[must_use]
    pub const fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    /// Marks the transaction deferrable (requires serializable +
    /// read-only).
    #[must_use]
    pub const fn deferrable(mut self) -> Self {
        self.deferrable = true;
        self
    }

    /// Validates option combinations.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidConfig`] when `deferrable` is set
    /// without serializable read-only.
    pub fn validate(&self) -> Result<()> {
        if self.deferrable
            && !(self.read_only && self.isolation == Some(IsolationLevel::Serializable))
        {
            return Err(Error::invalid_config(
                "deferrable transactions require SERIALIZABLE READ ONLY",
            ));
        }
        Ok(())
    }

    /// `SET TRANSACTION ...` statement, or `None` for defaults.
    /// Built only from enum labels and booleans — no user text.
    fn set_transaction_sql(self) -> Option<String> {
        if self.isolation.is_none() && !self.read_only && !self.deferrable {
            return None;
        }
        let mut sql = String::from("SET TRANSACTION");
        if let Some(level) = self.isolation {
            sql.push_str(" ISOLATION LEVEL ");
            sql.push_str(level.as_sql());
        }
        if self.read_only {
            sql.push_str(" READ ONLY");
        }
        if self.deferrable {
            sql.push_str(" DEFERRABLE");
        }
        Some(sql)
    }
}

/// An open Postgres transaction on a single connection.
///
/// Implements [`Executor`] with `&self` methods (internally
/// serialized), so the same builder/Active Record code runs inside
/// and outside transactions. [`Transaction::commit`] and
/// [`Transaction::rollback`] consume the transaction — use after
/// commit is a compile error. Dropping without either rolls back
/// (sqlx queues the rollback; prefer explicit handling or the
/// closure form [`Database::transaction`](crate::Database::transaction)).
///
/// Nesting is via [`Transaction::savepoint`], not nested `BEGIN`.
pub struct Transaction {
    inner: Mutex<Option<sqlx::Transaction<'static, Postgres>>>,
    savepoint_counter: u64,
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
    pub(crate) fn new(tx: sqlx::Transaction<'static, Postgres>) -> Self {
        Self {
            inner: Mutex::new(Some(tx)),
            savepoint_counter: 0,
        }
    }

    /// Applies `SET TRANSACTION` options as the first statement.
    pub(crate) async fn apply_options(&mut self, options: &TxOptions) -> Result<()> {
        if let Some(sql) = options.set_transaction_sql() {
            self.execute_internal(&sql).await?;
        }
        Ok(())
    }

    /// Commits the transaction, consuming it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] if already finished, or the
    /// mapped database error when commit fails (for example a
    /// deferred constraint or serialization failure).
    #[tracing::instrument(skip_all)]
    pub async fn commit(mut self) -> Result<()> {
        let tx = self.take_inner()?;
        tx.commit()
            .await
            .map_err(|err| map_error("commit transaction", err))?;
        tracing::debug!("transaction committed");
        Ok(())
    }

    /// Rolls back the transaction, consuming it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] if already finished, or the
    /// mapped database error when rollback fails.
    #[tracing::instrument(skip_all)]
    pub async fn rollback(mut self) -> Result<()> {
        let tx = self.take_inner()?;
        tx.rollback()
            .await
            .map_err(|err| map_error("roll back transaction", err))?;
        tracing::debug!("transaction rolled back");
        Ok(())
    }

    /// Takes the inner sqlx transaction out, erroring if finished.
    fn take_inner(&mut self) -> Result<sqlx::Transaction<'static, Postgres>> {
        self.inner
            .get_mut()
            .take()
            .ok_or_else(|| Error::invalid_query("transaction already finished"))
    }

    /// Runs `f` inside a savepoint: releases it on `Ok`, rolls back
    /// to it on `Err` (including `?` early return) and propagates
    /// the error. Savepoints nest: the closure receives the same
    /// `&mut Transaction` and may open further savepoints.
    ///
    /// # Errors
    ///
    /// Propagates the closure's error after rolling back to the
    /// savepoint, or a database error from savepoint management.
    #[tracing::instrument(skip_all)]
    pub async fn savepoint<T, F>(&mut self, f: F) -> Result<T>
    where
        F: AsyncFnOnce(&mut Transaction) -> Result<T>,
    {
        self.savepoint_counter += 1;
        // Identifier is generated from a counter only — safe.
        let name = format!("relora_sp_{}", self.savepoint_counter);
        self.execute_internal(&format!("SAVEPOINT {name}")).await?;
        match f(self).await {
            Ok(value) => {
                self.execute_internal(&format!("RELEASE SAVEPOINT {name}"))
                    .await?;
                Ok(value)
            }
            Err(err) => {
                let rollback = self
                    .execute_internal(&format!("ROLLBACK TO SAVEPOINT {name}"))
                    .await;
                if let Err(rollback_err) = rollback {
                    tracing::warn!(
                        error = %rollback_err,
                        "rollback to savepoint failed; propagating original error"
                    );
                } else {
                    // Release after rollback-to so the savepoint
                    // does not linger for the rest of the tx.
                    let _ = self
                        .execute_internal(&format!("RELEASE SAVEPOINT {name}"))
                        .await;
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

    /// Executes a parameterless internal statement (savepoint and
    /// `SET TRANSACTION` management).
    async fn execute_internal(&self, sql: &str) -> Result<()> {
        let mut guard = self.inner.lock().await;
        let tx = guard
            .as_mut()
            .ok_or_else(|| Error::invalid_query("transaction already finished"))?;
        execute_on(tx, sql, Vec::new()).await.map(|_| ())
    }
}

impl Executor for Transaction {
    #[tracing::instrument(skip_all, fields(table = M::TABLE.name))]
    async fn fetch_models<'a, M: Model + 'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> Result<Vec<M>> {
        let mut guard = self.inner.lock().await;
        let tx = guard
            .as_mut()
            .ok_or_else(|| Error::invalid_query("transaction already finished"))?;
        fetch_models_on(tx, sql.as_str(), params).await
    }

    #[tracing::instrument(skip_all, fields(params = params.len()))]
    async fn execute<'a>(&'a self, sql: Sql<'a>, params: Vec<Value>) -> Result<u64> {
        let mut guard = self.inner.lock().await;
        let tx = guard
            .as_mut()
            .ok_or_else(|| Error::invalid_query("transaction already finished"))?;
        execute_on(tx, sql.as_str(), params).await
    }

    #[tracing::instrument(skip_all, fields(params = params.len()))]
    async fn fetch_scalar_i64<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> Result<Option<i64>> {
        let mut guard = self.inner.lock().await;
        let tx = guard
            .as_mut()
            .ok_or_else(|| Error::invalid_query("transaction already finished"))?;
        fetch_scalar_i64_on(tx, sql.as_str(), params).await
    }

    #[tracing::instrument(skip_all, fields(params = params.len()))]
    async fn fetch_rows<'a>(&'a self, sql: Sql<'a>, params: Vec<Value>) -> Result<Vec<RawRow>> {
        let mut guard = self.inner.lock().await;
        let tx = guard
            .as_mut()
            .ok_or_else(|| Error::invalid_query("transaction already finished"))?;
        fetch_rows_on(tx, sql.as_str(), params).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tx_options_validation_and_sql() {
        assert!(TxOptions::default().validate().is_ok());
        assert_eq!(TxOptions::default().set_transaction_sql(), None);

        let read_only = TxOptions::default().read_only();
        assert_eq!(
            read_only.set_transaction_sql().as_deref(),
            Some("SET TRANSACTION READ ONLY")
        );

        let serializable = TxOptions::default()
            .isolation(IsolationLevel::Serializable)
            .read_only()
            .deferrable();
        assert!(serializable.validate().is_ok());
        assert_eq!(
            serializable.set_transaction_sql().as_deref(),
            Some("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE READ ONLY DEFERRABLE")
        );

        let bad = TxOptions::default().deferrable();
        assert!(matches!(bad.validate(), Err(Error::InvalidConfig { .. })));
    }

    /// Compile-time misuse checks: commit consumes the transaction,
    /// so use-after-commit and double-commit do not compile; the
    /// transaction future is `Send`.
    #[test]
    fn transaction_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<Transaction>();
        assert_send::<crate::Database>();
    }
}
