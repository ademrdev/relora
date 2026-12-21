//! Typed aggregates through the derive-generated column
//! constants, against the capturing stub executor: SQL shapes,
//! soft-delete scope, bound parameters, and decode. Real
//! Postgres behavior is in `postgres_aggregates.rs`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{Stub, User};
use relora::core::Value;
use relora::count;

#[test]
fn aggregate_sql_through_derive_columns() {
    // age is i32 -> SUM is bigint; soft-deleted rows excluded.
    let sql = User::query()
        .filter(User::AGE.ge(18))
        .aggregate(User::AGE.sum())
        .to_sql()
        .unwrap();
    assert_eq!(
        sql,
        "SELECT SUM(\"age\") AS \"agg_value\" FROM \"relora_p2_users\" \
         WHERE \"age\" >= $1 AND \"deleted_at\" IS NULL"
    );
    // version is i64 -> exact numeric sum via ::TEXT into i128.
    let sql = User::query()
        .aggregate(User::VERSION.sum())
        .to_sql()
        .unwrap();
    assert!(sql.contains("SUM(\"version\")::TEXT"), "{sql}");
    // Nullable text column: count/min/max/count_distinct.
    let sql = User::query()
        .aggregate(User::NICKNAME.count_distinct())
        .to_sql()
        .unwrap();
    assert!(sql.contains("COUNT(DISTINCT \"nickname\")"), "{sql}");
    let sql = User::query()
        .only_trashed()
        .aggregate(User::EMAIL.max())
        .to_sql()
        .unwrap();
    assert!(sql.contains("MAX(\"email\")"), "{sql}");
    assert!(sql.contains("WHERE \"deleted_at\" IS NOT NULL"), "{sql}");
    // Grouped by the nullable nickname, HAVING on count + avg.
    let sql = User::query()
        .group_by(User::NICKNAME)
        .having(count().gt(1))
        .having(User::AGE.avg().ge(21.5))
        .order_by_key_desc()
        .aggregate(count())
        .to_sql()
        .unwrap();
    assert_eq!(
        sql,
        "SELECT \"nickname\" AS \"agg_key\", COUNT(*) AS \"agg_value\" \
         FROM \"relora_p2_users\" WHERE \"deleted_at\" IS NULL \
         GROUP BY \"nickname\" \
         HAVING COUNT(*) > $1 AND AVG(\"age\")::DOUBLE PRECISION >= $2 \
         ORDER BY \"agg_key\" DESC"
    );
    assert!(!sql.contains("21"), "value leaked: {sql}");
}

#[tokio::test]
async fn aggregate_terminals_decode_stub_rows() {
    let stub = Stub::default();
    stub.queue_raw_rows(vec![vec![Value::I64(99)]]);
    assert_eq!(User::query().sum(User::AGE, &stub).await.unwrap(), Some(99));
    let (sql, params) = stub.call(0);
    assert!(sql.contains("SUM(\"age\")"), "{sql}");
    assert!(params.is_empty(), "{params:?}");

    stub.queue_raw_rows(vec![vec![Value::Null]]);
    assert_eq!(
        User::query().min(User::NICKNAME, &stub).await.unwrap(),
        None
    );

    stub.queue_raw_rows(vec![
        vec![Value::Null, Value::I64(2)],
        vec![Value::Text("nick".to_owned()), Value::I64(1)],
    ]);
    let rows = User::query()
        .group_by(User::NICKNAME)
        .count(&stub)
        .await
        .unwrap();
    assert_eq!(rows, vec![(None, 2_u64), (Some("nick".to_owned()), 1_u64)]);
}
