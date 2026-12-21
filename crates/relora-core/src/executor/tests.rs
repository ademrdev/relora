//! Executor trait tests.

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
        std::future::ready(if self.fail {
            Err(Error::invalid_query("stub failure"))
        } else {
            Ok(self
                .ids
                .iter()
                .map(|id| RawRow::new(vec![("id".to_owned(), Value::I64(*id))]))
                .collect())
        })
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
        block_on(none.fetch_optional_model::<Item>(Sql::from_generated("sql"), vec![])).unwrap(),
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
    let mut stream = stub.stream_models::<Item>(OwnedSql::from_generated("sql".to_owned()), vec![]);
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
    let mut stream = stub.stream_models::<Item>(OwnedSql::from_generated("sql".to_owned()), vec![]);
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

#[test]
fn default_fetch_values_strips_names_and_propagates_errors() {
    // Custom executors that only implement `fetch_rows` keep
    // working through the default index-decode path: same
    // values, names dropped, errors untouched.
    let stub = Stub {
        ids: vec![7, 8],
        fail: false,
    };
    assert_eq!(
        block_on(stub.fetch_values(Sql::from_generated("sql"), vec![])).unwrap(),
        vec![vec![Value::I64(7)], vec![Value::I64(8)]]
    );
    let failing = Stub {
        ids: vec![],
        fail: true,
    };
    let err = block_on(failing.fetch_values(Sql::from_generated("sql"), vec![])).unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }));
}
