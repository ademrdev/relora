//! [`RecordingExecutor`]: wraps any [`Executor`] and records the
//! SQL text of every statement, for query-count and
//! query-shape assertions (the classic N+1 guard).
//!
//! Only SQL strings are stored — never parameter values — so
//! recordings and assertion messages cannot leak row data.
//! Statements are recorded when attempted, before execution, so
//! failed queries count too (an N+1 guard should see them).

use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use relora_core::{
    Dialect, Executor, Model, ModelStream, OwnedSql, RawRow, Result, Sql, Stream, Value,
};

/// An [`Executor`] wrapper recording every SQL statement it runs.
///
/// Clone shares the same recording log (when the inner executor is
/// `Clone`, e.g. `Database`), so clones handed to different code
/// paths still assert together.
///
/// ```
/// # async fn run<E: relora_core::Executor + Clone>(db: &E) -> relora_core::Result<()> {
/// use relora_core::{AssertSqlSafe, Executor as _};
/// use relora_test::RecordingExecutor;
///
/// let recording = RecordingExecutor::new(db.clone());
/// recording
///     .execute(AssertSqlSafe("SELECT 1").into(), vec![])
///     .await?;
/// recording.assert_query_count(1);
/// recording.assert_sql_contains("SELECT");
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct RecordingExecutor<E> {
    inner: E,
    queries: Arc<Mutex<Vec<String>>>,
}

/// Manual `Debug`: recorded-query count only. Recorded SQL may
/// embed literals from raw call sites and the inner executor may
/// hold connection details, so neither is printed.
impl<E> std::fmt::Debug for RecordingExecutor<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordingExecutor")
            .field("queries", &self.query_count())
            .finish_non_exhaustive()
    }
}

impl<E> RecordingExecutor<E> {
    /// Wraps `inner` with an empty recording log.
    pub fn new(inner: E) -> Self {
        Self {
            inner,
            queries: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// The wrapped executor.
    #[must_use]
    pub fn inner(&self) -> &E {
        &self.inner
    }

    /// Consumes the wrapper, returning the inner executor. The log
    /// is dropped unless a clone still holds it.
    #[must_use]
    pub fn into_inner(self) -> E {
        self.inner
    }

    /// Every recorded SQL statement, in execution order.
    #[must_use]
    pub fn queries(&self) -> Vec<String> {
        self.lock().clone()
    }

    /// Number of recorded statements.
    #[must_use]
    pub fn query_count(&self) -> usize {
        self.lock().len()
    }

    /// Clears the recording log (shared with clones).
    pub fn reset(&self) {
        self.lock().clear();
    }

    /// Asserts exactly `expected` statements were recorded.
    ///
    /// # Panics
    ///
    /// Panics with the recorded SQL when the count differs.
    #[allow(clippy::panic)]
    pub fn assert_query_count(&self, expected: usize) {
        let queries = self.queries();
        assert!(
            queries.len() == expected,
            "expected {expected} quer{} but recorded {}:\n{}",
            if expected == 1 { "y" } else { "ies" },
            queries.len(),
            format_queries(&queries),
        );
    }

    /// Asserts at least one recorded statement contains `needle`
    /// (case-sensitive substring, e.g. `"FOR UPDATE"`).
    ///
    /// # Panics
    ///
    /// Panics with the recorded SQL when no statement matches.
    #[allow(clippy::panic)]
    pub fn assert_sql_contains(&self, needle: &str) {
        let queries = self.queries();
        assert!(
            queries.iter().any(|sql| sql.contains(needle)),
            "no recorded query contains {needle:?}; recorded:\n{}",
            format_queries(&queries),
        );
    }

    /// Asserts no recorded statement contains `needle`.
    ///
    /// # Panics
    ///
    /// Panics with the recorded SQL when a statement matches.
    #[allow(clippy::panic)]
    pub fn assert_sql_not_contains(&self, needle: &str) {
        let queries = self.queries();
        assert!(
            !queries.iter().any(|sql| sql.contains(needle)),
            "a recorded query unexpectedly contains {needle:?}; recorded:\n{}",
            format_queries(&queries),
        );
    }

    fn record(&self, sql: &str) {
        self.lock().push(sql.to_owned());
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<String>> {
        self.queries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Numbered SQL list for assertion messages.
fn format_queries(queries: &[String]) -> String {
    if queries.is_empty() {
        return "  (none)".to_owned();
    }
    queries
        .iter()
        .enumerate()
        .map(|(index, sql)| format!("  {}. {sql}", index + 1))
        .collect::<Vec<_>>()
        .join("\n")
}

impl<E: Executor> Executor for RecordingExecutor<E> {
    fn dialect(&self) -> Dialect {
        self.inner.dialect()
    }

    async fn fetch_models<'a, M: Model + 'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> Result<Vec<M>> {
        self.record(sql.as_str());
        self.inner.fetch_models(sql, params).await
    }

    async fn execute<'a>(&'a self, sql: Sql<'a>, params: Vec<Value>) -> Result<u64> {
        self.record(sql.as_str());
        self.inner.execute(sql, params).await
    }

    async fn fetch_scalar_i64<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> Result<Option<i64>> {
        self.record(sql.as_str());
        self.inner.fetch_scalar_i64(sql, params).await
    }

    async fn fetch_rows<'a>(&'a self, sql: Sql<'a>, params: Vec<Value>) -> Result<Vec<RawRow>> {
        self.record(sql.as_str());
        self.inner.fetch_rows(sql, params).await
    }

    async fn fetch_values<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> Result<Vec<Vec<Value>>> {
        self.record(sql.as_str());
        self.inner.fetch_values(sql, params).await
    }

    async fn fetch_rows_atomic<'a, V>(
        &'a self,
        statements: Vec<(OwnedSql, Vec<Value>)>,
        validate: V,
    ) -> Result<Vec<Vec<RawRow>>>
    where
        V: FnOnce(&[Vec<RawRow>]) -> Result<()> + Send + 'a,
    {
        for (sql, _) in &statements {
            self.record(sql.as_str());
        }
        self.inner.fetch_rows_atomic(statements, validate).await
    }

    fn stream_models<M: Model + 'static>(
        &self,
        sql: OwnedSql,
        params: Vec<Value>,
    ) -> ModelStream<'_, M> {
        // Recorded on first poll, not at build (audit LOW):
        // building a stream executes nothing, and a stream
        // dropped unpolled must not count as a query. The
        // inner stream is also built lazily on first poll.
        Box::pin(RecordingStream {
            executor: self,
            queries: Arc::clone(&self.queries),
            pending: Some((sql, params)),
            inner: None,
        })
    }
}

