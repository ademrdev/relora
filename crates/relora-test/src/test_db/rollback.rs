//! [`Rollback`]: rollback-only transaction isolation
//! (split from `test_db.rs`; see [`super::TestDb`]).

use relora_core::{Executor, Model, ModelStream, OwnedSql, RawRow, Sql, SqlProvenance, Value};
use relora_postgres::Transaction;

use crate::error::Result;

/// A transaction that exists only to be rolled back; see
/// [`super::TestDb::begin_rollback`]. Implements [`Executor`], so test
/// code runs against `&rollback` unchanged (builder and Active
/// Record calls generate their SQL, which is accepted). There is
/// deliberately no commit path and no raw-SQL access: the inner
/// transaction is not exposed, and every executor method rejects
/// asserted raw SQL ([`SqlProvenance::Asserted`]) with
/// [`Error::InvalidQuery`](relora_core::Error::InvalidQuery) —
/// hand-written SQL could contain `COMMIT` and silently break
/// rollback isolation, so `AssertSqlSafe("COMMIT")` (or any other
/// raw statement) never reaches the connection. The same applies
/// through a `RecordingExecutor<Rollback>`, which delegates here.
/// Use the builder/Active Record APIs inside rollback mode; run
/// raw setup SQL on the [`super::TestDb`] itself, outside the rollback.
#[derive(Debug)]
pub struct Rollback {
    pub(super) tx: Transaction,
}

impl Rollback {
    /// Rolls back, discarding everything done in the transaction.
    ///
    /// # Errors
    ///
    /// Returns the database error when rollback fails.
    pub async fn rollback(self) -> Result<()> {
        self.tx.rollback().await?;
        Ok(())
    }
}

/// Rejects asserted raw SQL inside rollback mode: it could carry
/// `COMMIT`/`ROLLBACK`/`BEGIN` and break the isolation this type
/// exists to guarantee. Only Relora-generated SQL runs here.
fn reject_asserted(sql: Sql<'_>) -> relora_core::Result<()> {
    if sql.provenance() == SqlProvenance::Asserted {
        return Err(relora_core::Error::invalid_query(
            "raw SQL is not allowed in rollback mode: asserted SQL could contain COMMIT and break rollback isolation; use the builder or Active Record APIs, or run raw SQL on the TestDb outside the rollback",
        ));
    }
    Ok(())
}

impl Executor for Rollback {
    async fn fetch_models<'a, M: Model + 'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> relora_core::Result<Vec<M>> {
        reject_asserted(sql)?;
        self.tx.fetch_models(sql, params).await
    }

    async fn execute<'a>(&'a self, sql: Sql<'a>, params: Vec<Value>) -> relora_core::Result<u64> {
        reject_asserted(sql)?;
        self.tx.execute(sql, params).await
    }

    async fn fetch_scalar_i64<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> relora_core::Result<Option<i64>> {
        reject_asserted(sql)?;
        self.tx.fetch_scalar_i64(sql, params).await
    }

    async fn fetch_rows<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> relora_core::Result<Vec<RawRow>> {
        reject_asserted(sql)?;
        self.tx.fetch_rows(sql, params).await
    }

    async fn fetch_values<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> relora_core::Result<Vec<Vec<Value>>> {
        reject_asserted(sql)?;
        self.tx.fetch_values(sql, params).await
    }

    async fn fetch_rows_atomic<'a, V>(
        &'a self,
        statements: Vec<(OwnedSql, Vec<Value>)>,
        validate: V,
    ) -> relora_core::Result<Vec<Vec<RawRow>>>
    where
        V: FnOnce(&[Vec<RawRow>]) -> relora_core::Result<()> + Send + 'a,
    {
        for (sql, _) in &statements {
            reject_asserted(sql.as_sql())?;
        }
        self.tx.fetch_rows_atomic(statements, validate).await
    }

    fn stream_models<M: Model + 'static>(
        &self,
        sql: OwnedSql,
        params: Vec<Value>,
    ) -> ModelStream<'_, M> {
        // Same provenance rule as every other method: asserted
        // raw SQL is refused, as one terminal stream error.
        if let Err(error) = reject_asserted(sql.as_sql()) {
            return relora_core::stream_error(error);
        }
        self.tx.stream_models(sql, params)
    }
}
