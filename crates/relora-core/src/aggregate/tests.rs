//! Aggregate SQL generation and decode semantics against a
//! capturing stub executor. Behavior against a real Postgres
//! (including the `numeric` sum and soft-delete filtering) is
//! covered by the facade crate's `postgres_aggregates`
//! integration test; this stub exists only to verify generated
//! SQL/parameters and result decoding in core.

use std::collections::VecDeque;
use std::future::Future;
use std::sync::Mutex;

use super::*;
use crate::error::{Error, Result};
use crate::executor::{Executor, RawRow};
use crate::meta::{ColumnFlags, ColumnMeta, ColumnType, TableMeta};
use crate::model::Model;
use crate::sql::Sql;

struct Order {
    id: i64,
}

struct NewOrder;
struct UpdateOrder;

impl Order {
    const ID: Column<Self, i64> = Column::new(ColumnMeta::with_type(
        "id",
        "id",
        ColumnFlags::PRIMARY_KEY,
        ColumnType::I64,
    ));
    const STATUS: Column<Self, String> = Column::new(ColumnMeta::with_type(
        "status",
        "status",
        ColumnFlags::NONE,
        ColumnType::Text,
    ));
    const TOTAL: Column<Self, i64> = Column::new(ColumnMeta::with_type(
        "total",
        "total",
        ColumnFlags::NONE,
        ColumnType::I64,
    ));
    const QTY: Column<Self, i32> = Column::new(ColumnMeta::with_type(
        "qty",
        "qty",
        ColumnFlags::NONE,
        ColumnType::I32,
    ));
    const PRICE: Column<Self, f64> = Column::new(ColumnMeta::with_type(
        "price",
        "price",
        ColumnFlags::NONE,
        ColumnType::F64,
    ));
    const NOTE: Column<Self, Option<String>> = Column::new(ColumnMeta::with_type(
        "note",
        "note",
        ColumnFlags::NULLABLE,
        ColumnType::Text,
    ));
    const DELETED_AT: Column<Self, Option<jiff::Timestamp>> = Column::new(ColumnMeta::with_type(
        "deleted_at",
        "deleted_at",
        ColumnFlags::NULLABLE.union(ColumnFlags::SOFT_DELETE),
        ColumnType::Timestamp,
    ));
}

impl Model for Order {
    type Pk = i64;
    type New = NewOrder;
    type Update = UpdateOrder;
    const TABLE: TableMeta = TableMeta {
        name: "orders",
        columns: &[
            Order::ID.meta(),
            Order::STATUS.meta(),
            Order::TOTAL.meta(),
            Order::QTY.meta(),
            Order::PRICE.meta(),
            Order::NOTE.meta(),
            Order::DELETED_AT.meta(),
        ],
    };

    fn values(&self) -> Vec<Value> {
        vec![Value::I64(self.id)]
    }

