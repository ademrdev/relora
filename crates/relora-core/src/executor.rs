//! The executor boundary between core and backends.
//!
//! [`Executor`] is implemented by the Postgres `Database` (a pool)
//! and `Transaction` (one connection) as distinct types — user code
//! is generic over `impl Executor` and works unchanged inside or
//! outside a transaction, without sqlx's `Acquire` higher-ranked
//! lifetime bounds leaking into signatures.
//!
//! Methods take [`Sql`] plus bound [`Value`] parameters. `Sql`
//! can only be obtained from Relora's generated statements
//! (crate-private) or by converting an
//! [`AssertSqlSafe`](crate::AssertSqlSafe) — so calling these
//! trait methods directly with hand-written SQL requires the same
//! greppable assertion as the backends' `raw_*` methods, and a
//! bare `&str` never compiles. Prefer the builder/Active Record
//! APIs, or `raw_*` on `Database`/`Transaction` for raw SQL.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use crate::error::{Error, Result};
use crate::model::Model;
use crate::sql::{OwnedSql, Sql};
use crate::value::Value;

/// Re-export of the `futures-core` [`Stream`] trait, the trait
/// [`ModelStream`] implements, so callers can name it (and use
/// `poll_next`) without a direct `futures-core` dependency. For
/// combinators (`next`, `try_collect`, …) use `futures-util`'s
/// `StreamExt`/`TryStreamExt`, which work on any `Stream`.
pub use futures_core::Stream;

/// A stream of model rows: `Stream<Item = Result<M>>`, boxed and
/// `Send`, borrowing the executor for `'a`.
///
/// Returned by `Query::fetch_stream` and
/// [`Executor::stream_models`]. Rows arrive one at a time; the
/// first `Err` item is terminal (the stream ends after it).
/// Dropping the stream before it is exhausted cancels delivery
/// and releases the underlying connection (see
/// `Query::fetch_stream` for the backend guarantees).
pub type ModelStream<'a, M> = Pin<Box<dyn Stream<Item = Result<M>> + Send + 'a>>;

/// A [`ModelStream`] yielding exactly one `Err(error)` item, then
/// ending. For executor implementations that must refuse a
/// streaming request up front (for example a restricted executor
/// rejecting asserted raw SQL) while still returning a stream.
pub fn stream_error<M: Send + 'static>(error: Error) -> ModelStream<'static, M> {
    Box::pin(BufferedStream::error(error))
}

/// Stream backing the default [`Executor::stream_models`]:
/// drives one `fetch_models` future, then yields its rows (or
/// its single error) one at a time.
struct BufferedStream<'a, M> {
    state: BufferedState<'a, M>,
}

enum BufferedState<'a, M> {
    /// Waiting on the buffered fetch.
    Pending(Pin<Box<dyn Future<Output = Result<Vec<M>>> + Send + 'a>>),
    /// Yielding fetched rows.
    Ready(std::vec::IntoIter<M>),
    /// Yielding one terminal error, then `None` forever.
    Failed(Option<Error>),
}

impl<M> BufferedStream<'_, M> {
    fn error(error: Error) -> Self {
        Self {
            state: BufferedState::Failed(Some(error)),
        }
    }
}

// The only pinned component is the boxed future; rows sit in a
// heap buffer behind `IntoIter`, so moving the stream never
// moves a row or the future's state.
impl<M> Unpin for BufferedStream<'_, M> {}

impl<M> Stream for BufferedStream<'_, M> {
    type Item = Result<M>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        // `BufferedStream` is `Unpin` (all fields are), so the
        // pin projection is a plain `get_mut`.
        let this = self.get_mut();
        loop {
            match &mut this.state {
                BufferedState::Pending(future) => match future.as_mut().poll(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Ok(rows)) => {
                        this.state = BufferedState::Ready(rows.into_iter());
                    }
                    Poll::Ready(Err(error)) => {
                        this.state = BufferedState::Failed(Some(error));
                    }
                },
                BufferedState::Ready(rows) => {
                    return Poll::Ready(rows.next().map(Ok));
                }
                BufferedState::Failed(error) => {
                    return Poll::Ready(error.take().map(Err));
                }
            }
        }
    }
}

/// One raw result row: column names paired with decoded values, in
/// result order. Returned by [`Executor::fetch_rows`] for raw SQL
/// that does not map to a model.
#[derive(Debug, Clone, PartialEq)]
pub struct RawRow {
    columns: Vec<(String, Value)>,
}

impl RawRow {
    /// Creates a row from `(column name, value)` pairs. Used by
    /// backend implementations.
    #[must_use]
    pub fn new(columns: Vec<(String, Value)>) -> Self {
        Self { columns }
    }

    /// Looks up a column value by name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.columns
            .iter()
            .find(|(column, _)| column == name)
            .map(|(_, value)| value)
    }

    /// All `(column name, value)` pairs in result order.
    #[must_use]
    pub fn columns(&self) -> &[(String, Value)] {
        &self.columns
    }

    /// Consumes the row, returning just the values in result order.
    #[must_use]
    pub fn into_values(self) -> Vec<Value> {
        self.columns.into_iter().map(|(_, value)| value).collect()
    }

    /// Number of columns in the row.
    #[must_use]
    pub fn len(&self) -> usize {
        self.columns.len()
    }

    /// Returns `true` when the row has no columns.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.columns.is_empty()
    }
}