/// Stream wrapper recording its statement on first poll.
struct RecordingStream<'a, E, M> {
    executor: &'a RecordingExecutor<E>,
    queries: Arc<Mutex<Vec<String>>>,
    pending: Option<(OwnedSql, Vec<Value>)>,
    inner: Option<ModelStream<'a, M>>,
}

impl<E: Executor, M: Model + 'static> Stream for RecordingStream<'_, E, M> {
    type Item = Result<M>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        // All fields are `Unpin` (references, `Arc`, options
        // of owned data and a boxed stream).
        let this = self.get_mut();
        if this.inner.is_none() {
            let Some((sql, params)) = this.pending.take() else {
                return Poll::Ready(None);
            };
            this.queries
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(sql.as_str().to_owned());
            this.inner = Some(this.executor.inner.stream_models(sql, params));
        }
        match &mut this.inner {
            Some(inner) => inner.as_mut().poll_next(cx),
            None => Poll::Ready(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use relora_core::AssertSqlSafe;

    use super::*;

    /// Executor double returning empty results; records via wrapper.
    #[derive(Clone)]
    struct Stub;

    impl Executor for Stub {
        fn fetch_models<'a, M: Model + 'a>(
            &'a self,
            _sql: Sql<'a>,
            _params: Vec<Value>,
        ) -> impl Future<Output = Result<Vec<M>>> + Send + 'a {
            std::future::ready(Ok(Vec::new()))
        }

        fn execute<'a>(
            &'a self,
            _sql: Sql<'a>,
            _params: Vec<Value>,
        ) -> impl Future<Output = Result<u64>> + Send + 'a {
            std::future::ready(Ok(0))
        }