    fn from_values(values: Vec<Value>) -> Result<Self> {
        let id = crate::value::FromValue::from_value(
            values.into_iter().next().unwrap_or(Value::Null),
            "id",
        )?;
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

/// Capturing stub: queued raw-row results, recorded calls.
/// One captured `(sql, params)` call.
type Call = (String, Vec<Value>);

#[derive(Default)]
struct Stub {
    calls: Mutex<Vec<Call>>,
    rows: Mutex<VecDeque<Vec<RawRow>>>,
}

impl Stub {
    fn queue(&self, rows: Vec<Vec<Value>>) {
        self.rows.lock().unwrap().push_back(
            rows.into_iter()
                .map(|values| {
                    RawRow::new(
                        values
                            .into_iter()
                            .enumerate()
                            .map(|(i, value)| (format!("c{i}"), value))
                            .collect(),
                    )
                })
                .collect(),
        );
    }

    fn call(&self, index: usize) -> Call {
        self.calls.lock().unwrap()[index].clone()
    }
}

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
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> impl Future<Output = Result<Vec<RawRow>>> + Send + 'a {
        self.calls
            .lock()
            .unwrap()
            .push((sql.as_str().to_owned(), params));
        std::future::ready(Ok(self
            .rows
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_default()))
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
fn ungrouped_sql_shapes_and_soft_delete_scope() {
    // i32 sum: native bigint, filter bound, trashed excluded.
    let sql = Order::query()
        .filter(Order::STATUS.eq("paid-secret".to_owned()))
        .aggregate(Order::QTY.sum())
        .to_sql()
        .unwrap();
    assert_eq!(
        sql,
        "SELECT SUM(\"qty\") AS \"agg_value\" FROM \"orders\" \
         WHERE \"status\" = $1 AND \"deleted_at\" IS NULL"
    );
    assert!(!sql.contains("paid-secret"), "value leaked: {sql}");

    // i64 sum: exact numeric decoded via ::TEXT into i128.
    let sql = Order::query()
        .aggregate(Order::TOTAL.sum())
        .to_sql()
        .unwrap();
    assert_eq!(
        sql,
        "SELECT SUM(\"total\")::TEXT AS \"agg_value\" FROM \"orders\" \
         WHERE \"deleted_at\" IS NULL"
    );

    // avg casts numeric to double; float sum widens first.
    let sql = Order::query().aggregate(Order::QTY.avg()).to_sql().unwrap();
    assert!(sql.contains("AVG(\"qty\")::DOUBLE PRECISION"), "{sql}");
    let sql = Order::query()
        .aggregate(Order::PRICE.sum())
        .to_sql()
        .unwrap();
    assert!(sql.contains("SUM(\"price\"::DOUBLE PRECISION)"), "{sql}");

    // count / count_column / count_distinct / min / max.
    let sql = Order::query().aggregate(count()).to_sql().unwrap();
    assert!(sql.starts_with("SELECT COUNT(*) AS \"agg_value\""), "{sql}");
    let sql = Order::query()
        .aggregate(Order::NOTE.count())
        .to_sql()
        .unwrap();
    assert!(sql.contains("COUNT(\"note\")"), "{sql}");
    let sql = Order::query()
        .aggregate(Order::STATUS.count_distinct())
        .to_sql()
        .unwrap();
    assert!(sql.contains("COUNT(DISTINCT \"status\")"), "{sql}");
    let sql = Order::query()
        .aggregate(Order::STATUS.min())
        .to_sql()
        .unwrap();
    assert!(sql.contains("MIN(\"status\")"), "{sql}");

    // Trashed modes: with_trashed drops the auto-filter,
    // only_trashed inverts it — aggregates included.
    let sql = Order::query()
        .with_trashed()
        .aggregate(count())
        .to_sql()
        .unwrap();
    assert!(!sql.contains("deleted_at"), "{sql}");
    let sql = Order::query()
        .only_trashed()
        .aggregate(Order::TOTAL.sum())
        .to_sql()
        .unwrap();
    assert!(sql.contains("WHERE \"deleted_at\" IS NOT NULL"), "{sql}");
}

#[test]
fn grouped_sql_having_order_limit_and_params() {
    let stub = Stub::default();
    stub.queue(vec![
        vec![Value::Text("paid".to_owned()), Value::I64(3)],
        vec![Value::Text("open".to_owned()), Value::I64(1)],
    ]);
    let rows = block_on(
        Order::query()
            .filter(Order::QTY.gt(0))
            .group_by(Order::STATUS)
            .having(count().ge(1))
            .having(Order::TOTAL.sum().gt(9_876_543_210_i128))
            .order_by_value_desc()
            .limit(10)
            .offset(5)
            .count(&stub),
    )
    .unwrap();
    assert_eq!(
        rows,
        vec![("paid".to_owned(), 3_u64), ("open".to_owned(), 1_u64)]
    );
    let (sql, params) = stub.call(0);
    assert_eq!(
        sql,
        "SELECT \"status\" AS \"agg_key\", COUNT(*) AS \"agg_value\" FROM \"orders\" \
         WHERE \"qty\" > $1 AND \"deleted_at\" IS NULL \
         GROUP BY \"status\" \
         HAVING COUNT(*) >= $2 AND SUM(\"total\") > $3::NUMERIC \
         ORDER BY COUNT(*) DESC, \"agg_key\" ASC LIMIT $4 OFFSET $5"
    );
    assert_eq!(
        params,
        vec![
            Value::I32(0),
            Value::I64(1),
            Value::Text("9876543210".to_owned()),
            Value::I64(10),
            Value::I64(5),
        ]
    );
    assert!(!sql.contains("9876543210"), "value leaked: {sql}");
}

#[test]
fn empty_and_all_null_semantics() {
    let stub = Stub::default();
    // Ungrouped aggregate over empty set: one NULL row -> None.
    stub.queue(vec![vec![Value::Null]]);
    assert_eq!(
        block_on(Order::query().sum(Order::QTY, &stub)).unwrap(),
        None
    );
    stub.queue(vec![vec![Value::Null]]);
    assert_eq!(
        block_on(Order::query().avg(Order::TOTAL, &stub)).unwrap(),
        None
    );
    stub.queue(vec![vec![Value::Null]]);
    assert_eq!(
        block_on(Order::query().min(Order::STATUS, &stub)).unwrap(),
        None
    );
    // Counts over empty set are 0, never None.
    stub.queue(vec![vec![Value::I64(0)]]);
    assert_eq!(
        block_on(Order::query().count_distinct(Order::STATUS, &stub)).unwrap(),
        0
    );
    // Grouped over empty set: no groups.
    stub.queue(vec![]);
    let rows: Vec<(String, u64)> =
        block_on(Order::query().group_by(Order::STATUS).count(&stub)).unwrap();
    assert_eq!(rows, Vec::<(String, u64)>::new());
    // A group of all-NULL values: sum is None for that group;
    // NULL group keys decode as None.
    stub.queue(vec![
        vec![Value::Null, Value::Null],
        vec![Value::Text("gift".to_owned()), Value::Text("42".to_owned())],
    ]);
    let rows = block_on(
        Order::query()
            .group_by(Order::NOTE)
            .aggregate(Order::TOTAL.sum())
            .fetch(&stub),
    )
    .unwrap();
    assert_eq!(
        rows,
        vec![(None, None), (Some("gift".to_owned()), Some(42_i128))]
    );
}

#[test]
fn decode_types_and_errors() {
    let stub = Stub::default();
    // i64 sum beyond i64::MAX decodes exactly into i128.
    stub.queue(vec![vec![Value::Text("9223372036854775808".to_owned())]]);
    assert_eq!(
        block_on(Order::query().sum(Order::TOTAL, &stub)).unwrap(),
        Some(9_223_372_036_854_775_808_i128)
    );
    // Negative and zero sums are values, not None.
    stub.queue(vec![vec![Value::I64(-7)]]);
    assert_eq!(
        block_on(Order::query().sum(Order::QTY, &stub)).unwrap(),
        Some(-7_i64)
    );
    stub.queue(vec![vec![Value::F64(2.5)]]);
    assert_eq!(
        block_on(Order::query().avg(Order::QTY, &stub)).unwrap(),
        Some(2.5)
    );
    // Wrong result shape is a decode error naming types only.
    stub.queue(vec![vec![Value::Text("secret".to_owned())]]);
    let err = block_on(Order::query().sum(Order::QTY, &stub)).unwrap_err();
    assert!(matches!(err, Error::Decode { .. }), "{err:?}");
    assert!(!err.to_string().contains("secret"), "{err}");
    // No row at all (broken executor/backend) is a decode error,
    // not a silent None/0.
    stub.queue(vec![]);
    let err = block_on(Order::query().aggregate(count()).fetch(&stub)).unwrap_err();
    assert!(matches!(err, Error::Decode { .. }), "{err:?}");
    // Negative count is a decode error.
    stub.queue(vec![vec![Value::I64(-1)]]);
    let err = block_on(Order::query().count_column(Order::NOTE, &stub)).unwrap_err();
    assert!(matches!(err, Error::Decode { .. }), "{err:?}");
}

#[test]
fn foreign_columns_rejected_and_debug_redacted() {
    // A column constant whose name is not in the model metadata
    // (hand-built or from another model) is rejected.
    const FOREIGN: Column<Order, i32> = Column::new(ColumnMeta::new("other_table_col", "other"));
    let err = Order::query()
        .aggregate(FOREIGN.sum())
        .to_sql()
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    let err = Order::query()
        .group_by(Order::STATUS)
        .having(FOREIGN.sum().gt(1))
        .aggregate(count())
        .to_sql()
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    let err = Order::query()
        .group_by(Column::<Order, String>::new(ColumnMeta::new(
            "nope", "nope",
        )))
        .aggregate(count())
        .to_sql()
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");

    // HAVING thresholds and filter values never reach Debug.
    let having = Order::TOTAL.sum().gt(987_654_321_i128);
    assert!(!format!("{having:?}").contains("987654321"));
    let grouped = Order::query()
        .filter(Order::STATUS.eq("paid-secret".to_owned()))
        .group_by(Order::STATUS)
        .having(count().gt(987_654_321_u64));
    let debug = format!("{grouped:?}");
    assert!(!debug.contains("paid-secret"), "{debug}");
    assert!(!debug.contains("987654321"), "{debug}");
}

#[test]
fn huge_count_threshold_binds_as_numeric() {
    let sql = Order::query()
        .group_by(Order::STATUS)
        .having(count().gt(u64::MAX))
        .aggregate(count())
        .to_sql()
        .unwrap();
    assert!(sql.contains("HAVING COUNT(*) > $1::NUMERIC"), "{sql}");
    assert!(!sql.contains(&u64::MAX.to_string()), "{sql}");
}

/// Regression (audit HIGH): value ordering must render the
/// aggregate expression in its native type, not the
/// `agg_value` alias — the `i64` sum alias is `::TEXT`, so
/// alias ordering would sort sums lexicographically.
#[test]
fn grouped_value_order_uses_numeric_expression_not_text_alias() {
    for (sql, direction) in [
        (
            Order::query()
                .group_by(Order::STATUS)
                .order_by_value_desc()
                .aggregate(Order::TOTAL.sum())
                .to_sql()
                .unwrap(),
            "DESC",
        ),
        (
            Order::query()
                .group_by(Order::STATUS)
                .order_by_value_asc()
                .aggregate(Order::TOTAL.sum())
                .to_sql()
                .unwrap(),
            "ASC",
        ),
    ] {
        assert!(
            sql.contains(&format!(
                "ORDER BY SUM(\"total\") {direction}, \"agg_key\" ASC"
            )),
            "{sql}"
        );
        assert!(!sql.contains("ORDER BY \"agg_value\""), "{sql}");
        // The select list still carries ::TEXT for i128 decode.
        assert!(
            sql.contains("SUM(\"total\")::TEXT AS \"agg_value\""),
            "{sql}"
        );
    }
}