/// Something that can execute parameterized SQL: a connection pool
/// or a transaction.
///
/// All futures are `Send` so executors can be used across `.await`
/// points in multi-threaded Tokio tasks.
pub trait Executor: Send + Sync {
    /// Runs `sql` with bound `params` and decodes every row into
    /// model `M`. The query must select exactly `M`'s columns in
    /// metadata order (as generated by
    /// [`select_sql`](crate::sql::select_sql)).
    fn fetch_models<'a, M: Model + 'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> impl Future<Output = Result<Vec<M>>> + Send + 'a;

    /// Runs `sql` with bound `params`, returning the number of
    /// affected rows.
    fn execute<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> impl Future<Output = Result<u64>> + Send + 'a;

    /// Runs `sql` and returns the first column of the first row as
    /// `i64` (for `COUNT(*)` and similar), or `None` when there are
    /// no rows or the value is NULL.
    fn fetch_scalar_i64<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> impl Future<Output = Result<Option<i64>>> + Send + 'a;

    /// Runs `sql` and returns raw rows without model mapping.
    fn fetch_rows<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> impl Future<Output = Result<Vec<RawRow>>> + Send + 'a;

    /// Runs `sql` with bound `params`, streaming decoded models
    /// one row at a time instead of collecting them.
    ///
    /// The query must select exactly `M`'s columns in metadata
    /// order (as generated by
    /// [`select_sql`](crate::sql::select_sql)). The SQL is
    /// [`OwnedSql`] because the returned stream outlives this
    /// call. `M: 'static` because backends produce rows from a
    /// task that owns the connection. Nothing executes until
    /// the stream is first polled.
    /// The first `Err` item is terminal: the stream ends after
    /// it. Dropping the stream early cancels delivery and
    /// releases the connection.
    ///
    /// The default implementation is a buffered fallback over
    /// [`Executor::fetch_models`] — it loads every row before
    /// yielding the first, so it gives no memory bound; it
    /// exists so custom executors keep working unchanged.
    /// Backends with a real row stream (the Postgres `Database`
    /// and `Transaction`) override it with true streaming:
    /// rows are decoded as they arrive, delivery is
    /// poll-driven with a small bounded buffer (backpressure),
    /// and early drop releases the pooled/transaction
    /// connection.
    fn stream_models<M: Model + 'static>(
        &self,
        sql: OwnedSql,
        params: Vec<Value>,
    ) -> ModelStream<'_, M> {
        // The future owns the SQL text so the borrowed `Sql`
        // handed to `fetch_models` stays valid; provenance is
        // preserved through `OwnedSql::as_sql`.
        let future = async move {
            let sql_ref = sql.as_sql();
            self.fetch_models::<M>(sql_ref, params).await
        };
        Box::pin(BufferedStream {
            state: BufferedState::Pending(Box::pin(future)),
        })
    }

    /// Like [`Executor::fetch_models`], but expects at most one row.
    ///
    /// # Errors
    ///
    /// Returns [`Error::MultipleRows`] when more than one row
    /// matches. Callers should `LIMIT 2` so duplicates are detected
    /// without fetching unbounded rows.
    fn fetch_optional_model<'a, M: Model + 'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> impl Future<Output = Result<Option<M>>> + Send + 'a {
        async move {
            let mut rows = self.fetch_models::<M>(sql, params).await?;
            match rows.len() {
                0 => Ok(None),
                1 => Ok(rows.pop()),
                _ => Err(Error::MultipleRows {
                    table: M::TABLE.name.to_owned(),
                }),
            }
        }
    }

    /// Like [`Executor::fetch_models`], but expects exactly one row.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when no row matches and
    /// [`Error::MultipleRows`] when more than one does.
    fn fetch_one_model<'a, M: Model + 'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> impl Future<Output = Result<M>> + Send + 'a {
        async move {
            match self.fetch_optional_model::<M>(sql, params).await? {
                Some(model) => Ok(model),
                None => Err(Error::NotFound {
                    table: M::TABLE.name.to_owned(),
                }),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::{ColumnMeta, TableMeta};

    #[derive(Debug, PartialEq)]
    struct Item {
        id: i64,
    }

    struct NewItem;
    struct UpdateItem;

    impl Model for Item {
        type Pk = i64;
        type New = NewItem;
        type Update = UpdateItem;
        const TABLE: TableMeta = TableMeta {
            name: "items",
            columns: &[ColumnMeta::new("id", "id")],
        };

        fn values(&self) -> Vec<Value> {
            vec![Value::I64(self.id)]
        }

        fn from_values(values: Vec<Value>) -> Result<Self> {
            crate::model::check_value_count(&Self::TABLE, &values)?;
            let mut iter = values.into_iter();
            let id = crate::value::FromValue::from_value(iter.next().unwrap_or(Value::Null), "id")?;
            Ok(Self { id })
        }

        fn pk_value(&self) -> Value {
            Value::I64(self.id)
        }

        fn new_values(_new: &Self::New) -> Vec<(&'static str, Value)> {
            Vec::new()
        }

        fn update_values(_update: &Self::Update) -> Vec<(&'static str, Value)> {
            Vec::new()
        }
    }

    /// In-memory executor double for trait-default tests only.
    /// (Relora ships no mock database for user tests; this double
    /// exists solely to verify core's default methods.)
    struct Stub {
        ids: Vec<i64>,
        fail: bool,
    }

    impl Executor for Stub {
        fn fetch_models<'a, M: Model + 'a>(
            &'a self,
            _sql: Sql<'a>,
            _params: Vec<Value>,
        ) -> impl Future<Output = Result<Vec<M>>> + Send + 'a {
            std::future::ready(if self.fail {
                Err(Error::invalid_query("stub failure"))
            } else {
                self.ids
                    .iter()
                    .map(|id| M::from_values(vec![Value::I64(*id)]))
                    .collect()
            })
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
            std::future::ready(Ok(self.ids.first().copied()))
        }

        fn fetch_rows<'a>(
            &'a self,
            _sql: Sql<'a>,
            _params: Vec<Value>,
        ) -> impl Future<Output = Result<Vec<RawRow>>> + Send + 'a {
            std::future::ready(Ok(Vec::new()))
        }
    }

    /// Minimal `block_on`: poll once; stub futures never pend.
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
    fn fetch_optional_and_one_semantics() {
        let none = Stub {
            ids: vec![],
            fail: false,
        };
        assert_eq!(
            block_on(none.fetch_optional_model::<Item>(Sql::from_generated("sql"), vec![]))
                .unwrap(),
            None
        );
        let err =
            block_on(none.fetch_one_model::<Item>(Sql::from_generated("sql"), vec![])).unwrap_err();
        assert!(matches!(err, Error::NotFound { ref table } if table == "items"));

        let one = Stub {
            ids: vec![5],
            fail: false,
        };
        assert_eq!(
            block_on(one.fetch_one_model::<Item>(Sql::from_generated("sql"), vec![])).unwrap(),
            Item { id: 5 }
        );

        let many = Stub {
            ids: vec![1, 2],
            fail: false,
        };
        let err = block_on(many.fetch_optional_model::<Item>(Sql::from_generated("sql"), vec![]))
            .unwrap_err();
        assert!(matches!(err, Error::MultipleRows { ref table } if table == "items"));
    }

    /// Polls a stream once; stub-backed streams never pend.
    fn next_item<M>(stream: &mut ModelStream<'_, M>) -> Option<Result<M>> {
        let waker = std::task::Waker::noop();
        let mut cx = Context::from_waker(waker);
        match stream.as_mut().poll_next(&mut cx) {
            Poll::Ready(item) => item,
            Poll::Pending => panic!("stub stream pended"),
        }
    }

    #[test]
    fn default_stream_yields_rows_in_order_then_ends() {
        let stub = Stub {
            ids: vec![3, 1, 2],
            fail: false,
        };
        let mut stream =
            stub.stream_models::<Item>(OwnedSql::from_generated("sql".to_owned()), vec![]);
        assert_eq!(next_item(&mut stream).unwrap().unwrap(), Item { id: 3 });
        assert_eq!(next_item(&mut stream).unwrap().unwrap(), Item { id: 1 });
        assert_eq!(next_item(&mut stream).unwrap().unwrap(), Item { id: 2 });
        assert!(next_item(&mut stream).is_none());
        // Exhausted streams keep returning None.
        assert!(next_item(&mut stream).is_none());

        let empty = Stub {
            ids: vec![],
            fail: false,
        };
        let mut stream =
            empty.stream_models::<Item>(OwnedSql::from_generated("sql".to_owned()), vec![]);
        assert!(next_item(&mut stream).is_none());
    }

    #[test]
    fn default_stream_fetch_error_is_one_terminal_item() {
        let stub = Stub {
            ids: vec![1],
            fail: true,
        };
        let mut stream =
            stub.stream_models::<Item>(OwnedSql::from_generated("sql".to_owned()), vec![]);
        let err = next_item(&mut stream).unwrap().unwrap_err();
        assert!(matches!(err, Error::InvalidQuery { .. }));
        assert!(next_item(&mut stream).is_none());
    }

    #[test]
    fn stream_error_yields_one_terminal_error() {
        let mut stream = stream_error::<Item>(Error::invalid_query("refused"));
        let err = next_item(&mut stream).unwrap().unwrap_err();
        assert!(matches!(err, Error::InvalidQuery { .. }));
        assert!(next_item(&mut stream).is_none());
        assert!(next_item(&mut stream).is_none());
    }

    #[test]
    fn raw_row_lookup() {
        let row = RawRow::new(vec![
            ("id".to_owned(), Value::I64(1)),
            ("name".to_owned(), Value::Text("a".to_owned())),
        ]);
        assert_eq!(row.get("id"), Some(&Value::I64(1)));
        assert_eq!(row.get("missing"), None);
        assert_eq!(row.len(), 2);
        assert!(!row.is_empty());
    }
}
