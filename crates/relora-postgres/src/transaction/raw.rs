//! Raw SQL escape hatches on [`Transaction`] (split from
//! `transaction.rs`). Every method delegates to the
//! [`Executor`] implementation, so aborted-state tracking
//! and the in-flight guard apply exactly as for generated
//! SQL: a raw statement error caught inside the
//! transaction, or a raw statement future dropped
//! mid-flight, surfaces at commit instead of silently
//! rolling back.

use relora_core::{AssertSqlSafe, Executor, Model, ModelStream, RawRow, Result, Value};

use super::Transaction;

impl Transaction {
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
    /// Returns the mapped database error, or [`relora_core::Error::Decode`] for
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
    /// Returns the mapped database error or [`relora_core::Error::Decode`].
    pub async fn raw_fetch_models<M: Model>(
        &self,
        sql: AssertSqlSafe<'_>,
        params: Vec<Value>,
    ) -> Result<Vec<M>> {
        self.fetch_models(sql.into(), params).await
    }

    /// Raw SQL escape hatch: streams models row by row inside
    /// this transaction. The query must select exactly `M`'s
    /// columns in metadata order. Same semantics as
    /// `Query::fetch_stream`: nothing executes until first
    /// poll, the transaction connection is held until the
    /// stream is exhausted or dropped (consume or drop it
    /// before other statements on this transaction), the first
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
    /// Returns the mapped database error or [`relora_core::Error::Decode`].
    pub async fn raw_fetch_scalar_i64(
        &self,
        sql: AssertSqlSafe<'_>,
        params: Vec<Value>,
    ) -> Result<Option<i64>> {
        self.fetch_scalar_i64(sql.into(), params).await
    }
}