        fn fetch_scalar_i64<'a>(
            &'a self,
            _sql: Sql<'a>,
            _params: Vec<Value>,
        ) -> impl Future<Output = Result<Option<i64>>> + Send + 'a {
            std::future::ready(Ok(None))
        }

        fn fetch_rows<'a>(
            &'a self,
            _sql: Sql<'a>,
            _params: Vec<Value>,
        ) -> impl Future<Output = Result<Vec<RawRow>>> + Send + 'a {
            std::future::ready(Ok(Vec::new()))
        }
    }

    fn block_on<F: Future>(future: F) -> F::Output {
        use std::task::{Context, Poll};
        let waker = std::task::Waker::noop();
        let mut cx = Context::from_waker(waker);
        let mut future = Box::pin(future);
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(output) => output,
            Poll::Pending => panic!("stub future pended"),
        }
    }

    #[test]
    fn records_sql_only_and_asserts() {
        let recording = RecordingExecutor::new(Stub);
        block_on(recording.execute(
            AssertSqlSafe("UPDATE users SET email = $1").into(),
            vec![Value::Text("secret@example.com".to_owned())],
        ))
        .unwrap();
        block_on(
            recording.fetch_scalar_i64(AssertSqlSafe("SELECT COUNT(*) FROM users").into(), vec![]),
        )
        .unwrap();

        recording.assert_query_count(2);
        recording.assert_sql_contains("COUNT(*)");
        recording.assert_sql_not_contains("DELETE");
        // Parameter values are never stored.
        assert!(
            !recording.queries().join(" ").contains("secret@example.com"),
            "params must not be recorded"
        );

        let clone = recording.clone();
        clone.reset();
        recording.assert_query_count(0);
    }

    /// Executor double that always fails.
    #[derive(Clone)]
    struct Failing;

    impl Executor for Failing {
        fn fetch_models<'a, M: Model + 'a>(
            &'a self,
            _sql: Sql<'a>,
            _params: Vec<Value>,
        ) -> impl Future<Output = Result<Vec<M>>> + Send + 'a {
            std::future::ready(Err(relora_core::Error::invalid_query("boom")))
        }

        fn execute<'a>(
            &'a self,
            _sql: Sql<'a>,
            _params: Vec<Value>,
        ) -> impl Future<Output = Result<u64>> + Send + 'a {
            std::future::ready(Err(relora_core::Error::invalid_query("boom")))
        }

        fn fetch_scalar_i64<'a>(
            &'a self,
            _sql: Sql<'a>,
            _params: Vec<Value>,
        ) -> impl Future<Output = Result<Option<i64>>> + Send + 'a {
            std::future::ready(Err(relora_core::Error::invalid_query("boom")))
        }

        fn fetch_rows<'a>(
            &'a self,
            _sql: Sql<'a>,
            _params: Vec<Value>,
        ) -> impl Future<Output = Result<Vec<RawRow>>> + Send + 'a {
            std::future::ready(Err(relora_core::Error::invalid_query("boom")))
        }
    }

    #[test]
    fn failed_attempts_are_recorded_and_debug_is_redacted() {
        let recording = RecordingExecutor::new(Failing);
        let err = block_on(recording.execute(
            AssertSqlSafe("UPDATE users SET email = 'secret@example.com'").into(),
            vec![],
        ))
        .unwrap_err();
        assert!(matches!(err, relora_core::Error::InvalidQuery { .. }));
        // Attempts count, even when execution fails.
        recording.assert_query_count(1);
        let debug = format!("{recording:?}");
        assert!(!debug.contains("secret@example.com"), "{debug}");
        assert!(debug.contains("queries: 1"), "{debug}");
    }

    #[test]
    #[should_panic(expected = "expected 3 queries but recorded 0")]
    fn assert_query_count_panics_with_log() {
        RecordingExecutor::new(Stub).assert_query_count(3);
    }

    /// Regression (audit LOW): a stream is recorded on
    /// first poll, not when built; dropped unpolled, it
    /// records nothing.
    #[test]
    fn stream_recorded_on_first_poll_not_at_build() {
        use std::task::{Context, Poll};

        use relora_macros::Model;

        #[derive(Debug, Model)]
        #[relora(table = "recording_users", crate = "relora_core")]
        struct RecordingUser {
            #[relora(primary_key, generated)]
            id: i64,
        }

        let recording = RecordingExecutor::new(Stub);
        let mut stream = recording.stream_models::<RecordingUser>(
            AssertSqlSafe("SELECT id FROM recording_users").into(),
            vec![],
        );
        recording.assert_query_count(0);
        let waker = std::task::Waker::noop();
        let mut cx = Context::from_waker(waker);
        // Stub fetch is empty: first poll records, then ends.
        assert!(matches!(
            stream.as_mut().poll_next(&mut cx),
            Poll::Ready(None)
        ));
        recording.assert_query_count(1);
        recording.assert_sql_contains("recording_users");
        drop(stream);

        // Built and dropped without polling: no recording.
        let stream = recording.stream_models::<RecordingUser>(
            AssertSqlSafe("SELECT id FROM recording_users").into(),
            vec![],
        );
        drop(stream);
        recording.assert_query_count(1);
    }
}
