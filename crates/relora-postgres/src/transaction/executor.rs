//! [`Executor`] implementation for [`Transaction`]: every
//! statement funnels through aborted-state tracking and
//! the in-flight guard, so a statement future dropped
//! mid-flight (caught cancellation/timeout) records an
//! unknown abort instead of letting commit silently roll
//! back while reporting success (audit HIGH).

use std::sync::Arc;

use relora_core::{Error, Executor, Model, ModelStream, OwnedSql, RawRow, Result, Sql, Value};

use super::{Transaction, guarded};
use crate::execute::{
    execute_on, fetch_models_on, fetch_rows_on, fetch_scalar_i64_on, fetch_values_on,
};
use crate::stream::{StreamItem, produce_on, spawn_stream};

impl Executor for Transaction {
    #[tracing::instrument(skip_all, fields(table = M::TABLE.name))]
    async fn fetch_models<'a, M: Model + 'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> Result<Vec<M>> {
        let state = Arc::clone(&self.aborted);
        guarded(state, "fetch models", async {
            let mut guard = self.inner.lock().await;
            let tx = guard
                .as_mut()
                .ok_or_else(|| Error::invalid_query("transaction already finished"))?;
            self.track(fetch_models_on(tx, sql.as_str(), params).await)
        })
        .await
    }

    #[tracing::instrument(skip_all, fields(params = params.len()))]
    async fn execute<'a>(&'a self, sql: Sql<'a>, params: Vec<Value>) -> Result<u64> {
        let state = Arc::clone(&self.aborted);
        guarded(state, "execute query", async {
            let mut guard = self.inner.lock().await;
            let tx = guard
                .as_mut()
                .ok_or_else(|| Error::invalid_query("transaction already finished"))?;
            self.track(execute_on(tx, sql.as_str(), params).await)
        })
        .await
    }

    #[tracing::instrument(skip_all, fields(params = params.len()))]
    async fn fetch_scalar_i64<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> Result<Option<i64>> {
        let state = Arc::clone(&self.aborted);
        guarded(state, "fetch scalar", async {
            let mut guard = self.inner.lock().await;
            let tx = guard
                .as_mut()
                .ok_or_else(|| Error::invalid_query("transaction already finished"))?;
            self.track(fetch_scalar_i64_on(tx, sql.as_str(), params).await)
        })
        .await
    }

    #[tracing::instrument(skip_all, fields(params = params.len()))]
    async fn fetch_rows<'a>(&'a self, sql: Sql<'a>, params: Vec<Value>) -> Result<Vec<RawRow>> {
        let state = Arc::clone(&self.aborted);
        guarded(state, "fetch rows", async {
            let mut guard = self.inner.lock().await;
            let tx = guard
                .as_mut()
                .ok_or_else(|| Error::invalid_query("transaction already finished"))?;
            self.track(fetch_rows_on(tx, sql.as_str(), params).await)
        })
        .await
    }

    /// Index-decode fast path (no column-name clones), with
    /// the same aborted-state tracking as `fetch_rows`; see
    /// `Executor::fetch_values`.
    #[tracing::instrument(skip_all, fields(params = params.len()))]
    async fn fetch_values<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> Result<Vec<Vec<Value>>> {
        let state = Arc::clone(&self.aborted);
        guarded(state, "fetch rows", async {
            let mut guard = self.inner.lock().await;
            let tx = guard
                .as_mut()
                .ok_or_else(|| Error::invalid_query("transaction already finished"))?;
            self.track(fetch_values_on(tx, sql.as_str(), params).await)
        })
        .await
    }

    /// Atomic batch under a savepoint inside this
    /// transaction (see `Transaction::fetch_rows_atomic`).
    #[tracing::instrument(skip_all, fields(statements = statements.len()))]
    async fn fetch_rows_atomic<'a, V>(
        &'a self,
        statements: Vec<(OwnedSql, Vec<Value>)>,
        validate: V,
    ) -> Result<Vec<Vec<RawRow>>>
    where
        V: FnOnce(&[Vec<RawRow>]) -> Result<()> + Send + 'a,
    {
        Transaction::fetch_rows_atomic(self, statements, validate).await
    }

    fn stream_models<M: Model + 'static>(
        &self,
        sql: OwnedSql,
        params: Vec<Value>,
    ) -> ModelStream<'_, M> {
        // The producer owns the transaction mutex for the whole
        // stream: other statements on this transaction serialize
        // behind it, exactly as they serialize behind any
        // in-flight statement. Consume or drop the stream
        // before issuing them.
        let inner = Arc::clone(&self.inner);
        let aborted = Arc::clone(&self.aborted);
        spawn_stream(move |sender| async move {
            // In-flight guard (audit MEDIUM): producer death
            // (panic/abort) mid-stream records an unknown
            // abort, so catching the consumer's terminal
            // error item and returning Ok cannot commit over
            // a silently aborted transaction. Normal exits —
            // exhausted, terminal error drained, consumer
            // dropped and statement drained — disarm it; any
            // drained statement error is recorded by
            // `produce_on` itself.
            let state = Arc::clone(&aborted);
            guarded(state, "stream rows", async move {
                // Observe consumer drop while waiting for the
                // transaction mutex (audit MEDIUM), exactly as
                // while waiting for a pooled connection.
                let mut guard = tokio::select! {
                    biased;
                    () = sender.closed() => return,
                    guard = inner.lock_owned() => guard,
                };
                match guard.as_mut() {
                    Some(tx) => produce_on(tx, sql.as_str(), params, sender, Some(aborted)).await,
                    None => {
                        let _ = sender
                            .send(StreamItem::Row(Err(Error::invalid_query(
                                "transaction already finished",
                            ))))
                            .await;
                    }
                }
            })
            .await;
        })
    }
}
