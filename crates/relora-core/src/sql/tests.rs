//! SQL generation tests.

use super::*;
use crate::condition::{Direction, Op};
use crate::meta::ColumnMeta;

const COLUMNS: &[ColumnMeta] = &[
    ColumnMeta::new("id", "id"),
    ColumnMeta::new("email", "email"),
    ColumnMeta::new("age", "age"),
];
const TABLE: TableMeta = TableMeta {
    name: "users",
    columns: COLUMNS,
};

#[test]
fn quote_ident_validates() {
    assert_eq!(quote_ident("users").unwrap(), "\"users\"");
    assert_eq!(quote_ident("_x9").unwrap(), "\"_x9\"");
    for bad in ["", "9lives", "a b", "a\"b", "a;b", "a-b", "é"] {
        assert!(quote_ident(bad).is_err(), "{bad:?} must be rejected");
    }
    // Postgres truncates identifiers at 63 bytes; reject longer
    // names instead of silently aliasing, without echoing them.
    assert!(quote_ident(&"a".repeat(63)).is_ok());
    let long = "b".repeat(64);
    let err = quote_ident(&long).unwrap_err();
    assert!(!err.to_string().contains(&long), "{err}");
}

#[test]
fn sql_only_from_assertion_or_generated() {
    let sql: Sql<'_> = AssertSqlSafe("SELECT 1").into();
    assert_eq!(sql.as_str(), "SELECT 1");
    // Provenance distinguishes asserted raw SQL (which may
    // contain COMMIT) from generated SQL, so restricted
    // executors can reject the former.
    assert_eq!(sql.provenance(), SqlProvenance::Asserted);
    assert!(sql.is_asserted());
    let generated = Sql::from_generated("SELECT 1");
    assert_eq!(generated.provenance(), SqlProvenance::Generated);
    assert!(!generated.is_asserted());
    assert_ne!(sql, generated);
    assert!(!format!("{sql:?}").contains("SELECT"));
    assert!(!format!("{:?}", AssertSqlSafe("SELECT secret")).contains("secret"));
}

#[test]
fn select_with_filter_order_limit_offset() {
    let cond = Condition::Comparison {
        column: "age",
        op: Op::Ge,
        value: Value::I32(18),
    };
    let (sql, params) = select_sql(
        &TABLE,
        &[cond],
        &[Order {
            column: "email",
            direction: Direction::Asc,
        }],
        Some(10),
        Some(20),
    )
    .unwrap();
    assert_eq!(
        sql,
        "SELECT \"id\", \"email\", \"age\" FROM \"users\" \
         WHERE \"age\" >= $1 ORDER BY \"email\" ASC LIMIT $2 OFFSET $3"
    );
    assert_eq!(params, vec![Value::I32(18), Value::I64(10), Value::I64(20)]);
}

#[test]
fn select_bare_and_limit_overflow() {
    let (sql, params) = select_sql(&TABLE, &[], &[], None, None).unwrap();
    assert_eq!(sql, "SELECT \"id\", \"email\", \"age\" FROM \"users\"");
    assert_eq!(params.len(), 0);
    assert!(select_sql(&TABLE, &[], &[], Some(u64::MAX), None).is_err());
}

#[test]
fn insert_values_and_default_values() {
    let (sql, params) = insert_sql(
        &TABLE,
        &[
            ("email", Value::Text("a@b.c".to_owned())),
            ("age", Value::I32(3)),
        ],
        true,
    )
    .unwrap();
    assert_eq!(
        sql,
        "INSERT INTO \"users\" (\"email\", \"age\") VALUES ($1, $2) \
         RETURNING \"id\", \"email\", \"age\""
    );
    assert_eq!(params.len(), 2);

    let (sql, params) = insert_sql(&TABLE, &[], false).unwrap();
    assert_eq!(sql, "INSERT INTO \"users\" DEFAULT VALUES");
    assert_eq!(params.len(), 0);

    let dup = insert_sql(
        &TABLE,
        &[("age", Value::I32(1)), ("age", Value::I32(2))],
        false,
    );
    assert!(dup.is_err());

    // Columns must belong to the table metadata.
    let foreign = insert_sql(&TABLE, &[("nope", Value::I32(1))], false);
    assert!(matches!(foreign, Err(Error::InvalidQuery { .. })));
    let foreign_update = update_sql(&TABLE, &[("nope", Value::I32(1))], &[], false);
    assert!(matches!(foreign_update, Err(Error::InvalidQuery { .. })));
}

#[test]
fn update_placeholders_continue_into_where() {
    let cond = Condition::Comparison {
        column: "id",
        op: Op::Eq,
        value: Value::I64(7),
    };
    let (sql, params) = update_sql(
        &TABLE,
        &[("email", Value::Text("x@y.z".to_owned()))],
        &[cond],
        true,
    )
    .unwrap();
    assert_eq!(
        sql,
        "UPDATE \"users\" SET \"email\" = $1 WHERE \"id\" = $2 \
         RETURNING \"id\", \"email\", \"age\""
    );
    assert_eq!(params.len(), 2);
    assert!(update_sql(&TABLE, &[], &[], false).is_err());
}

#[test]
fn delete_with_condition() {
    let cond = Condition::Comparison {
        column: "id",
        op: Op::Eq,
        value: Value::I64(7),
    };
    let (sql, params) = delete_sql(&TABLE, &[cond], false).unwrap();
    assert_eq!(sql, "DELETE FROM \"users\" WHERE \"id\" = $1");
    assert_eq!(params, vec![Value::I64(7)]);
}

#[test]
fn sqlite_select_offset_without_limit_and_placeholders() {
    let cond = Condition::Comparison {
        column: "age",
        op: Op::Ge,
        value: Value::I32(18),
    };
    let (sql, params) = select_sql_for(
        Dialect::Sqlite,
        &TABLE,
        &[cond],
        &[Order {
            column: "email",
            direction: Direction::Asc,
        }],
        None,
        Some(20),
    )
    .unwrap();
    assert_eq!(
        sql,
        "SELECT \"id\", \"email\", \"age\" FROM \"users\" \
         WHERE \"age\" >= ? ORDER BY \"email\" ASC NULLS LAST LIMIT -1 OFFSET ?"
    );
    assert_eq!(params.len(), 2);
    let (sql, _) = insert_sql_for(
        Dialect::Sqlite,
        &TABLE,
        &[("email", Value::Text("a@b.c".to_owned()))],
        true,
    )
    .unwrap();
    assert!(sql.contains("VALUES (?) RETURNING"), "{sql}");
}
