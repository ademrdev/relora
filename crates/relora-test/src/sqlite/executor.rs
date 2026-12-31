//! `Executor` delegation to the inner database.

use relora_core::{Dialect, Executor, Model, ModelStream, OwnedSql, RawRow, Sql, Value};

use super::SqliteTestDb;

impl Executor for SqliteTestDb {
    fn dialect(&self) -> Dialect {
        Dialect::Sqlite
    }

    async fn fetch_models<'a, M: Model + 'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> relora_core::Result<Vec<M>> {
        self.db.fetch_models(sql, params).await
    }

    async fn execute<'a>(&'a self, sql: Sql<'a>, params: Vec<Value>) -> relora_core::Result<u64> {
        self.db.execute(sql, params).await
    }

    async fn fetch_scalar_i64<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> relora_core::Result<Option<i64>> {
        self.db.fetch_scalar_i64(sql, params).await
    }

    async fn fetch_rows<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> relora_core::Result<Vec<RawRow>> {
        self.db.fetch_rows(sql, params).await
    }

    async fn fetch_values<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> relora_core::Result<Vec<Vec<Value>>> {
        self.db.fetch_values(sql, params).await
    }

    async fn fetch_rows_atomic<'a, V>(
        &'a self,
        statements: Vec<(OwnedSql, Vec<Value>)>,
        validate: V,
    ) -> relora_core::Result<Vec<Vec<RawRow>>>
    where
        V: FnOnce(&[Vec<RawRow>]) -> relora_core::Result<()> + Send + 'a,
    {
        self.db.fetch_rows_atomic(statements, validate).await
    }

    fn stream_models<M: Model + 'static>(
        &self,
        sql: OwnedSql,
        params: Vec<Value>,
    ) -> ModelStream<'_, M> {
        self.db.stream_models(sql, params)
    }
}
